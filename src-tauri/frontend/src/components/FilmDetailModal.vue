<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import {
  assetUrl,
  cinemaApi,
  ecoApi,
  formatDuration,
  hueOf,
  v1Api,
  type ItemDetailView,
  type ItemView,
  type SeriesPeerView,
  type SimilarItemView,
  type UniversalCandidateView,
} from '@/api/cinema';

const props = defineProps<{
  item: ItemView | null;
  coverGen: number;
}>();

const emit = defineEmits<{
  close: [];
  play: [itemId: string, startMs: number, item?: ItemView];
  addMulti: [itemId: string];
  jumpItem: [itemId: string, title?: string];
  filterTag: [label: string, value: string];
  libraryChanged: [];
  toast: [msg: string];
}>();

const loading = ref(false);
const detail = ref<ItemDetailView | null>(null);
const peers = ref<SeriesPeerView[]>([]);
const similar = ref<SimilarItemView[]>([]);
const shotSrcs = ref<Array<{ name: string; src: string }>>([]);
const lightboxSrc = ref<string | null>(null);
const posterPortrait = ref(false);
const posterError = ref(false);
const scraping = ref(false);
const enriching = ref(false);

// VidHub 风格：详情页一键「手动刮削纠错」候选搜索与覆盖写入
const fixOpen = ref(false);
const fixProvider = ref<'bangumi' | 'tmdb'>('bangumi');
const fixQuery = ref('');
const fixBusy = ref(false);
const fixApplying = ref(false);
const fixCandidates = ref<UniversalCandidateView[]>([]);

let loadToken = 0;

