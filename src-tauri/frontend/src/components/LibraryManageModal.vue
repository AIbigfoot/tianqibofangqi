<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import TactileIcon from '@/components/TactileIcon.vue';
import {
  cinemaApi,
  ecoApi,
  tauriInvoke,
  type SourceMetaStatsView,
  type SourceView,
} from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  close: [];
  addFolder: [];
  openEco: [];
  libraryChanged: [];
  toast: [msg: string];
}>();

const loading = ref(false);
const sources = ref<SourceView[]>([]);
const statsMap = ref<Record<string, SourceMetaStatsView>>({});
const selectedId = ref<string | null>(null);
const scanning = ref(false);
const scraping = ref(false);
const exportingNfo = ref(false);
const confirmClearId = ref<string | null>(null);

const selectedSource = computed(
  () => sources.value.find((s) => s.id === selectedId.value) ?? sources.value[0] ?? null,
);

const selectedStats = computed<SourceMetaStatsView | null>(() => {
  const src = selectedSource.value;
  if (!src) return null;
  return statsMap.value[src.id] ?? null;
});

const totalItems = computed(() =>
  sources.value.reduce((sum, s) => sum + (Number(s.itemCount) || 0), 0),
);

function kindLabel(kind: string): string {
  switch (kind) {
    case 'local_folder':
      return '本地目录';
    case 'cloud_drive':
      return '云盘 / Emby';
    case 'online_site':
      return '在线站点';
    case 'direct_url':
      return '流媒体直链';
    default:
      return kind;
  }
}

const coverageRows = computed(() => {
  const s = selectedStats.value;
  if (!s) return [];
  const total = Math.max(1, s.total);
  const fields: Array<{ label: string; count: number }> = [
    { label: '封面海报', count: s.poster },
    { label: '编号 / 番号', count: s.externalCode },
    { label: '发行日期', count: s.releaseDate },
    { label: '演员列表', count: s.actor },
    { label: '导演', count: s.director },
    { label: '片商 / 厂牌', count: s.maker },
    { label: '系列', count: s.series },
    { label: '类型标签', count: s.category },
    { label: '时长', count: s.duration },
    { label: '剧照截图', count: s.screenshots },
    { label: '预告片', count: s.trailer },
    { label: '短评', count: s.comments },
  ];
  return fields.map((f) => ({
    label: f.label,
    count: f.count,
    total: s.total,
    miss: Math.max(0, s.total - f.count),
    pct: Math.min(100, Math.round((f.count / total) * 100)),
  }));
});

async function refreshAll() {
  loading.value = true;
  confirmClearId.value = null;
  try {
    const [srcs, stats] = await Promise.all([
      cinemaApi.listSources(),
      cinemaApi.sourceMetadataStats().catch(() => [] as SourceMetaStatsView[]),
    ]);
    sources.value = srcs;
    const map: Record<string, SourceMetaStatsView> = {};
    for (const st of stats) map[st.sourceId] = st;
    statsMap.value = map;
    if (!selectedId.value || !srcs.some((s) => s.id === selectedId.value)) {
      selectedId.value = srcs[0]?.id ?? null;
    }
  } catch (err) {
    emit('toast', String(err));
  } finally {
    loading.value = false;
  }
}

async function rescanSelected() {
  const src = selectedSource.value;
  if (!src || scanning.value) return;
  scanning.value = true;
  try {
    await cinemaApi.scanSource(src.id);
    emit('toast', `已完成重新扫描：${src.name}`);
    emit('libraryChanged');
    await refreshAll();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    scanning.value = false;
  }
}

async function scrapeSourceMissing() {
  const src = selectedSource.value;
  if (!src || scraping.value) return;
  scraping.value = true;
  try {
    await tauriInvoke('scrape_source_missing', { sourceId: src.id });
    emit('toast', `已触发后台元数据补齐：${src.name}`);
    emit('libraryChanged');
    await refreshAll();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    scraping.value = false;
  }
}

async function exportNfoForSource() {
  const src = selectedSource.value;
  if (!src || exportingNfo.value) return;
  exportingNfo.value = true;
  try {
    const n = await ecoApi.nfoExportLocal(src.id);
    emit('toast', `已导出 ${n} 份 Kodi/Emby 标准 .nfo 文件`);
  } catch (err) {
    emit('toast', String(err));
  } finally {
    exportingNfo.value = false;
  }
}

