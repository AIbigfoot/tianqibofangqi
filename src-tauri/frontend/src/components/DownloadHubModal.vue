<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import SlidingSegmented from '@/components/SlidingSegmented.vue';
import TactileIcon from '@/components/TactileIcon.vue';
import {
  dlApi,
  type AlistSettingsView,
  type ParsedLinkView,
  type UnifiedDownloadTaskView,
} from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  close: [];
  playStream: [itemId: string, title: string];
  activeCountChange: [count: number];
  toast: [msg: string];
}>();

type TabId = 'queue' | 'cloud';
const activeTab = ref<TabId>('queue');
const tabOptions = [
  { value: 'queue', label: '下载队列 & 新建任务' },
  { value: 'cloud', label: 'Alist 云端离线 & 引擎' },
];

const linkText = ref('');
const parsedPreview = ref<ParsedLinkView[]>([]);
const submitting = ref(false);
const preferAlist = ref(false);
const tasks = ref<UnifiedDownloadTaskView[]>([]);

const alist = ref<AlistSettingsView>({
  endpoint: '',
  hasToken: false,
  targetPath: '/Downloads',
  tool: 'SimpleHttp',
  downloadDir: '',
});
const alistToken = ref('');
const savingAlist = ref(false);

let pollTimer: ReturnType<typeof setInterval> | null = null;

function formatBytes(n: number | null | undefined): string {
  if (!n || n <= 0) return '—';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v.toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}

function formatSpeed(bps: number): string {
  if (!bps || bps <= 0) return '0 B/s';
  return `${formatBytes(bps)}/s`;
}

const activeTaskCount = computed(
  () =>
    tasks.value.filter((t) =>
      ['live', 'initializing', 'downloading'].includes(t.state),
    ).length,
);

watch(activeTaskCount, (n) => emit('activeCountChange', n));

let parseDebounce: ReturnType<typeof setTimeout> | null = null;
watch(linkText, (val) => {
  if (parseDebounce) clearTimeout(parseDebounce);
  if (!val.trim()) {
    parsedPreview.value = [];
    return;
  }
  parseDebounce = setTimeout(async () => {
    try {
      parsedPreview.value = await dlApi.parseLinks(val);
    } catch {
      parsedPreview.value = [];
    }
  }, 180);
});

async function refreshTasks() {
  try {
    tasks.value = await dlApi.listTasks();
  } catch {
    /* ignore */
  }
}

async function loadAlist() {
  try {
    alist.value = await dlApi.alistSettings();
  } catch {
    /* ignore */
  }
}

async function submitLinks() {
  if (!linkText.value.trim() || submitting.value) return;
  submitting.value = true;
  try {
    const msg = await dlApi.submitLinks(linkText.value, preferAlist.value);
    emit('toast', msg || '任务已添加');
    linkText.value = '';
    parsedPreview.value = [];
    await refreshTasks();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    submitting.value = false;
  }
}

async function importTorrentFile() {
  submitting.value = true;
  try {
    const msg = await dlApi.pickAndAddTorrent();
    if (msg) {
      emit('toast', msg);
      await refreshTasks();
    }
  } catch (err) {
    emit('toast', String(err));
  } finally {
    submitting.value = false;
  }
}

async function runAction(
  task: UnifiedDownloadTaskView,
  action: 'pause' | 'resume' | 'delete' | 'forget' | 'open_folder',
) {
  try {
    await dlApi.taskAction(task.id, action);
    await refreshTasks();
  } catch (err) {
    emit('toast', String(err));
  }
}

async function playBtStream(task: UnifiedDownloadTaskView) {
  try {
    const res = await dlApi.playBtStream(task.id);
    emit('toast', `▶ 磁链边下边播已就绪：${res.title}`);
    emit('close');
    emit('playStream', res.itemId, res.title);
  } catch (err) {
    emit('toast', String(err));
  }
}

