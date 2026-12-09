<script setup lang="ts">
import { ref, watch } from 'vue';
import SlidingSegmented from '@/components/SlidingSegmented.vue';
import {
  ecoApi,
  tauriInvoke,
  type DuplicateGroupView,
  type PluginFeedItemView,
  type RemoteTaskView,
  type RenameOpView,
  type SourcePluginView,
  type SubscriptionView,
  type UniversalCandidateView,
} from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  close: [];
  libraryChanged: [];
  toast: [message: string];
}>();

type TabId = 'vfs' | 'govern' | 'download' | 'plugins';
const activeTab = ref<TabId>('vfs');
const ecoTabOptions = [
  { value: 'vfs', label: '云盘 / NAS 与 NFO' },
  { value: 'govern', label: '去重与安全重命名' },
  { value: 'download', label: '下载 · 刮削 · 油猴' },
  { value: 'plugins', label: '插件与订阅追更' },
];

// Tab 1: Emby/Jellyfin + WebDAV + NFO
const msKind = ref<'jellyfin' | 'emby'>('jellyfin');
const msName = ref('');
const msEndpoint = ref('');
const msApiKey = ref('');
const msUser = ref('');
const msPass = ref('');
const msBusy = ref(false);

const davName = ref('');
const davUrl = ref('');
const davUser = ref('');
const davPass = ref('');
const davBusy = ref(false);
const nfoBusy = ref(false);

// Tab 2: Duplicates + Safe Renamer
const dupGroups = ref<DuplicateGroupView[]>([]);
const dupScanned = ref(false);
const localSources = ref<Array<{ id: string; name: string; kind: string }>>([]);
const renameSourceId = ref('');
const renameTemplate = ref('{code} - {title}');
const renameOps = ref<RenameOpView[]>([]);

// Tab 3: Downloader + Universal Scrape + Login + Userscript
const dlKind = ref('qbittorrent');
const dlEndpoint = ref('http://127.0.0.1:8080');
const dlUser = ref('admin');
const dlSecret = ref('');
const dlSavePath = ref('');
const dlHasSecret = ref(false);
const magnetUri = ref('');
const remoteTasks = ref<RemoteTaskView[]>([]);
const scrapeProvider = ref<'bangumi' | 'tmdb'>('bangumi');
const scrapeQuery = ref('');
const tmdbKey = ref('');
const scrapeResults = ref<UniversalCandidateView[]>([]);
const loginUrl = ref('https://javdb575.com/login');

// Tab 4: Source Plugins + Subscriptions
const plugins = ref<SourcePluginView[]>([]);
const pluginEditorOpen = ref(false);
const pluginJson = ref('');
const discoverPluginId = ref('');
const discoverQuery = ref('');
const feedItems = ref<PluginFeedItemView[]>([]);
const subs = ref<SubscriptionView[]>([]);
const subKind = ref('actor');
const subName = ref('');
const subQuery = ref('');

async function loadOverview() {
  try {
    const [dl, pls, sb, srcs] = await Promise.all([
      ecoApi.downloaderSettings(),
      ecoApi.pluginList(),
      ecoApi.subscriptionList(),
      tauriInvoke<Array<{ id: string; name: string; kind: string }>>('list_sources'),
    ]);
    dlKind.value = dl.kind || 'qbittorrent';
    dlEndpoint.value = dl.endpoint || 'http://127.0.0.1:8080';
    dlUser.value = dl.username || '';
    dlSavePath.value = dl.savePath || '';
    dlHasSecret.value = dl.hasSecret;
    plugins.value = pls;
    if (!discoverPluginId.value && pls.length) discoverPluginId.value = pls[0].id;
    subs.value = sb;
    localSources.value = (srcs || []).filter((s) => s.kind === 'local_folder');
    if (!renameSourceId.value && localSources.value.length) {
      renameSourceId.value = localSources.value[0].id;
    }
  } catch (err) {
    emit('toast', String(err));
  }
}

watch(
  () => props.visible,
  (open) => {
    if (open) void loadOverview();
  },
  { immediate: true },
);