function formatBytes(n: number | null | undefined): string {
  if (!n || n <= 0) return '';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v.toFixed(i <= 1 ? 0 : 1)} ${units[i]}`;
}

const posterUrl = computed(() => {
  const id = props.item?.id;
  if (!id) return '';
  return assetUrl('poster', id, props.coverGen);
});

const resumePct = computed(() => {
  const d = detail.value;
  if (!d || !d.durationMs || d.positionMs <= 0) return props.item?.resumePercent ?? null;
  const pct = Math.round((d.positionMs / d.durationMs) * 100);
  return pct > 1 && pct < 98 ? pct : null;
});

const canResume = computed(() => {
  const pos = detail.value?.positionMs ?? props.item?.positionMs ?? 0;
  return pos > 5000 && (resumePct.value ?? 0) > 0;
});

const specBadges = computed(() => {
  const d = detail.value;
  if (!d) return [];
  const out: Array<{ text: string; tone?: 'accent' | 'green' | 'gold' }> = [];
  if (d.resolution) out.push({ text: d.resolution, tone: 'accent' });
  if (d.durationMs) out.push({ text: formatDuration(d.durationMs) });
  if (d.sizeBytes) out.push({ text: formatBytes(d.sizeBytes) });
  if (d.code) out.push({ text: d.code, tone: 'gold' });
  if (d.watched) out.push({ text: '已观看', tone: 'green' });
  else if (resumePct.value) out.push({ text: `观看至 ${resumePct.value}%`, tone: 'accent' });
  if (d.online) {
    out.push({ text: d.downloaded ? '已缓存本地' : '在线串流', tone: d.downloaded ? 'green' : undefined });
  }
  for (const st of d.subtitleTags || []) {
    if (st && st !== '无字幕') out.push({ text: st });
  }
  if (d.sourceName) out.push({ text: d.sourceName });
  return out;
});

const tagGroups = computed(() => {
  const d = detail.value;
  if (!d) return [];
  return [
    { label: '类别', values: d.categories },
    { label: '系列', values: d.series },
    { label: '片商', values: d.maker },
    { label: '导演', values: d.director },
    { label: '演员', values: d.actors },
  ].filter((g) => g.values && g.values.length > 0);
});

async function loadAll(item: ItemView) {
  const token = ++loadToken;
  loading.value = true;
  detail.value = null;
  peers.value = [];
  similar.value = [];
  shotSrcs.value = [];
  posterPortrait.value = false;
  posterError.value = false;
  lightboxSrc.value = null;

  try {
    const data = await cinemaApi.itemDetail(item.id);
    if (token !== loadToken) return;
    detail.value = data;
    loading.value = false;

    // 并行拉取同系列作品 + AI 语义相似推荐（不阻塞主详情渲染）
    void cinemaApi
      .seriesPeers(item.id)
      .then((list) => {
        if (token === loadToken) peers.value = list.filter((p) => p.itemId !== item.id);
      })
      .catch(() => {});

    void v1Api
      .findSimilarItems(item.id, null, 8)
      .then((hits) => {
        if (token === loadToken) similar.value = hits.filter((h) => h.item.id !== item.id);
      })
      .catch(() => {});

    // 异步渐进加载截图条（最多前 12 张）
    const names = (data.screenshots || []).slice(0, 12);
    for (const name of names) {
      void cinemaApi
        .itemScreenshot(item.id, name)
        .then((src) => {
          if (src && token === loadToken) {
            shotSrcs.value.push({ name, src });
          }
        })
        .catch(() => {});
    }
  } catch (err) {
    if (token === loadToken) {
      loading.value = false;
      emit('toast', String(err));
    }
  }
}

watch(
  () => props.item?.id,
  (id) => {
    if (id && props.item) {
      void loadAll(props.item);
    } else {
      detail.value = null;
      lightboxSrc.value = null;
    }
  },
  { immediate: true },
);

function onPosterLoad(ev: Event) {
  const img = ev.target as HTMLImageElement | null;
  if (!img || !img.naturalWidth || !img.naturalHeight) return;
  posterPortrait.value = img.naturalWidth / img.naturalHeight < 0.95;
}

function playMain(fromStart = false) {
  if (!props.item) return;
  const start = fromStart ? 0 : detail.value?.positionMs ?? props.item.positionMs ?? 0;
  emit('close');
  emit('play', props.item.id, start, props.item);
}

async function doScrape() {
  if (!props.item || scraping.value) return;
  scraping.value = true;
  try {
    const res = await cinemaApi.scrapeItem(props.item.id, true);
    if (res.message) {
      emit('toast', `刮削提示：${res.message}`);
    } else {
      emit('toast', `已更新元数据（截图 ${res.screenshots} 张 · 短评 ${res.comments} 条）`);
      emit('libraryChanged');
      await loadAll(props.item);
    }
  } catch (err) {
    emit('toast', String(err));
  } finally {
    scraping.value = false;
  }
}

async function doEnrich() {
  if (!props.item || enriching.value) return;
  enriching.value = true;
  try {
    const res = await cinemaApi.enrichItem(props.item.id, 'auto');
    if (res.applied?.length) {
      emit('toast', `已补齐字段：${res.applied.join('、')}`);
      emit('libraryChanged');
      await loadAll(props.item);
    } else {
      emit('toast', res.message || '当前条目字段已完整或暂无更多可补资料');
    }
  } catch (err) {
    emit('toast', String(err));
  } finally {
    enriching.value = false;
  }
}

async function revealFile() {
  if (!props.item) return;
  try {
    await cinemaApi.revealItemInExplorer(props.item.id);
  } catch (err) {
    emit('toast', String(err));
  }
}

function openManualFix() {
  fixOpen.value = !fixOpen.value;
  if (fixOpen.value) {
    fixQuery.value = detail.value?.title || props.item?.title || '';
    fixCandidates.value = [];
  }
}

async function searchManualFix() {
  if (!fixQuery.value.trim() || fixBusy.value) return;
  fixBusy.value = true;
  try {
    fixCandidates.value = await ecoApi.universalSearch(fixProvider.value, fixQuery.value.trim());
    if (!fixCandidates.value.length) emit('toast', '未搜到匹配条目，可尝试精简关键词或切换数据源');
  } catch (err) {
    emit('toast', String(err));
  } finally {
    fixBusy.value = false;
  }
}

async function applyManualFix(c: UniversalCandidateView) {
  if (!props.item || fixApplying.value) return;
  fixApplying.value = true;
  try {
    await ecoApi.applyManualMetadata({
      itemId: props.item.id,
      title: c.title,
      year: c.year,
      releaseDate: c.releaseDate,
      rating: c.rating,
      overview: c.overview || null,
      posterUrl: c.posterUrl,
      tags: c.tags || [],
    });
    emit('toast', `已手动匹配并更新海报与元数据：${c.title}`);
    fixOpen.value = false;
    emit('libraryChanged');
    await loadAll(props.item);
  } catch (err) {
    emit('toast', String(err));
  } finally {
    fixApplying.value = false;
  }
}

function addMulti() {
  if (!props.item) return;
  emit('close');
  emit('addMulti', props.item.id);
}
</script>

<template>
  <Transition name="cinema-modal">
    <div v-if="item" class="modal modal-top" @click.self="emit('close')">
      <div class="fd-shell">
        <!-- 顶部全幅柔光电影背景（Infuse 8 Backdrop Hero，明暗双皮肤自适应） -->
        <div class="fd-hero">
          <div
            v-if="item.hasPoster && !posterError"
            class="fd-backdrop"
            :style="{ backgroundImage: `url('${posterUrl}')` }"
          />
          <div
            v-else
            class="fd-backdrop fd-backdrop-hue"
            :style="{ '--hue': hueOf(item.id) }"
          />
          <div class="fd-backdrop-fade" />

          <button class="fd-close" type="button" title="关闭详情 (Esc)" @click="emit('close')">✕</button>

          <div class="fd-hero-inner">
            <!-- 左侧海报卡片 -->
            <div class="fd-poster" :class="{ portrait: posterPortrait }">
              <img
                v-if="item.hasPoster && !posterError"
                :src="posterUrl"
                :alt="item.title"
                @load="onPosterLoad"
                @error="posterError = true"
                @click="lightboxSrc = posterUrl"
              />
              <div v-else class="fd-poster-empty" :style="{ '--hue': hueOf(item.id) }">
                <span>{{ (detail?.code || item.title).slice(0, 2).toUpperCase() }}</span>
              </div>
            </div>

            <!-- 右侧核心信息与主操作 -->
            <div class="fd-info">
              <div class="fd-kicker">
                <span v-if="detail?.releaseDate">{{ detail.releaseDate }}</span>
                <span v-if="detail?.rating" class="fd-star">★ {{ detail.rating.toFixed(1) }}</span>
                <span v-if="detail?.scrapeState === 'done'" class="fd-ok-dot">已刮削</span>
              </div>

              <h2 class="fd-title">{{ detail?.title || item.title }}</h2>

              <!-- SenPlayer / Infuse 风格媒体技术规格徽章 -->
              <div v-if="specBadges.length" class="fd-specs">
                <span
                  v-for="(b, idx) in specBadges"
                  :key="idx"
                  class="fd-spec-pill"
                  :class="b.tone"
                >
                  {{ b.text }}
                </span>
              </div>

              <p v-if="detail?.overview" class="fd-overview">{{ detail.overview }}</p>

              <!-- 聚焦操作栏 -->
              <div class="fd-actions">
                <button class="btn primary fd-play-btn" type="button" @click="playMain(false)">
                  <svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor" aria-hidden="true">
                    <path d="M7 4.5v15l13-7.5z" />
                  </svg>
                  <span>{{ canResume ? `继续播放 (${resumePct}%)` : '立即播放' }}</span>
                </button>
                <button v-if="canResume" class="btn" type="button" @click="playMain(true)">
                  ↺ 从头播放
                </button>
                <button class="btn" type="button" @click="addMulti">📺 多屏同播</button>
                <button class="btn" type="button" :disabled="scraping" @click="doScrape">
                  {{ scraping ? '更新中...' : '🔍 更新元数据' }}
                </button>
                <button class="btn" type="button" :disabled="enriching" @click="doEnrich">
                  {{ enriching ? '补全中...' : '✨ 补全资料' }}
                </button>
                <button class="btn" type="button" @click="openManualFix">
                  {{ fixOpen ? '收起纠错' : '🎯 手动纠错' }}
                </button>
                <button
                  v-if="detail && !detail.online && detail.relPath"
                  class="btn ghost"
                  type="button"
                  title="在资源管理器中定位该视频文件"
                  @click="revealFile"
                >
                  📂 定位文件
                </button>
              </div>
            </div>
          </div>
        </div>

        <!-- 主体滚动内容区 -->
        <div class="fd-body">
          <div v-if="loading" class="muted" style="padding: 18px 0; text-align: center">
            正在读取影片完整元数据与技术规格…
          </div>

          <!-- VidHub 风格：手动刮削纠错候选面板 -->
          <div v-if="fixOpen" class="fd-fix-box">
            <div class="fd-fix-head">
              <strong style="font-size: 13px">🎯 手动刮削纠错（选择正确条目替换标题 / 海报 / 简介）</strong>
              <select v-model="fixProvider" class="select" style="height: 28px !important">
                <option value="bangumi">Bangumi 番组</option>
                <option value="tmdb">TMDB 影视库</option>
              </select>
            </div>
            <div style="display: flex; gap: 8px; margin-top: 8px">
              <input
                v-model="fixQuery"
                class="dir-input"
                style="flex: 1; margin: 0"
                type="text"
                placeholder="输入准确片名或关键字搜索候选…"
                @keydown.enter="searchManualFix"
              />
              <button class="btn primary" type="button" :disabled="fixBusy" @click="searchManualFix">
                {{ fixBusy ? '搜索中...' : '搜索候选' }}
              </button>
            </div>
            <div v-if="fixCandidates.length" class="fd-fix-list">
              <div v-for="c in fixCandidates.slice(0, 8)" :key="`${c.provider}-${c.externalId}`" class="fd-fix-row">
                <img v-if="c.posterUrl" :src="c.posterUrl" class="fd-fix-poster" alt="" />
                <div style="flex: 1; min-width: 0">
                  <div style="font-size: 13px; font-weight: 700; overflow: hidden; text-overflow: ellipsis; white-space: nowrap">
                    {{ c.title }}
                    <span v-if="c.year" class="muted" style="font-weight: 500">({{ c.year }})</span>
                    <span v-if="c.rating" class="fd-star" style="margin-left: 6px">★ {{ c.rating.toFixed(1) }}</span>
                  </div>
                  <div class="muted" style="font-size: 11.5px; margin-top: 2px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap">
                    {{ c.overview || c.originalTitle || '暂无简介' }}
                  </div>
                </div>
                <button class="btn primary" type="button" :disabled="fixApplying" @click="applyManualFix(c)">
                  {{ fixApplying ? '写入中...' : '应用此条' }}
                </button>
              </div>
            </div>
          </div>

          <!-- 可点击标签分组 -->
          <div v-if="tagGroups.length" class="fd-section">
            <div class="fd-sec-title">标签与演职员（点击可按该维度浏览全库）</div>
            <div class="fd-tag-groups">
              <div v-for="g in tagGroups" :key="g.label" class="fd-tag-row">
                <span class="fd-tag-lbl">{{ g.label }}</span>
                <div class="fd-tag-chips">
                  <button
                    v-for="val in g.values"
                    :key="val"
                    type="button"
                    class="fd-chip"
                    @click="emit('filterTag', g.label, val)"
                  >
                    {{ val }}
                  </button>
                </div>
              </div>
            </div>
          </div>

          <!-- 同系列作品横排 -->
          <div v-if="peers.length" class="fd-section">
            <div class="fd-sec-title">同系列作品（{{ peers.length }} 部）</div>
            <div class="fd-shelf">
              <button
                v-for="p in peers"
                :key="p.itemId"
                type="button"
                class="fd-mini-card"
                @click="emit('jumpItem', p.itemId, p.title)"
              >
                <div class="fd-mini-cover" :style="{ '--hue': hueOf(p.itemId) }">
                  <img v-if="p.hasPoster" :src="assetUrl('thumb', p.itemId, coverGen)" :alt="p.title" />
                </div>
                <div class="fd-mini-title" :title="p.title">{{ p.title }}</div>
              </button>
            </div>
          </div>

          <!-- Plex 风格：AI 语义相似影片推荐横排 -->
          <div v-if="similar.length" class="fd-section">
            <div class="fd-sec-title">✨ AI 相似推荐（基于多模态向量检索）</div>
            <div class="fd-shelf">
              <button
                v-for="s in similar"
                :key="s.item.id"
                type="button"
                class="fd-mini-card"
                @click="emit('jumpItem', s.item.id, s.item.title)"
              >
                <div class="fd-mini-cover" :style="{ '--hue': hueOf(s.item.id) }">
                  <img v-if="s.item.hasPoster" :src="assetUrl('thumb', s.item.id, coverGen)" :alt="s.item.title" />
                  <span class="fd-sim-badge">{{ Math.round(s.score * 100) }}%</span>
                </div>
                <div class="fd-mini-title" :title="s.item.title">{{ s.item.title }}</div>
              </button>
            </div>
          </div>

          <!-- 剧照与抽帧截图条 -->
          <div v-if="shotSrcs.length" class="fd-section">
            <div class="fd-sec-title">剧照与精彩截图（点击查看大图）</div>
            <div class="fd-shots">
              <button
                v-for="shot in shotSrcs"
                :key="shot.name"
                type="button"
                class="fd-shot-btn"
                @click="lightboxSrc = shot.src"
              >
                <img :src="shot.src" alt="剧照" />
              </button>
            </div>
          </div>

          <!-- 高赞短评 -->
          <div v-if="detail?.comments?.length" class="fd-section">
            <div class="fd-sec-title">高赞短评（{{ detail.comments.length }} 条）</div>
            <div class="fd-comments">
              <div v-for="(c, idx) in detail.comments" :key="idx" class="fd-comment">
                <div class="fd-comment-head">
                  <span class="fd-comment-author">{{ c.author || '影迷' }}</span>
                  <span v-if="c.score" class="fd-star">★ {{ c.score }}</span>
                  <span class="muted" style="font-size: 11px">👍 {{ c.likes }}</span>
                  <span v-if="c.postedAt" class="muted" style="font-size: 11px; margin-left: auto">{{ c.postedAt }}</span>
                </div>
                <div class="fd-comment-body">{{ c.content }}</div>
              </div>
            </div>
          </div>

          <!-- 文件路径信息条 -->
          <div v-if="detail?.relPath" class="fd-path-foot">
            <span class="muted">路径</span>
            <code>{{ detail.relPath }}</code>
          </div>
        </div>
      </div>

      <!-- 内置灯箱大图查看 -->
      <div v-if="lightboxSrc" class="fd-lightbox" @click="lightboxSrc = null">
        <img :src="lightboxSrc" alt="预览大图" />
        <button class="fd-lb-close" type="button" @click="lightboxSrc = null">✕</button>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.fd-shell {
  position: relative;
  width: min(980px, 94vw);
  max-height: min(88vh, calc(100vh - 40px));
  display: flex;
  flex-direction: column;
  border-radius: 20px;
  background: var(--cinema-glass-bg);
  border: 1px solid var(--cinema-glass-border);
  box-shadow: var(--cinema-shadow-modal);
  backdrop-filter: blur(28px) saturate(170%);
  -webkit-backdrop-filter: blur(28px) saturate(170%);
  color: var(--txt);
  overflow: hidden;
}

.fd-hero {
  position: relative;
  flex: none;
  padding: 24px 26px 20px;
  overflow: hidden;
  border-bottom: 1px solid var(--line-soft);
}

.fd-backdrop {
  position: absolute;
  inset: -24px;
  background-size: cover;
  background-position: center 25%;
  filter: blur(36px) saturate(145%);
  opacity: 0.24;
  transform: scale(1.08);
  pointer-events: none;
}

.fd-backdrop-hue {
  background: radial-gradient(
    ellipse at 25% 20%,
    hsl(var(--hue, 215), 55%, 52%) 0%,
    transparent 70%
  );
  opacity: 0.18;
}

.fd-backdrop-fade {
  position: absolute;
  inset: 0;
  background: linear-gradient(180deg, transparent 0%, var(--cinema-glass-bg) 100%);
  pointer-events: none;
}

.fd-close {
  position: absolute;
  top: 14px;
  right: 14px;
  z-index: 4;
  width: 34px;
  height: 34px;
  border-radius: 50%;
  border: 1px solid var(--line);
  background: var(--bg-surface);
  color: var(--txt-dim);
  font-size: 15px;
  cursor: pointer;
  display: grid;
  place-items: center;
  transition: background-color 0.16s ease, color 0.16s ease, transform 0.14s var(--cinema-spring);
}
.fd-close:hover {
  background: var(--blue-soft);
  border-color: var(--blue-border);
  color: var(--blue-ink);
  transform: scale(1.06);
}

.fd-hero-inner {
  position: relative;
  z-index: 2;
  display: flex;
  gap: 22px;
  align-items: flex-start;
}

.fd-poster {
  flex: none;
  width: 260px;
  aspect-ratio: 3 / 2;
  border-radius: 14px;
  overflow: hidden;
  background: var(--bg-subtle);
  border: 1px solid var(--line);
  box-shadow: var(--cinema-shadow-card-hover);
}
.fd-poster.portrait {
  width: 170px;
  aspect-ratio: 2 / 3;
}
.fd-poster img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
  cursor: zoom-in;
  transition: transform 0.35s var(--cinema-ease);
}
.fd-poster img:hover {
  transform: scale(1.03);
}
.fd-poster-empty {
  width: 100%;
  height: 100%;
  display: grid;
  place-items: center;
  font-size: 32px;
  font-weight: 800;
  color: rgba(255, 255, 255, 0.85);
  background: linear-gradient(
    145deg,
    hsl(var(--hue, 215), 42%, 34%),
    hsl(calc(var(--hue, 215) + 28), 36%, 22%)
  );
}

.fd-info {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding-right: 32px;
}

.fd-kicker {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 12px;
  color: var(--txt-dim);
  font-family: ui-monospace, Consolas, monospace;
}
.fd-star {
  color: var(--gold);
  font-weight: 700;
}
.fd-ok-dot {
  padding: 1px 7px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--green) 14%, transparent);
  color: var(--green);
  font-size: 10.5px;
  font-weight: 600;
}

.fd-title {
  margin: 0;
  font-size: 21px;
  font-weight: 800;
  line-height: 1.3;
  letter-spacing: -0.2px;
  color: var(--txt);
}

.fd-specs {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.fd-spec-pill {
  padding: 2px 9px;
  border-radius: 7px;
  border: 1px solid var(--line);
  background: var(--bg-pill);
  color: var(--txt-dim);
  font-size: 11px;
  font-weight: 600;
  font-family: ui-monospace, Consolas, monospace;
}
.fd-spec-pill.accent {
  background: var(--blue-soft);
  border-color: var(--blue-border);
  color: var(--blue-ink);
}
.fd-spec-pill.green {
  background: color-mix(in srgb, var(--green) 13%, transparent);
  border-color: color-mix(in srgb, var(--green) 35%, transparent);
  color: var(--green);
}
.fd-spec-pill.gold {
  background: color-mix(in srgb, var(--gold) 13%, transparent);
  border-color: color-mix(in srgb, var(--gold) 35%, transparent);
  color: var(--gold);
}

.fd-overview {
  margin: 0;
  font-size: 13px;
  line-height: 1.65;
  color: var(--txt-dim);
  display: -webkit-box;
  -webkit-line-clamp: 3;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

.fd-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 4px;
}
.fd-play-btn {
  height: 36px !important;
  padding: 0 18px !important;
  font-size: 13.5px !important;
  font-weight: 700 !important;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  border-radius: 10px !important;
}

.fd-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 18px 26px 24px;
  display: flex;
  flex-direction: column;
  gap: 20px;
}

.fd-section {
  display: flex;
  flex-direction: column;
  gap: 9px;
}
.fd-sec-title {
  font-size: 12px;
  font-weight: 700;
  letter-spacing: 0.4px;
  color: var(--txt-faint);
}

.fd-tag-groups {
  display: flex;
  flex-direction: column;
  gap: 7px;
}
.fd-tag-row {
  display: flex;
  align-items: flex-start;
  gap: 10px;
}
.fd-tag-lbl {
  flex: none;
  width: 42px;
  padding-top: 4px;
  font-size: 12px;
  color: var(--txt-faint);
}
.fd-tag-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.fd-chip {
  height: 26px;
  padding: 0 10px;
  border-radius: 999px;
  border: 1px solid var(--line-soft);
  background: var(--bg-pill);
  color: var(--txt);
  font-size: 12px;
  cursor: pointer;
  transition: background-color 0.15s ease, border-color 0.15s ease, color 0.15s ease, transform 0.14s var(--cinema-spring);
}
.fd-chip:hover {
  background: var(--blue-soft);
  border-color: var(--blue-border);
  color: var(--blue-ink);
  transform: translateY(-1px);
}

.fd-shelf {
  display: flex;
  gap: 12px;
  overflow-x: auto;
  padding-bottom: 4px;
}
.fd-mini-card {
  flex: none;
  width: 158px;
  padding: 0;
  border: 1px solid var(--line-soft);
  border-radius: 12px;
  background: var(--bg-card);
  color: var(--txt);
  text-align: left;
  overflow: hidden;
  cursor: pointer;
  transition: transform 0.2s var(--cinema-spring), border-color 0.16s ease, box-shadow 0.2s ease;
}
.fd-mini-card:hover {
  transform: translateY(-3px);
  border-color: var(--blue-border);
  box-shadow: var(--cinema-shadow-card-hover);
}
.fd-mini-cover {
  position: relative;
  width: 100%;
  aspect-ratio: 16 / 10;
  background: linear-gradient(
    145deg,
    hsl(var(--hue, 215), 34%, 30%),
    hsl(calc(var(--hue, 215) + 25), 30%, 20%)
  );
  overflow: hidden;
}
.fd-mini-cover img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.fd-sim-badge {
  position: absolute;
  top: 6px;
  right: 6px;
  padding: 1px 6px;
  border-radius: 6px;
  background: rgba(10, 12, 18, 0.78);
  color: #ffffff;
  font-size: 10px;
  font-weight: 700;
  font-family: ui-monospace, Consolas, monospace;
}
.fd-mini-title {
  padding: 7px 9px 9px;
  font-size: 12px;
  font-weight: 600;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.fd-shots {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(170px, 1fr));
  gap: 8px;
}
.fd-shot-btn {
  padding: 0;
  border: 1px solid var(--line-soft);
  border-radius: 10px;
  overflow: hidden;
  background: var(--bg-subtle);
  aspect-ratio: 16 / 9;
  cursor: zoom-in;
  transition: transform 0.18s var(--cinema-spring), border-color 0.16s ease;
}
.fd-shot-btn:hover {
  transform: scale(1.02);
  border-color: var(--blue-border);
}
.fd-shot-btn img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

.fd-comments {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(280px, 1fr));
  gap: 10px;
}
.fd-comment {
  padding: 11px 13px;
  border-radius: 12px;
  background: var(--bg-subtle);
  border: 1px solid var(--line-soft);
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.fd-comment-head {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
}
.fd-comment-author {
  font-weight: 700;
  color: var(--txt);
}
.fd-comment-body {
  font-size: 12.5px;
  line-height: 1.55;
  color: var(--txt-dim);
  white-space: pre-wrap;
}

.fd-path-foot {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 12px;
  border-radius: 10px;
  background: var(--bg-inset);
  border: 1px solid var(--line-soft);
  font-size: 11.5px;
}
.fd-path-foot code {
  font-family: ui-monospace, Consolas, monospace;
  color: var(--txt-dim);
  word-break: break-all;
}

.fd-fix-box {
  padding: 14px 16px;
  border-radius: 14px;
  background: var(--bg-subtle);
  border: 1.5px solid var(--blue-border);
}
.fd-fix-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.fd-fix-list {
  margin-top: 10px;
  display: flex;
  flex-direction: column;
  gap: 7px;
  max-height: 240px;
  overflow-y: auto;
}
.fd-fix-row {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 10px;
  border-radius: 10px;
  background: var(--bg-surface);
  border: 1px solid var(--line-soft);
}
.fd-fix-poster {
  width: 38px;
  height: 54px;
  border-radius: 6px;
  object-fit: cover;
  flex: none;
}

.fd-lightbox {
  position: fixed;
  inset: 0;
  z-index: 90;
  background: rgba(6, 8, 12, 0.9);
  backdrop-filter: blur(12px);
  display: grid;
  place-items: center;
  cursor: zoom-out;
}
.fd-lightbox img {
  max-width: 92vw;
  max-height: 90vh;
  border-radius: 12px;
  box-shadow: 0 24px 70px rgba(0, 0, 0, 0.75);
}
.fd-lb-close {
  position: fixed;
  top: 20px;
  right: 24px;
  width: 38px;
  height: 38px;
  border-radius: 50%;
  border: 1px solid rgba(255, 255, 255, 0.24);
  background: rgba(20, 24, 34, 0.8);
  color: #fff;
  font-size: 16px;
  cursor: pointer;
}
</style>