async function launchExternal(uri: string | null) {
  if (!uri) return;
  try {
    await dlApi.openExternalUri(uri);
    emit('toast', '已唤起本机默认协议客户端（迅雷 / aMule）');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function saveAlist() {
  savingAlist.value = true;
  try {
    alist.value = await dlApi.saveAlistSettings(
      alist.value.endpoint,
      alistToken.value,
      alist.value.targetPath,
      alist.value.tool,
    );
    alistToken.value = '';
    emit('toast', 'Alist 云端离线配置已加密保存');
  } catch (err) {
    emit('toast', String(err));
  } finally {
    savingAlist.value = false;
  }
}

watch(
  () => props.visible,
  (open) => {
    if (open) {
      void refreshTasks();
      void loadAlist();
      if (!pollTimer) {
        pollTimer = setInterval(() => void refreshTasks(), 1500);
      }
    } else if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
  },
);

onBeforeUnmount(() => {
  if (pollTimer) clearInterval(pollTimer);
  if (parseDebounce) clearTimeout(parseDebounce);
});
</script>

<template>
  <Transition name="cinema-modal">
    <div v-if="visible" class="modal" @click.self="emit('close')">
      <div class="modal-card dl-card">
        <div class="dl-head">
          <div style="display: flex; align-items: center; gap: 10px">
            <span class="dl-head-ico"><TactileIcon name="download" :size="18" /></span>
            <div>
              <h3 style="margin: 0">Nior 全协议下载中心</h3>
              <p class="muted" style="margin: 2px 0 0; font-size: 12px">
                原生 Rust BT 引擎（磁链 / .torrent 种子 + 边下边播）· HTTP 续传 · ED2K 解析与 Alist 离线秒传
              </p>
            </div>
          </div>
          <button class="icon-pill-btn" type="button" @click="emit('close')">✕</button>
        </div>

        <SlidingSegmented
          :model-value="activeTab"
          :options="tabOptions"
          size="sm"
          block
          @update:model-value="(v) => (activeTab = v as TabId)"
        />

        <!-- Tab 1: 新建下载 & 实时任务队列 -->
        <div v-if="activeTab === 'queue'" class="dl-body">
          <div class="dl-box">
            <textarea
              v-model="linkText"
              class="dl-textarea"
              rows="3"
              spellcheck="false"
              placeholder="粘贴一条或多条链接（每行一条）：&#10;magnet:?xt=urn:btih:...   |   ed2k://|file|...   |   https://.../movie.mp4"
            />

            <!-- 智能协议识别预览 -->
            <div v-if="parsedPreview.length" class="dl-preview-list">
              <div v-for="(p, i) in parsedPreview.slice(0, 5)" :key="i" class="dl-preview-row">
                <span class="dl-proto" :class="p.protocol">{{ p.protocol.toUpperCase() }}</span>
                <span class="dl-prev-name">{{ p.displayName }}</span>
                <span v-if="p.sizeBytes" class="dl-prev-size">{{ formatBytes(p.sizeBytes) }}</span>
              </div>
            </div>

            <div class="dl-actions-row">
              <button class="btn primary" type="button" :disabled="submitting" @click="submitLinks">
                {{ submitting ? '正在启动...' : '开始下载' }}
              </button>
              <button class="btn" type="button" :disabled="submitting" @click="importTorrentFile">
                📂 导入 .torrent 种子
              </button>
              <label v-if="alist.endpoint" class="dl-check">
                <input v-model="preferAlist" type="checkbox" />
                <span>优先推至 Alist 离线</span>
              </label>
              <div class="grow" />
              <span class="muted" style="font-size: 11px">
                保存目录：{{ alist.downloadDir || '数据目录/downloads' }}
              </span>
            </div>
          </div>

          <!-- 实时任务列表 -->
          <div class="dl-task-list">
            <div v-if="!tasks.length" class="dl-empty">
              <TactileIcon name="magnet" :size="28" />
              <div style="margin-top: 8px; font-weight: 600">暂无活动下载任务</div>
              <div class="muted" style="font-size: 12px; margin-top: 3px">
                粘贴磁链（magnet:?）、导入 .torrent 种子或粘贴 ed2k:// 链接立即开下；磁链任务支持直接「边下边播」
              </div>
            </div>

            <div v-for="t in tasks" :key="t.id" class="dl-task-row">
              <div class="dl-task-top">
                <span class="dl-proto" :class="t.protocol">{{ t.protocol.toUpperCase() }}</span>
                <div class="dl-task-name" :title="t.name">{{ t.name }}</div>
                <span class="dl-state">{{ t.state }}</span>
              </div>

              <div class="dl-bar">
                <div class="dl-bar-fill" :style="{ width: `${Math.min(100, t.progress)}%` }" />
              </div>

              <div class="dl-task-foot">
                <span class="dl-stat">
                  {{ t.progress.toFixed(1) }}% · {{ formatBytes(t.downloadedBytes) }} / {{ formatBytes(t.totalBytes) }}
                </span>
                <span v-if="t.speedBps > 0" class="dl-speed">↓ {{ formatSpeed(t.speedBps) }}</span>
                <span v-if="t.peers > 0" class="dl-stat">{{ t.peers }} Peers</span>
                <div class="grow" />

                <button
                  v-if="t.canStream"
                  class="btn primary dl-mini"
                  type="button"
                  title="利用 librqbit 顺序优先分片，立即启动 libmpv 边下边播"
                  @click="playBtStream(t)"
                >
                  ▶ 边下边播
                </button>
                <button
                  v-if="t.protocol === 'ed2k' && t.rawUri"
                  class="btn primary dl-mini"
                  type="button"
                  @click="launchExternal(t.rawUri)"
                >
                  ⚡ 唤起迅雷 / aMule
                </button>
                <button
                  v-if="t.engine === 'librqbit' && t.state === 'live'"
                  class="btn dl-mini"
                  type="button"
                  @click="runAction(t, 'pause')"
                >
                  暂停
                </button>
                <button
                  v-if="t.engine === 'librqbit' && t.state === 'paused'"
                  class="btn dl-mini"
                  type="button"
                  @click="runAction(t, 'resume')"
                >
                  继续
                </button>
                <button class="btn ghost dl-mini" type="button" @click="runAction(t, 'open_folder')">
                  目录
                </button>
                <button class="btn ghost dl-mini" type="button" @click="runAction(t, 'forget')">
                  移除
                </button>
              </div>
              <div v-if="t.error" class="dl-err">{{ t.error }}</div>
            </div>
          </div>
        </div>

        <!-- Tab 2: Alist 云端离线（秒杀 ed2k / 冷门磁链） -->
        <div v-else class="dl-body">
          <div class="dl-box">
            <div style="font-size: 13.5px; font-weight: 600; margin-bottom: 4px">
              ☁️ Alist 云端离线下载（推荐用于 ed2k:// 与冷门死种秒传）
            </div>
            <p class="muted" style="font-size: 12px; margin: 0 0 12px; line-height: 1.55">
              配置你的 Alist 地址后，Nior 会自动把 <code>ed2k://</code> 链接一键提交到 Alist 绑定的
              115 / PikPak / 夸克 / qBittorrent / Aria2 离线下载，秒存完成后配合 WebDAV 挂载即可零落盘秒播。
            </p>
            <div class="pin-grid">
              <input
                v-model="alist.endpoint"
                class="dir-input"
                type="text"
                placeholder="Alist 地址（如 http://192.168.1.10:5244）"
                style="margin: 0"
              />
              <input
                v-model="alistToken"
                class="dir-input"
                type="password"
                :placeholder="alist.hasToken ? '已加密保存 Token（留空保留）' : 'Alist API Token（加密存系统凭据）'"
                style="margin: 0"
              />
              <input
                v-model="alist.targetPath"
                class="dir-input"
                type="text"
                placeholder="保存路径（如 /PikPak/Cinema）"
                style="margin: 0"
              />
              <select v-model="alist.tool" class="select">
                <option value="115 Cloud">115 Cloud（支持 ed2k / 磁链）</option>
                <option value="PikPak">PikPak（支持 ed2k / 磁链）</option>
                <option value="qBittorrent">qBittorrent</option>
                <option value="aria2">aria2</option>
                <option value="SimpleHttp">SimpleHttp</option>
              </select>
            </div>
            <div style="display: flex; justify-content: flex-end; margin-top: 12px">
              <button class="btn primary" type="button" :disabled="savingAlist" @click="saveAlist">
                {{ savingAlist ? '保存中...' : '保存云端离线配置' }}
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.dl-card {
  width: min(820px, 94vw);
  max-height: 86vh;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.dl-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.dl-head-ico {
  width: 36px;
  height: 36px;
  border-radius: 10px;
  background: var(--blue-soft);
  color: var(--blue-ink);
  display: grid;
  place-items: center;
  flex: none;
}
.dl-body {
  display: flex;
  flex-direction: column;
  gap: 12px;
  overflow-y: auto;
}
.dl-box {
  padding: 14px;
  border-radius: 14px;
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
}
.dl-textarea {
  width: 100%;
  resize: vertical;
  padding: 10px 12px;
  border-radius: 10px;
  border: 1px solid var(--line);
  background: var(--bg-surface);
  color: var(--txt);
  font-family: ui-monospace, Consolas, monospace;
  font-size: 12px;
  line-height: 1.5;
  outline: none;
}
.dl-textarea:focus {
  border-color: var(--blue);
  box-shadow: 0 0 0 3px var(--cinema-accent-glow);
}
.dl-preview-list {
  margin-top: 8px;
  display: flex;
  flex-direction: column;
  gap: 5px;
}
.dl-preview-row {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
  padding: 5px 8px;
  border-radius: 8px;
  background: var(--bg-surface);
  border: 1px solid var(--line-soft);
}
.dl-prev-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.dl-prev-size {
  font-family: ui-monospace, Consolas, monospace;
  font-size: 11px;
  color: var(--txt-faint);
}
.dl-actions-row {
  margin-top: 10px;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}
.dl-check {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 12px;
  color: var(--txt-dim);
  cursor: pointer;
}
.dl-task-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.dl-empty {
  padding: 32px 16px;
  text-align: center;
  color: var(--txt-dim);
  border-radius: 14px;
  border: 1px dashed var(--line);
}
.dl-task-row {
  padding: 12px 14px;
  border-radius: 14px;
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.dl-task-top {
  display: flex;
  align-items: center;
  gap: 8px;
}
.dl-task-name {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  font-weight: 600;
  color: var(--txt);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.dl-proto {
  padding: 2px 7px;
  border-radius: 6px;
  font-size: 10px;
  font-weight: 700;
  letter-spacing: 0.4px;
  background: var(--blue-soft);
  color: var(--blue-ink);
  flex: none;
}
.dl-proto.ed2k {
  background: rgba(217, 130, 24, 0.16);
  color: var(--gold);
}
.dl-proto.http {
  background: rgba(22, 163, 74, 0.15);
  color: var(--green);
}
.dl-state {
  font-size: 11px;
  color: var(--txt-faint);
  font-family: ui-monospace, Consolas, monospace;
}
.dl-bar {
  height: 5px;
  border-radius: 999px;
  background: var(--line-soft);
  overflow: hidden;
}
.dl-bar-fill {
  height: 100%;
  border-radius: 999px;
  background: linear-gradient(90deg, var(--blue), #8b5cf6);
  transition: width 0.35s ease;
}
.dl-task-foot {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}
.dl-stat {
  font-size: 11.5px;
  color: var(--txt-faint);
  font-family: ui-monospace, Consolas, monospace;
}
.dl-speed {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--green);
  font-family: ui-monospace, Consolas, monospace;
}
.dl-mini {
  height: 26px !important;
  padding: 0 10px !important;
  font-size: 12px !important;
}
.dl-err {
  font-size: 11.5px;
  color: var(--gold);
}
</style>