async function connectMediaServer() {
  if (!msEndpoint.value.trim()) {
    emit('toast', '请填写 Emby / Jellyfin 服务器地址（如 http://192.168.1.10:8096）');
    return;
  }
  msBusy.value = true;
  try {
    const r = await ecoApi.addMediaServerSource(
      msKind.value,
      msName.value,
      msEndpoint.value,
      msUser.value,
      msPass.value,
      msApiKey.value,
    );
    emit('toast', `已直连「${r.sourceName}」：同步 ${r.stored}/${r.discovered} 部影片与海报（支持零落盘秒播）`);
    msPass.value = '';
    msApiKey.value = '';
    emit('libraryChanged');
  } catch (err) {
    emit('toast', String(err));
  } finally {
    msBusy.value = false;
  }
}

async function connectWebDav() {
  if (!davUrl.value.trim() || davBusy.value) return;
  davBusy.value = true;
  try {
    const rep = await ecoApi.addWebDavSource(
      davName.value,
      davUrl.value,
      davUser.value,
      davPass.value,
    );
    davPass.value = '';
    emit('toast', `WebDAV 源「${rep.sourceName}」接入成功，发现并入库 ${rep.stored} 部影片`);
    emit('libraryChanged');
  } catch (err) {
    emit('toast', String(err));
  } finally {
    davBusy.value = false;
  }
}

async function runNfoImport() {
  nfoBusy.value = true;
  try {
    const rep = await ecoApi.nfoImportLocal(null);
    emit('toast', `NFO 导入完成：扫描 ${rep.scanned} 部，更新 ${rep.updated} 部，导入海报 ${rep.postersImported} 张`);
    emit('libraryChanged');
  } catch (err) {
    emit('toast', String(err));
  } finally {
    nfoBusy.value = false;
  }
}

async function runNfoExport() {
  nfoBusy.value = true;
  try {
    const rep = await ecoApi.nfoExportLocal(null);
    emit('toast', `NFO 导出完成：共写出 ${rep.updated} 份 Kodi/Emby 标准 .nfo 文件`);
  } catch (err) {
    emit('toast', String(err));
  } finally {
    nfoBusy.value = false;
  }
}