async function clearSelectedSource() {
  const src = selectedSource.value;
  if (!src) return;
  if (confirmClearId.value !== src.id) {
    confirmClearId.value = src.id;
    return;
  }
  try {
    await cinemaApi.clearSource(src.id);
    emit('toast', `已清除片库记录：${src.name}（硬盘原视频文件已完整保留）`);
    confirmClearId.value = null;
    emit('libraryChanged');
    await refreshAll();
  } catch (err) {
    emit('toast', String(err));
  }
}

watch(
  () => props.visible,
  (open) => {
    if (open) void refreshAll();
    else confirmClearId.value = null;
  },
  { immediate: true },
);
</script>

<template>
  <Transition name="cinema-modal">
    <div v-if="visible" class="modal modal-top" @click.self="emit('close')">
      <div class="lm-shell">
        <!-- 顶栏 -->
        <div class="lm-head">
          <div class="lm-head-left">
            <span class="lm-ico"><TactileIcon name="folder" :size="18" /></span>
            <div>
              <h3>片库与来源管理</h3>
              <p class="muted" style="margin: 2px 0 0; font-size: 12px">
                统一管理本地目录、Emby/Jellyfin、WebDAV 与在线站点源 · 清除仅删库内索引，绝不动硬盘原文件
              </p>
            </div>
          </div>
          <div class="lm-pills">
            <span class="lm-pill">来源 {{ sources.length }}</span>
            <span class="lm-pill">条目 {{ totalItems.toLocaleString() }}</span>
            <button class="icon-pill-btn" type="button" title="关闭 (Esc)" @click="emit('close')">✕</button>
          </div>
        </div>

        <!-- 主体双栏 -->
        <div class="lm-body">
          <!-- 左栏：来源清单 -->
          <aside class="lm-side">
            <div class="lm-side-head">
              <span>媒体源列表</span>
              <button class="btn lm-mini" type="button" @click="emit('close'); emit('addFolder')">+ 本地目录</button>
            </div>

            <div v-if="loading && !sources.length" class="muted" style="padding: 18px; font-size: 12px">
              加载来源中…
            </div>
            <div v-else-if="!sources.length" class="muted" style="padding: 18px; font-size: 12px">
              尚未添加任何片库来源
            </div>
            <div v-else class="lm-list">
              <button
                v-for="s in sources"
                :key="s.id"
                type="button"
                class="lm-src-btn"
                :class="{ active: selectedSource?.id === s.id }"
                @click="selectedId = s.id; confirmClearId = null"
              >
                <div class="lm-src-top">
                  <span
                    class="lm-dot"
                    :class="{ bad: s.state === 'failed', busy: s.state === 'scanning' }"
                  />
                  <span class="lm-src-name" :title="s.name">{{ s.name }}</span>
                  <span class="lm-src-cnt">{{ s.itemCount }}</span>
                </div>
                <div class="lm-src-sub">
                  <span class="lm-kind-tag">{{ kindLabel(s.kind) }}</span>
                  <span class="lm-src-loc" :title="s.location">{{ s.location }}</span>
                </div>
              </button>
            </div>

            <div class="lm-side-foot">
              <button class="btn ghost lm-mini" style="width: 100%" type="button" @click="emit('close'); emit('openEco')">
                🌐 接入 Emby / Jellyfin / WebDAV
              </button>
            </div>
          </aside>

          <!-- 右栏：选中来源详情与元数据覆盖率 -->
          <section v-if="selectedSource" class="lm-detail">
            <div class="lm-detail-head">
              <div>
                <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap">
                  <h2 class="lm-detail-title">{{ selectedSource.name }}</h2>
                  <span
                    class="lm-state-pill"
                    :class="{ bad: selectedSource.state === 'failed', busy: selectedSource.state === 'scanning' }"
                  >
                    {{ selectedSource.state === 'failed' ? '异常' : selectedSource.state === 'scanning' ? '扫描中' : '正常' }}
                  </span>
                </div>
                <div class="lm-loc-bar">
                  <span class="muted">路径</span>
                  <code>{{ selectedSource.location }}</code>
                </div>
              </div>
            </div>

            <div v-if="selectedSource.lastError" class="lm-err">
              最近扫描异常：{{ selectedSource.lastError }}
            </div>

            <!-- 关键指标卡 -->
            <div class="lm-metrics">
              <div class="lm-metric">
                <span class="muted">入库影片数</span>
                <strong>{{ selectedSource.itemCount.toLocaleString() }}</strong>
              </div>
              <div class="lm-metric">
                <span class="muted">来源类型</span>
                <strong>{{ kindLabel(selectedSource.kind) }}</strong>
              </div>
              <div class="lm-metric">
                <span class="muted">已刮削完成</span>
                <strong>{{ selectedStats ? selectedStats.done.toLocaleString() : '—' }}</strong>
              </div>
              <div class="lm-metric">
                <span class="muted">待补元数据</span>
                <strong>{{ selectedStats ? (selectedStats.pending + selectedStats.failed).toLocaleString() : '—' }}</strong>
              </div>
            </div>

            <!-- 操作栏 -->
            <div class="lm-actions">
              <button
                v-if="selectedSource.kind === 'local_folder' || selectedSource.kind === 'online_site'"
                class="btn primary"
                type="button"
                :disabled="scanning"
                @click="rescanSelected"
              >
                {{ scanning ? '正在重新扫描...' : '🔄 重新扫描' }}
              </button>
              <button class="btn" type="button" :disabled="scraping" @click="scrapeSourceMissing">
                {{ scraping ? '正在补齐...' : '✨ 批量补齐元数据' }}
              </button>
              <button
                v-if="selectedSource.kind === 'local_folder'"
                class="btn"
                type="button"
                :disabled="exportingNfo"
                @click="exportNfoForSource"
              >
                {{ exportingNfo ? '导出中...' : '💾 导出 .nfo' }}
              </button>
              <div class="grow" />
              <button class="btn danger" type="button" @click="clearSelectedSource">
                {{ confirmClearId === selectedSource.id ? '确认清除该来源库记录？' : '清除库记录' }}
              </button>
            </div>

            <!-- 元数据覆盖率仪表盘 -->
            <div v-if="coverageRows.length" class="lm-cov">
              <div class="lm-cov-head">
                <span style="font-size: 12.5px; font-weight: 700">元数据覆盖率体检</span>
                <span class="muted" style="font-size: 11.5px">共 {{ selectedStats?.total || 0 }} 条有效影片</span>
              </div>
              <div class="lm-cov-grid">
                <div v-for="r in coverageRows" :key="r.label" class="lm-cov-row">
                  <span class="lm-cov-lbl">{{ r.label }}</span>
                  <div class="lm-cov-bar">
                    <div
                      class="lm-cov-fill"
                      :class="{ full: r.miss === 0 && r.total > 0 }"
                      :style="{ width: `${r.pct}%` }"
                    />
                  </div>
                  <span class="lm-cov-num">{{ r.count }} / {{ r.total }}</span>
                  <span class="lm-cov-miss" :class="{ ok: r.miss === 0 }">
                    {{ r.miss === 0 ? '完整' : `缺 ${r.miss}` }}
                  </span>
                </div>
              </div>
            </div>
          </section>

          <section v-else class="lm-empty">
            <TactileIcon name="folder" :size="32" />
            <div style="font-weight: 600; margin-top: 8px">请选择左侧媒体源查看详情</div>
          </section>
        </div>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.lm-shell {
  width: min(980px, 94vw);
  height: min(680px, calc(100vh - 64px));
  display: flex;
  flex-direction: column;
  border-radius: 18px;
  background: var(--cinema-glass-bg);
  border: 1px solid var(--cinema-glass-border);
  box-shadow: var(--cinema-shadow-modal);
  backdrop-filter: blur(28px) saturate(170%);
  -webkit-backdrop-filter: blur(28px) saturate(170%);
  color: var(--txt);
  overflow: hidden;
}

