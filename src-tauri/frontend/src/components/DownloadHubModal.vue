<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import SlidingSegmented from '@/components/SlidingSegmented.vue';
import TactileIcon from '@/components/TactileIcon.vue';
import {
  dlApi,
  type AlistSettingsView,
  type ParsedLinkView,
  type TorrentFileItemView,
  type TorrentInspectView,
  type UnifiedDownloadTaskView,
  type VideoDownloadSettingsView,
} from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  close: [];
  playStream: [itemId: string, title: string];
  activeCountChange: [count: number];
  libraryChanged: [];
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
const videoOnly = ref(true);
const tasks = ref<UnifiedDownloadTaskView[]>([]);
const clipboardHint = ref('');

// 下载前预检确认框（先解析种子/磁链文件清单，仅默认勾选主视频与字幕，确认后再开下）
const inspecting = ref(false);
const pendingInspect = ref<TorrentInspectView | null>(null);
const inspectSelected = ref<Set<number>>(new Set());

const firstMagnetLink = computed(() => {
  const line = linkText.value
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find((l) => /^magnet:\?/i.test(l));
  return line || '';
});

const inspectSelectedBytes = computed(() => {
  if (!pendingInspect.value) return 0;
  return pendingInspect.value.files
    .filter((f) => inspectSelected.value.has(f.index))
    .reduce((sum, f) => sum + f.length, 0);
});

// 独立视频下载目录配置（与元数据/杂项下载完全解耦）
const videoCfg = ref<VideoDownloadSettingsView>({
  videoDir: '',
  speedLimitKbps: 0,
  autoImport: true,
});
const importingDir = ref(false);

// BT/磁链选择性单文件下载抽屉状态
const filePickerTaskId = ref<string | null>(null);
const filePickerLoading = ref(false);
const filePickerSaving = ref(false);
const filePickerItems = ref<TorrentFileItemView[]>([]);
const filePickerSelected = ref<Set<number>>(new Set());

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

async function loadVideoSettings() {
  try {
    videoCfg.value = await dlApi.videoSettings();
  } catch {
    /* ignore */
  }
}

async function pickVideoDir() {
  try {
    const next = await dlApi.pickVideoDownloadDir();
    if (next) {
      videoCfg.value = next;
      emit('toast', `🎬 视频专属下载目录已更新：${next.videoDir}`);
    }
  } catch (err) {
    emit('toast', String(err));
  }
}

async function updateVideoSettings(speedKbps: number, autoImport: boolean) {
  try {
    videoCfg.value = await dlApi.saveVideoSettings(videoCfg.value.videoDir, speedKbps, autoImport);
    const limitTxt = speedKbps > 0 ? `${(speedKbps / 1024).toFixed(speedKbps % 1024 === 0 ? 0 : 1)} MB/s` : '不限速';
    emit('toast', `下载设置已生效（限速：${limitTxt}）`);
  } catch (err) {
    emit('toast', String(err));
  }
}

async function scanVideoDirToLibrary() {
  if (importingDir.value) return;
  importingDir.value = true;
  try {
    const added = await dlApi.importVideoDirToLibrary();
    emit('toast', added > 0 ? `📥 已将视频下载目录扫描入库（新增 ${added} 部影片）` : '📥 视频下载目录已同步入库，暂无新增影片');
    emit('libraryChanged');
  } catch (err) {
    emit('toast', String(err));
  } finally {
    importingDir.value = false;
  }
}

async function detectClipboardLinks() {
  try {
    const txt = (await navigator.clipboard?.readText())?.trim() || '';
    if (!txt || txt === linkText.value.trim()) {
      clipboardHint.value = '';
      return;
    }
    const lines = txt
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => /^(magnet:\?|ed2k:\/\/)/i.test(l));
    clipboardHint.value = lines.length ? lines.join('\n') : '';
  } catch {
    clipboardHint.value = '';
  }
}