async function scanDuplicates() {
  try {
    dupGroups.value = await ecoApi.findDuplicates();
    dupScanned.value = true;
    emit('toast', dupGroups.value.length ? `发现 ${dupGroups.value.length} 组疑似重复影片` : '未发现重复影片');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function previewRename() {
  if (!renameSourceId.value) return;
  try {
    renameOps.value = await ecoApi.renamePreview(renameSourceId.value, renameTemplate.value);
    if (!renameOps.value.length) emit('toast', '所有文件均已符合该命名模板');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function applyRename() {
  if (!renameOps.value.length) return;
  try {
    const n = await ecoApi.renameApply(renameOps.value);
    renameOps.value = [];
    emit('toast', `安全重命名完成：已更新 ${n} 个文件（支持一键回滚）`);
    emit('libraryChanged');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function rollbackRename() {
  try {
    const n = await ecoApi.renameRollback();
    emit('toast', `已回滚恢复 ${n} 个文件路径`);
    emit('libraryChanged');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function saveDownloader() {
  try {
    const res = await ecoApi.saveDownloaderSettings(
      dlKind.value,
      dlEndpoint.value,
      dlUser.value,
      dlSecret.value,
      dlSavePath.value,
    );
    dlSecret.value = '';
    dlHasSecret.value = res.hasSecret;
    emit('toast', `下载器配置已保存（${res.kind}）`);
  } catch (err) {
    emit('toast', String(err));
  }
}

async function pushMagnet() {
  if (!magnetUri.value.trim()) return;
  try {
    const msg = await ecoApi.downloaderPush(magnetUri.value);
    magnetUri.value = '';
    emit('toast', msg);
    await refreshTasks();
  } catch (err) {
    emit('toast', String(err));
  }
}

async function refreshTasks() {
  try {
    remoteTasks.value = await ecoApi.downloaderTasks();
  } catch (err) {
    emit('toast', String(err));
  }
}

async function copyUserscript() {
  try {
    const info = await ecoApi.userscriptInfo();
    await navigator.clipboard.writeText(info.script);
    emit('toast', `油猴脚本已复制（本地端口 ${info.port}），直接粘贴进 Tampermonkey 即可使用`);
  } catch (err) {
    emit('toast', String(err));
  }
}

async function saveTmdb() {
  try {
    await ecoApi.saveTmdbKey(tmdbKey.value);
    tmdbKey.value = '';
    emit('toast', 'TMDB Key 已加密保存至 Windows 凭据管理器');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function runUniversalSearch() {
  if (!scrapeQuery.value.trim()) return;
  try {
    scrapeResults.value = await ecoApi.universalSearch(scrapeProvider.value, scrapeQuery.value);
    if (!scrapeResults.value.length) emit('toast', '未检索到匹配元数据');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function launchLoginWindow() {
  try {
    await ecoApi.openSiteLogin(loginUrl.value);
  } catch (err) {
    emit('toast', String(err));
  }
}

async function openNewPlugin() {
  pluginJson.value = await ecoApi.pluginTemplate();
  pluginEditorOpen.value = true;
}

async function savePlugin() {
  try {
    const p = await ecoApi.pluginSave(pluginJson.value);
    pluginEditorOpen.value = false;
    plugins.value = await ecoApi.pluginList();
    discoverPluginId.value = p.id;
    emit('toast', `插件「${p.name}」已保存`);
  } catch (err) {
    emit('toast', String(err));
  }
}

async function removePlugin(id: string) {
  await ecoApi.pluginDelete(id);
  plugins.value = await ecoApi.pluginList();
}

async function runDiscover() {
  if (!discoverPluginId.value) return;
  try {
    feedItems.value = await ecoApi.pluginDiscover(discoverPluginId.value, discoverQuery.value || null);
    if (!feedItems.value.length) emit('toast', '该插件未返回任何条目');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function addSub() {
  if (!subName.value.trim() || !subQuery.value.trim()) return;
  try {
    await ecoApi.subscriptionAdd(subKind.value, subName.value, subQuery.value, discoverPluginId.value || null);
    subName.value = '';
    subQuery.value = '';
    subs.value = await ecoApi.subscriptionList();
    emit('toast', '追更订阅已添加');
  } catch (err) {
    emit('toast', String(err));
  }
}

async function removeSub(id: string) {
  await ecoApi.subscriptionDelete(id);
  subs.value = await ecoApi.subscriptionList();
}
</script>

<template>
  <Transition name="cinema-modal">
    <div v-if="visible" class="modal" @click.self="emit('close')">
      <div class="modal-card eco-card">
        <div class="eco-head">
          <div>
            <h3>🌐 生态与资产治理中心</h3>
            <p class="muted" style="margin: 2px 0 0; font-size: 12px">
              WebDAV/NAS 云盘 · .nfo 互通 · 去重与安全重命名 · 下载闭环与油猴脚本 · 站点源插件
            </p>
          </div>
          <button class="btn ghost" type="button" @click="emit('close')">关闭</button>
        </div>

        <SlidingSegmented
          :model-value="activeTab"
          :options="ecoTabOptions"
          size="sm"
          block
          @update:model-value="(v) => (activeTab = v as TabId)"
        />

        <!-- Tab 1: Emby/Jellyfin + WebDAV + NFO -->
        <div v-if="activeTab === 'vfs'" class="eco-body">
          <div class="eco-box">
            <div class="eco-row-head" style="margin-bottom: 6px">
              <span class="eco-title">🎬 Emby / Jellyfin 媒体服务器原生直连（零刮削秒同步）</span>
              <select v-model="msKind" class="select" style="height: 28px !important">
                <option value="jellyfin">Jellyfin</option>
                <option value="emby">Emby</option>
              </select>
            </div>
            <p class="muted" style="font-size: 12px; margin: 0 0 8px">
              支持 API Key（推荐，后台仪表盘生成）或账号密码直连，自动同步海报/评分/演职员并直出 libmpv 叠加 GPU 双语字幕与超分。
            </p>
            <div class="pin-grid">
              <input v-model="msName" class="dir-input" type="text" placeholder="显示名称（选填，如 客厅 Jellyfin）" style="margin: 0" />
              <input v-model="msEndpoint" class="dir-input" type="text" placeholder="服务器地址（如 http://192.168.1.10:8096）" style="margin: 0" />
              <input v-model="msApiKey" class="dir-input" type="password" placeholder="API Key（填此项可免填账号密码）" style="margin: 0" />
              <input v-model="msUser" class="dir-input" type="text" placeholder="用户名（未填 API Key 时使用）" style="margin: 0" />
              <input v-model="msPass" class="dir-input" type="password" placeholder="密码（加密存系统凭据，未填 API Key 时使用）" style="margin: 0; grid-column: 1 / -1" />
            </div>
            <div class="storage-actions" style="margin-top: 8px">
              <button class="btn primary" type="button" :disabled="msBusy" @click="connectMediaServer">
                {{ msBusy ? '正在同步 Emby/Jellyfin 媒体库…' : '直连并同步媒体库' }}
              </button>
            </div>
          </div>

          <div class="eco-box">
            <div class="eco-title">挂载 WebDAV / NAS / AList / CloudDrive2</div>
            <div class="pin-grid" style="margin-top: 8px">
              <input v-model="davName" class="dir-input" type="text" placeholder="显示名称（如 群晖 NAS / AList 115）" style="margin: 0" />
              <input v-model="davUrl" class="dir-input" type="text" placeholder="WebDAV 地址（如 http://192.168.1.10:5244/dav/电影）" style="margin: 0" />
              <input v-model="davUser" class="dir-input" type="text" placeholder="用户名（免密留空）" style="margin: 0" />
              <input v-model="davPass" class="dir-input" type="password" placeholder="密码（加密存 Windows 凭据管理器）" style="margin: 0" />
            </div>
            <div class="storage-actions" style="margin-top: 8px">
              <button class="btn primary" type="button" :disabled="davBusy" @click="connectWebDav">
                {{ davBusy ? '正在 PROPFIND 扫描…' : '接入并扫描 WebDAV 源' }}
              </button>
            </div>
          </div>

          <div class="eco-box">
            <div class="eco-title">Kodi / Emby / Jellyfin / Peach 标准 .nfo 双向互通</div>
            <p class="muted" style="font-size: 12px; margin: 4px 0 10px">
              导入可自动读取视频同目录的 `.nfo` 与 `poster.jpg` 零成本迁移；导出可将当前库元数据标准落盘防锁定。
            </p>
            <div class="storage-actions">
              <button class="btn primary" type="button" :disabled="nfoBusy" @click="runNfoImport">
                一键导入本地 .nfo & 海报
              </button>
              <button class="btn" type="button" :disabled="nfoBusy" @click="runNfoExport">
                一键导出标准 .nfo
              </button>
            </div>
          </div>
        </div>

        <!-- Tab 2: Asset Governance -->
        <div v-else-if="activeTab === 'govern'" class="eco-body">
          <div class="eco-box">
            <div class="eco-row-head">
              <span class="eco-title">重复影片检测（按番号 / 标题+时长）</span>
              <button class="btn primary" type="button" @click="scanDuplicates">扫描全库重复</button>
            </div>
            <div v-if="dupGroups.length" class="eco-list" style="max-height: 150px">
              <div v-for="g in dupGroups" :key="g.key" class="eco-item">
                <div style="font-weight: 600; font-size: 12px">{{ g.reason }}（{{ g.items.length }} 份）</div>
                <div v-for="it in g.items" :key="it.id" class="muted" style="font-size: 11px">
                  · {{ it.title }} — {{ it.location }}
                </div>
              </div>
            </div>
            <div v-else-if="dupScanned" class="muted" style="font-size: 12px; margin-top: 6px">
              恭喜，片库未发现重复条目。
            </div>
          </div>

          <div class="eco-box">
            <div class="eco-title">模板化安全重命名（Dry-Run 预览 + 一键回滚）</div>
            <div class="pin-grid" style="margin-top: 8px">
              <select v-model="renameSourceId" class="select">
                <option v-for="s in localSources" :key="s.id" :value="s.id">{{ s.name }}</option>
              </select>
              <input v-model="renameTemplate" class="dir-input" type="text" placeholder="模板：{code} - {title} / {year} - {title}" style="margin: 0" />
            </div>
            <div class="storage-actions" style="margin-top: 8px">
              <button class="btn" type="button" @click="previewRename">Dry-Run 预览</button>
              <button v-if="renameOps.length" class="btn primary" type="button" @click="applyRename">
                确认重命名 ({{ renameOps.filter((o) => !o.conflict).length }})
              </button>
              <button class="btn ghost" type="button" style="margin-left: auto" @click="rollbackRename">
                回滚上次重命名
              </button>
            </div>
            <div v-if="renameOps.length" class="eco-list" style="max-height: 150px; margin-top: 8px">
              <div v-for="op in renameOps.slice(0, 40)" :key="op.itemId" class="eco-item">
                <div style="font-size: 11px">{{ op.fromPath }} → <strong>{{ op.newRelPath }}</strong></div>
                <div v-if="op.conflict" style="color: #f87171; font-size: 11px">⚠ {{ op.conflict }}</div>
              </div>
            </div>
          </div>
        </div>

        <!-- Tab 3: Downloader + Universal Scrape + Login + Userscript -->
        <div v-else-if="activeTab === 'download'" class="eco-body">
          <div class="eco-box">
            <div class="eco-title">下载器联动（qBittorrent / Aria2）</div>
            <div class="pin-grid" style="margin-top: 8px">
              <select v-model="dlKind" class="select">
                <option value="qbittorrent">qBittorrent WebUI</option>
                <option value="aria2">Aria2 JSON-RPC</option>
              </select>
              <input v-model="dlEndpoint" class="dir-input" type="text" placeholder="地址（如 http://127.0.0.1:8080）" style="margin: 0" />
              <input v-model="dlUser" class="dir-input" type="text" placeholder="用户名（Aria2 留空）" style="margin: 0" />
              <input v-model="dlSecret" class="dir-input" type="password" :placeholder="dlHasSecret ? '已加密保存密钥（留空保留）' : '密码 / Aria2 Secret'" style="margin: 0" />
            </div>
            <div class="storage-actions" style="margin-top: 8px">
              <input v-model="magnetUri" class="dir-input" type="text" placeholder="粘贴 magnet:? 磁力链接或种子 URL 一键推送下载" style="flex: 1; margin: 0" />
              <button class="btn" type="button" @click="saveDownloader">保存配置</button>
              <button class="btn primary" type="button" @click="pushMagnet">推送下载</button>
              <button class="btn ghost" type="button" @click="refreshTasks">查看任务</button>
            </div>
            <div v-if="remoteTasks.length" class="eco-list" style="max-height: 110px; margin-top: 6px">
              <div v-for="t in remoteTasks" :key="t.id" class="eco-item" style="display: flex; justify-content: space-between">
                <span style="font-size: 11px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap">{{ t.name }}</span>
                <span style="font-size: 11px; color: #93c5fd">{{ t.progressPct.toFixed(1) }}% · {{ t.state }}</span>
              </div>
            </div>
          </div>

          <div class="eco-box">
            <div class="eco-row-head">
              <span class="eco-title">多源通用刮削（Bangumi 免 Key / TMDB）与内置登录窗</span>
              <button class="btn" type="button" @click="copyUserscript">📋 复制油猴脚本</button>
            </div>
            <div class="storage-actions" style="margin-top: 8px">
              <select v-model="scrapeProvider" class="select">
                <option value="bangumi">Bangumi（动漫 · 免 Key）</option>
                <option value="tmdb">TMDB（电影/剧集）</option>
              </select>
              <input v-model="scrapeQuery" class="dir-input" type="text" placeholder="输入片名测试检索…" style="flex: 1; margin: 0" @keydown.enter="runUniversalSearch" />
              <button class="btn primary" type="button" @click="runUniversalSearch">检索</button>
            </div>
            <div v-if="scrapeProvider === 'tmdb'" class="storage-actions" style="margin-top: 6px">
              <input v-model="tmdbKey" class="dir-input" type="password" placeholder="输入 TMDB API Key / Read Token（加密保存）" style="flex: 1; margin: 0" />
              <button class="btn" type="button" @click="saveTmdb">保存 TMDB Key</button>
            </div>
            <div v-if="scrapeResults.length" class="eco-list" style="max-height: 120px; margin-top: 6px">
              <div v-for="c in scrapeResults" :key="c.externalId" class="eco-item">
                <div style="font-size: 12px; font-weight: 600">{{ c.title }} <span class="muted">({{ c.year || '—' }} · ★{{ c.rating ? c.rating.toFixed(1) : '-' }})</span></div>
                <div class="muted" style="font-size: 11px">{{ c.overview.slice(0, 90) }}</div>
              </div>
            </div>
            <div class="storage-actions" style="margin-top: 8px">
              <input v-model="loginUrl" class="dir-input" type="text" placeholder="站点登录页地址（内置 Webview 登录，告别 F12）" style="flex: 1; margin: 0" />
              <button class="btn" type="button" @click="launchLoginWindow">打开内置登录窗</button>
            </div>
          </div>
        </div>

        <!-- Tab 4: Plugins + Subscriptions -->
        <div v-else class="eco-body">
          <div class="eco-box">
            <div class="eco-row-head">
              <span class="eco-title">声明式站点源插件（JSON 规则引擎）</span>
              <button class="btn primary" type="button" @click="openNewPlugin">+ 新增插件</button>
            </div>
            <div v-if="pluginEditorOpen" style="margin-top: 8px">
              <textarea v-model="pluginJson" class="dir-input" rows="8" style="width: 100%; font-family: monospace; font-size: 11px" />
              <div class="storage-actions" style="margin-top: 6px">
                <button class="btn primary" type="button" @click="savePlugin">校验并保存插件</button>
                <button class="btn ghost" type="button" @click="pluginEditorOpen = false">取消</button>
              </div>
            </div>
            <div v-if="plugins.length" class="storage-actions" style="margin-top: 8px">
              <select v-model="discoverPluginId" class="select">
                <option v-for="p in plugins" :key="p.id" :value="p.id">{{ p.name }} ({{ p.id }})</option>
              </select>
              <input v-model="discoverQuery" class="dir-input" type="text" placeholder="留空拉热门榜单，或输关键词搜索…" style="flex: 1; margin: 0" @keydown.enter="runDiscover" />
              <button class="btn primary" type="button" @click="runDiscover">发现 / 搜索</button>
              <button class="btn ghost" type="button" @click="removePlugin(discoverPluginId)">删除</button>
            </div>
            <div v-else class="muted" style="font-size: 12px; margin-top: 6px">
              尚无站点插件，点「+ 新增插件」即可基于模板 30 秒接入新站点。
            </div>
            <div v-if="feedItems.length" class="eco-list" style="max-height: 120px; margin-top: 6px">
              <div v-for="f in feedItems" :key="f.detailUrl" class="eco-item">
                <div style="font-size: 12px; font-weight: 600">{{ f.title }}</div>
                <div class="muted" style="font-size: 10px">{{ f.detailUrl }}</div>
              </div>
            </div>
          </div>

          <div class="eco-box">
            <div class="eco-title">演员 / 系列 / 关键词订阅追更</div>
            <div class="storage-actions" style="margin-top: 8px">
              <select v-model="subKind" class="select">
                <option value="actor">演员</option>
                <option value="series">系列</option>
                <option value="keyword">关键词</option>
              </select>
              <input v-model="subName" class="dir-input" type="text" placeholder="订阅名称" style="width: 140px; margin: 0" />
              <input v-model="subQuery" class="dir-input" type="text" placeholder="追更检索词" style="flex: 1; margin: 0" @keydown.enter="addSub" />
              <button class="btn primary" type="button" @click="addSub">添加订阅</button>
            </div>
            <div v-if="subs.length" class="eco-list" style="max-height: 110px; margin-top: 8px">
              <div v-for="s in subs" :key="s.id" class="eco-item" style="display: flex; align-items: center; gap: 8px">
                <span class="ai-badge">{{ s.kind }}</span>
                <strong style="font-size: 12px">{{ s.name }}</strong>
                <span class="muted" style="font-size: 11px; flex: 1">{{ s.query }}</span>
                <button class="btn ghost" style="height: 22px; font-size: 11px" type="button" @click="removeSub(s.id)">移除</button>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.eco-card {
  width: min(820px, 94vw);
  max-height: calc(100vh - 108px);
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.eco-head,
.eco-row-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}
.eco-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.1);
  padding-bottom: 10px;
}
.eco-tab {
  height: 32px;
  padding: 0 13px;
  border-radius: 8px;
  border: 1px solid rgba(255, 255, 255, 0.1);
  background: rgba(255, 255, 255, 0.04);
  color: #b7c4da;
  font-size: 12px;
  cursor: pointer;
}
.eco-tab.on {
  background: rgba(106, 162, 255, 0.22);
  border-color: #6aa2ff;
  color: #fff;
  font-weight: 600;
}
.eco-body {
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.eco-box {
  padding: 13px 14px;
  border-radius: 12px;
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
}
.eco-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--txt);
}
.eco-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  overflow-y: auto;
}
.eco-item {
  padding: 8px 10px;
  border-radius: 9px;
  background: var(--bg-surface);
  border: 1px solid var(--line-soft);
}
</style>