.lm-head {
  flex: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 14px 18px;
  border-bottom: 1px solid var(--line-soft);
  background: var(--bg-subtle);
}
.lm-head-left {
  display: flex;
  align-items: center;
  gap: 10px;
}
.lm-head-left h3 {
  margin: 0;
  font-size: 15.5px;
  font-weight: 700;
}
.lm-ico {
  width: 34px;
  height: 34px;
  border-radius: 10px;
  background: var(--blue-soft);
  color: var(--blue-ink);
  display: grid;
  place-items: center;
  flex: none;
}
.lm-pills {
  display: flex;
  align-items: center;
  gap: 8px;
}
.lm-pill {
  height: 24px;
  padding: 0 10px;
  border-radius: 999px;
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
  color: var(--txt-dim);
  font-size: 11.5px;
  font-family: ui-monospace, Consolas, monospace;
  display: inline-flex;
  align-items: center;
}

.lm-body {
  flex: 1;
  min-height: 0;
  display: flex;
}

.lm-side {
  flex: none;
  width: 286px;
  border-right: 1px solid var(--line-soft);
  background: var(--bg-subtle);
  display: flex;
  flex-direction: column;
}
.lm-side-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 11px 14px 8px;
  font-size: 11.5px;
  font-weight: 700;
  color: var(--txt-faint);
}
.lm-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 4px 10px 10px;
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.lm-side-foot {
  padding: 10px;
  border-top: 1px solid var(--line-soft);
}
.lm-mini {
  height: 26px !important;
  padding: 0 9px !important;
  font-size: 11.5px !important;
}