function applyClipboardHint() {
  if (!clipboardHint.value) return;
  linkText.value = linkText.value.trim()
    ? `${linkText.value.trim()}\n${clipboardHint.value}`
    : clipboardHint.value;
  clipboardHint.value = '';
}

async function toggleFilePicker(task: UnifiedDownloadTaskView) {
  if (filePickerTaskId.value === task.id) {
    filePickerTaskId.value = null;
    return;
  }
  filePickerTaskId.value = task.id;
  filePickerLoading.value = true;
  filePickerItems.value = [];
  try {
    const list = await dlApi.torrentFiles(task.id);
    filePickerItems.value = list;
    filePickerSelected.value = new Set(list.filter((f) => f.included).map((f) => f.index));
  } catch (err) {
    emit('toast', String(err));
    filePickerTaskId.value = null;
  } finally {
    filePickerLoading.value = false;
  }
}

function toggleFileIndex(idx: number) {
  const next = new Set(filePickerSelected.value);
  if (next.has(idx)) next.delete(idx);
  else next.add(idx);
  filePickerSelected.value = next;
}

function selectVideoAndSubsOnly() {
  const picks = filePickerItems.value
    .filter((f) => f.isVideo || f.isSubtitle)
    .map((f) => f.index);
  filePickerSelected.value = new Set(picks.length ? picks : filePickerItems.value.map((f) => f.index));
}

function selectAllFiles() {
  filePickerSelected.value = new Set(filePickerItems.value.map((f) => f.index));
}

async function applyFileSelection(taskId: string) {
  const chosen = Array.from(filePickerSelected.value).sort((a, b) => a - b);
  if (!chosen.length) {
    emit('toast', '请至少保留勾选 1 个文件');
    return;
  }
  filePickerSaving.value = true;
  try {
    await dlApi.updateTorrentFiles(taskId, chosen);
    emit('toast', `已更新下载文件选择（保留 ${chosen.length} / ${filePickerItems.value.length} 个文件）`);
    filePickerTaskId.value = null;
    await refreshTasks();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    filePickerSaving.value = false;
  }
}

async function submitLinks() {
  if (!linkText.value.trim() || submitting.value) return;
  submitting.value = true;
  try {
    const msg = await dlApi.submitLinks(linkText.value, preferAlist.value, videoOnly.value);
    emit('toast', msg || '任务已添加');
    linkText.value = '';
    parsedPreview.value = [];
    pendingInspect.value = null;
    await refreshTasks();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    submitting.value = false;
  }
}

async function importTorrentFile() {
  if (inspecting.value || submitting.value) return;
  inspecting.value = true;
  try {
    const res = await dlApi.pickTorrentForInspect();
    if (res) {
      pendingInspect.value = res;
      inspectSelected.value = new Set(res.files.filter((f) => f.included).map((f) => f.index));
    }
  } catch (err) {
    emit('toast', String(err));
  } finally {
    inspecting.value = false;
  }
}

async function inspectMagnetBeforeDownload() {
  if (!firstMagnetLink.value || inspecting.value) return;
  inspecting.value = true;
  try {
    const res = await dlApi.inspectTorrent(firstMagnetLink.value, false);
    pendingInspect.value = res;
    inspectSelected.value = new Set(res.files.filter((f) => f.included).map((f) => f.index));
  } catch (err) {
    emit('toast', String(err));
  } finally {
    inspecting.value = false;
  }
}

function toggleInspectIdx(idx: number) {
  const next = new Set(inspectSelected.value);
  if (next.has(idx)) next.delete(idx);
  else next.add(idx);
  inspectSelected.value = next;
}

function inspectPickSmartVideo() {
  if (!pendingInspect.value) return;
  const files = pendingInspect.value.files;
  const hasMain = files.some((f) => f.isVideo && f.length >= 15 * 1024 * 1024);
  const picks = files
    .filter((f) => {
      if (f.isSubtitle) return true;
      if (!f.isVideo) return false;
      if (hasMain && f.length < 15 * 1024 * 1024) return false;
      return true;
    })
    .map((f) => f.index);
  inspectSelected.value = new Set(picks.length ? picks : files.map((f) => f.index));
}

function inspectPickAll() {
  if (!pendingInspect.value) return;
  inspectSelected.value = new Set(pendingInspect.value.files.map((f) => f.index));
}

async function confirmInspectDownload() {
  if (!pendingInspect.value || submitting.value) return;
  const chosen = Array.from(inspectSelected.value).sort((a, b) => a - b);
  if (!chosen.length) {
    emit('toast', '请至少勾选 1 个要下载的文件');
    return;
  }
  submitting.value = true;
  try {
    const msg = await dlApi.submitBtWithFiles(
      pendingInspect.value.source,
      pendingInspect.value.isFilePath,
      chosen,
    );
    emit('toast', msg);
    if (!pendingInspect.value.isFilePath) {
      linkText.value = '';
      parsedPreview.value = [];
    }
    pendingInspect.value = null;
    await refreshTasks();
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

let pollBusy = false;

watch(
  () => props.visible,
  (open) => {
    if (open) {
      void refreshTasks();
      void loadAlist();
      void loadVideoSettings();
      void detectClipboardLinks();
      if (!pollTimer) {
        pollTimer = setInterval(async () => {
          if (pollBusy || activeTab.value !== 'queue' || tasks.value.length === 0) return;
          pollBusy = true;
          try {
            await refreshTasks();
          } finally {
            pollBusy = false;
          }
        }, 1500);
      }
    } else if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
      pollBusy = false;
      filePickerTaskId.value = null;
    }
  },
  { immediate: true },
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
          <!-- 🎬 独立视频专属下载目录 & 实时限速配置栏 -->
          <div class="dl-video-dir-bar">
            <div class="dl-video-dir-top">
              <span class="dl-dir-badge">🎬 视频下载目录</span>
              <span class="dl-dir-path" :title="videoCfg.videoDir || alist.downloadDir">
                {{ videoCfg.videoDir || alist.downloadDir || '数据目录/videos' }}
              </span>
              <button class="btn dl-mini" type="button" @click="pickVideoDir">📂 更改目录</button>
              <button
                class="btn dl-mini"
                type="button"
                :disabled="importingDir"
                title="将该目录作为本地片库扫描入库，刷新海报墙"
                @click="scanVideoDirToLibrary"
              >
                {{ importingDir ? '入库中...' : '📥 扫描入库' }}
              </button>
            </div>
            <div class="dl-video-dir-opts">
              <label class="dl-speed-sel">
                <span class="muted">下载限速</span>
                <select
                  class="select dl-mini-sel"
                  :value="videoCfg.speedLimitKbps"
                  @change="(e) => updateVideoSettings(Number((e.target as HTMLSelectElement).value), videoCfg.autoImport)"
                >
                  <option :value="0">不限速（满速）</option>
                  <option :value="2048">2 MB/s</option>
                  <option :value="5120">5 MB/s</option>
                  <option :value="10240">10 MB/s</option>
                  <option :value="20480">20 MB/s</option>
                </select>
              </label>
              <label class="dl-check">
                <input
                  type="checkbox"
                  :checked="videoCfg.autoImport"
                  @change="(e) => updateVideoSettings(videoCfg.speedLimitKbps, (e.target as HTMLInputElement).checked)"
                />
                <span>下载完成自动入库</span>
              </label>
              <div class="grow" />
              <span class="muted" style="font-size: 11px" :title="`其他/杂项下载目录：${alist.downloadDir || '数据目录/downloads'}`">
                与其他下载独立隔离
              </span>
            </div>
          </div>

          <!-- 剪贴板磁链 / ED2K 智能发现提示条 -->
          <div v-if="clipboardHint" class="dl-clip-banner">
            <span class="dl-clip-txt">📋 检测到剪贴板中有磁链 / ED2K 链接</span>
            <button class="btn primary dl-mini" type="button" @click="applyClipboardHint">一键填入</button>
            <button class="btn ghost dl-mini" type="button" @click="clipboardHint = ''">忽略</button>
          </div>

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
              <button class="btn primary" type="button" :disabled="submitting || inspecting" @click="submitLinks">
                {{ submitting ? '正在启动...' : '开始下载' }}
              </button>
              <button
                v-if="firstMagnetLink"
                class="btn"
                type="button"
                :disabled="inspecting || submitting"
                title="先解析磁链文件清单，自由勾选要下载的视频后再写入磁盘"
                @click="inspectMagnetBeforeDownload"
              >
                {{ inspecting ? '正在拉取元数据...' : '📋 预选文件' }}
              </button>
              <button class="btn" type="button" :disabled="submitting || inspecting" @click="importTorrentFile">
                {{ inspecting ? '解析中...' : '📂 导入 .torrent 选文件' }}
              </button>
              <label class="dl-check" title="开启后 BT/磁链自动过滤广告图文、TXT、HTML 与贴片小视频，仅下主视频与字幕">
                <input v-model="videoOnly" type="checkbox" />
                <span>🎬 仅下视频与字幕</span>
              </label>
              <label v-if="alist.endpoint" class="dl-check">
                <input v-model="preferAlist" type="checkbox" />
                <span>优先推至 Alist 离线</span>
              </label>
            </div>
          </div>

          <!-- 下载前预检选文件确认卡片（零落盘先选文件，默认仅勾选主视频与字幕） -->
          <div v-if="pendingInspect" class="dl-inspect-card">
            <div class="dl-file-head">
              <div>
                <div style="font-size: 13px; font-weight: 700">
                  📋 确认下载文件 · {{ pendingInspect.name }}
                </div>
                <div class="muted" style="font-size: 11.5px; margin-top: 2px">
                  已选 {{ inspectSelected.size }} / {{ pendingInspect.files.length }} 个文件（共
                  {{ formatBytes(inspectSelectedBytes) }} / {{ formatBytes(pendingInspect.totalBytes) }}）· 已自动过滤垃圾广告文件
                </div>
              </div>
              <div class="grow" />
              <button class="btn dl-mini" type="button" @click="inspectPickSmartVideo">🎬 仅选主视频与字幕</button>
              <button class="btn ghost dl-mini" type="button" @click="inspectPickAll">全选</button>
              <button class="btn ghost dl-mini" type="button" @click="pendingInspect = null">取消</button>
              <button
                class="btn primary dl-mini"
                type="button"
                :disabled="submitting"
                @click="confirmInspectDownload"
              >
                {{ submitting ? '启动中...' : '确认开始下载' }}
              </button>
            </div>
            <div class="dl-file-list">
              <label
                v-for="f in pendingInspect.files"
                :key="f.index"
                class="dl-file-row"
                :class="{ picked: inspectSelected.has(f.index) }"
              >
                <input
                  type="checkbox"
                  :checked="inspectSelected.has(f.index)"
                  @change="toggleInspectIdx(f.index)"
                />
                <span v-if="f.isVideo" class="dl-tag-vid">VIDEO</span>
                <span v-else-if="f.isSubtitle" class="dl-tag-sub">SUB</span>
                <span class="dl-file-name" :title="f.name">{{ f.name }}</span>
                <span class="dl-prev-size">{{ formatBytes(f.length) }}</span>
              </label>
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
                  v-if="t.engine === 'librqbit'"
                  class="btn dl-mini"
                  type="button"
                  title="选择种子内要下载的视频与字幕文件，过滤垃圾广告文件"
                  @click="toggleFilePicker(t)"
                >
                  {{ filePickerTaskId === t.id ? '收起文件' : '📋 选文件' }}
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

              <!-- 种子文件选择抽屉（支持「仅选视频与字幕」一键过滤） -->
              <div v-if="filePickerTaskId === t.id" class="dl-file-drawer">
                <div class="dl-file-head">
                  <span style="font-size: 12px; font-weight: 600">
                    选择下载文件（已选 {{ filePickerSelected.size }} / {{ filePickerItems.length }}）
                  </span>
                  <div class="grow" />
                  <button class="btn dl-mini" type="button" @click="selectVideoAndSubsOnly">🎬 仅选视频与字幕</button>
                  <button class="btn ghost dl-mini" type="button" @click="selectAllFiles">全选</button>
                  <button
                    class="btn primary dl-mini"
                    type="button"
                    :disabled="filePickerSaving"
                    @click="applyFileSelection(t.id)"
                  >
                    {{ filePickerSaving ? '应用中...' : '应用选择' }}
                  </button>
                </div>
                <div v-if="filePickerLoading" class="muted" style="font-size: 12px; padding: 8px 0">
                  正在读取种子文件清单（磁链需先获取元数据）...
                </div>
                <div v-else class="dl-file-list">
                  <label
                    v-for="f in filePickerItems"
                    :key="f.index"
                    class="dl-file-row"
                    :class="{ picked: filePickerSelected.has(f.index) }"
                  >
                    <input
                      type="checkbox"
                      :checked="filePickerSelected.has(f.index)"
                      @change="toggleFileIndex(f.index)"
                    />
                    <span v-if="f.isVideo" class="dl-tag-vid">VIDEO</span>
                    <span v-else-if="f.isSubtitle" class="dl-tag-sub">SUB</span>
                    <span class="dl-file-name" :title="f.name">{{ f.name }}</span>
                    <span class="dl-prev-size">{{ formatBytes(f.length) }}</span>
                  </label>
                </div>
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
  max-height: calc(100vh - 108px);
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
.dl-video-dir-bar {
  padding: 11px 14px;
  border-radius: 14px;
  background: var(--bg-surface);
  border: 1px solid var(--line);
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.dl-video-dir-top {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.dl-dir-badge {
  padding: 3px 8px;
  border-radius: 7px;
  background: var(--blue-soft);
  color: var(--blue-ink);
  font-size: 11.5px;
  font-weight: 700;
  flex: none;
}
.dl-dir-path {
  flex: 1;
  min-width: 140px;
  font-family: ui-monospace, Consolas, monospace;
  font-size: 12px;
  color: var(--txt);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.dl-video-dir-opts {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}
.dl-speed-sel {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
}
.dl-mini-sel {
  height: 26px !important;
  padding: 0 8px !important;
  font-size: 12px !important;
  border-radius: 7px;
}
.dl-clip-banner {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 12px;
  border-radius: 12px;
  background: var(--blue-soft);
  border: 1px solid var(--blue);
}
.dl-clip-txt {
  flex: 1;
  font-size: 12.5px;
  font-weight: 600;
  color: var(--blue-ink);
}
.dl-file-drawer {
  margin-top: 4px;
  padding: 10px 12px;
  border-radius: 10px;
  background: var(--bg-surface);
  border: 1px solid var(--line);
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.dl-inspect-card {
  padding: 12px 14px;
  border-radius: 14px;
  background: var(--bg-surface);
  border: 1.5px solid var(--blue);
  box-shadow: 0 0 0 3px var(--cinema-accent-glow);
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.dl-file-head {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}
.dl-file-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
  max-height: 180px;
  overflow-y: auto;
}
.dl-file-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 5px 8px;
  border-radius: 7px;
  font-size: 12px;
  cursor: pointer;
  transition: background 0.15s ease;
}
.dl-file-row:hover {
  background: var(--bg-pill);
}
.dl-file-row.picked {
  color: var(--txt);
}
.dl-file-name {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.dl-tag-vid {
  padding: 1px 5px;
  border-radius: 4px;
  background: rgba(239, 68, 68, 0.14);
  color: #ef4444;
  font-size: 10px;
  font-weight: 700;
  flex: none;
}
.dl-tag-sub {
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--blue-soft);
  color: var(--blue-ink);
  font-size: 10px;
  font-weight: 700;
  flex: none;
}
</style>