.lm-src-btn {
  width: 100%;
  padding: 10px 11px;
  border-radius: 11px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--txt);
  text-align: left;
  display: flex;
  flex-direction: column;
  gap: 5px;
  cursor: pointer;
  transition: background-color 0.15s ease, border-color 0.15s ease;
}
.lm-src-btn:hover {
  background: var(--bg-pill);
}
.lm-src-btn.active {
  background: var(--blue-soft);
  border-color: var(--blue-border);
}
.lm-src-top {
  display: flex;
  align-items: center;
  gap: 7px;
}
.lm-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: var(--green);
  flex: none;
}
.lm-dot.busy {
  background: var(--gold);
}
.lm-dot.bad {
  background: var(--red);
}
.lm-src-name {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  font-weight: 600;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.lm-src-cnt {
  padding: 1px 7px;
  border-radius: 999px;
  background: var(--bg-surface);
  border: 1px solid var(--line-soft);
  font-size: 10.5px;
  font-family: ui-monospace, Consolas, monospace;
  color: var(--txt-faint);
}
.lm-src-sub {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.lm-kind-tag {
  flex: none;
  padding: 1px 5px;
  border-radius: 5px;
  background: var(--bg-surface);
  color: var(--txt-dim);
  font-size: 10px;
  font-weight: 600;
}
.lm-src-loc {
  flex: 1;
  min-width: 0;
  font-size: 10.5px;
  font-family: ui-monospace, Consolas, monospace;
  color: var(--txt-faint);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.lm-detail {
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  padding: 18px 22px 22px;
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.lm-detail-title {
  margin: 0;
  font-size: 19px;
  font-weight: 800;
}
.lm-state-pill {
  padding: 2px 9px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 700;
  background: color-mix(in srgb, var(--green) 14%, transparent);
  color: var(--green);
}
.lm-state-pill.busy {
  background: color-mix(in srgb, var(--gold) 14%, transparent);
  color: var(--gold);
}
.lm-state-pill.bad {
  background: color-mix(in srgb, var(--red) 14%, transparent);
  color: var(--red);
}
.lm-loc-bar {
  margin-top: 8px;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 11px;
  border-radius: 9px;
  background: var(--bg-inset);
  border: 1px solid var(--line-soft);
  font-size: 11.5px;
}
.lm-loc-bar code {
  font-family: ui-monospace, Consolas, monospace;
  color: var(--txt-dim);
  word-break: break-all;
}
.lm-err {
  padding: 9px 12px;
  border-radius: 10px;
  background: color-mix(in srgb, var(--red) 11%, transparent);
  border: 1px solid color-mix(in srgb, var(--red) 35%, transparent);
  color: var(--red);
  font-size: 12px;
}

.lm-metrics {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 10px;
}
.lm-metric {
  padding: 11px 13px;
  border-radius: 11px;
  background: var(--bg-subtle);
  border: 1px solid var(--line-soft);
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.lm-metric span {
  font-size: 11px;
}
.lm-metric strong {
  font-size: 17px;
  font-family: ui-monospace, Consolas, monospace;
  color: var(--txt);
}

.lm-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.lm-cov {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.lm-cov-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
}
.lm-cov-grid {
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.lm-cov-row {
  display: grid;
  grid-template-columns: 78px minmax(0, 1fr) 74px 48px;
  align-items: center;
  gap: 10px;
  padding: 6px 10px;
  border-radius: 8px;
  background: var(--bg-subtle);
  border: 1px solid var(--line-soft);
}
.lm-cov-lbl {
  font-size: 12px;
  color: var(--txt-dim);
}
.lm-cov-bar {
  height: 5px;
  border-radius: 999px;
  background: var(--line);
  overflow: hidden;
}
.lm-cov-fill {
  height: 100%;
  border-radius: 999px;
  background: var(--gold);
}
.lm-cov-fill.full {
  background: var(--green);
}
.lm-cov-num {
  font-family: ui-monospace, Consolas, monospace;
  font-size: 11px;
  color: var(--txt-dim);
  text-align: right;
}
.lm-cov-miss {
  font-size: 11px;
  font-weight: 600;
  color: var(--gold);
  text-align: right;
}
.lm-cov-miss.ok {
  color: var(--green);
}

.lm-empty {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  color: var(--txt-faint);
}
</style>
