<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';
import {
  aiApi,
  tauriListen,
  type AsrDownloadProgressView,
  type AsrModelsStatusView,
  type ItemView,
  type NaturalSearchResultView,
  type TagMergeSuggestionView,
  type WebSearchSettingsView,
} from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  close: [];
  applySearchResults: [items: ItemView[], total: number, explanation: string];
  toast: [message: string];
}>();

type TabId = 'asr' | 'search' | 'tools';
const activeTab = ref<TabId>('asr');

// Tab 1: GPU 实时字幕与模型管理
const asrStatus = ref<AsrModelsStatusView | null>(null);
const serverUrl = ref('');
const downloadingId = ref<string | null>(null);
const downloadPct = ref(0);

// Tab 2: AI 自然语言搜片
const nlPrompt = ref('');
const nlBusy = ref(false);
const nlResult = ref<NaturalSearchResultView | null>(null);
const nlPresets = [
  '找 2024 年以后评分高还没看过的影片',
  '随机推荐带中文字幕的影片',
  '按时长从长到短找没看过的片',
  '找评分最高的经典作品',
];

// Tab 3: 标签归一 + 联网搜索
const mergeSuggestions = ref<TagMergeSuggestionView[]>([]);
const mergeScanned = ref(false);
const mergeBusy = ref(false);
const webCfg = ref<WebSearchSettingsView>({
  engine: 'auto',
  endpoint: '',
  hasKey: false,
  proxyDetected: null,
});
const webEngine = ref('auto');
const webEndpoint = ref('');
const webApiKey = ref('');

let unlistenProgress: (() => void) | null = null;

async function refreshAll() {
  try {
    const [asr, ws] = await Promise.all([
      aiApi.asrModelsStatus(),
      aiApi.websearchSettings(),
    ]);
    asrStatus.value = asr;
    serverUrl.value = asr.asrServerUrl || '';
    webCfg.value = ws;
    webEngine.value = ws.engine || 'auto';
    webEndpoint.value = ws.endpoint || '';
  } catch (err) {
    emit('toast', String(err));
  }
}

watch(
  () => props.visible,
  (open) => {
    if (open) void refreshAll();
  },
);

async function startDownload(id: string) {
  if (downloadingId.value) return;
  downloadingId.value = id;
  downloadPct.value = 0;
  try {
    await aiApi.asrDownloadArtifact(id);
    emit('toast', '下载并部署完成，已自动激活');
    await refreshAll();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    downloadingId.value = null;
  }
}

async function activateModel(path: string | null) {
  if (!path) return;
  try {
    await aiApi.asrSelectModel(path, null);
    emit('toast', '已切换当前实时字幕模型');
    await refreshAll();
  } catch (err) {
    emit('toast', String(err));
  }
}

async function saveServerUrl() {
  try {
    await aiApi.asrSelectModel(null, serverUrl.value);
    emit('toast', serverUrl.value.trim() ? '已保存本地 Whisper 服务地址' : '已清除自定义服务地址');
    await refreshAll();
  } catch (err) {
    emit('toast', String(err));
  }
}

async function runNaturalSearch(promptText?: string) {
  const q = (promptText ?? nlPrompt.value).trim();
  if (!q || nlBusy.value) return;
  nlPrompt.value = q;
  nlBusy.value = true;
  try {
    const res = await aiApi.naturalSearch(q);
    nlResult.value = res;
    emit('applySearchResults', res.items, res.total, res.plan.explanation);
    emit('toast', `${res.plan.explanation}（命中 ${res.total} 部）`);
  } catch (err) {
    emit('toast', String(err));
  } finally {
    nlBusy.value = false;
  }
}

async function scanTagMerges() {
  mergeBusy.value = true;
  try {
    mergeSuggestions.value = await aiApi.tagNormalizationPreview();
    mergeScanned.value = true;
    if (!mergeSuggestions.value.length) {
      emit('toast', '片库标签非常整洁，未发现待归并的同义脏标签');
    }
  } catch (err) {
    emit('toast', String(err));
  } finally {
    mergeBusy.value = false;
  }
}

async function applyTagMerges() {
  if (!mergeSuggestions.value.length || mergeBusy.value) return;
  mergeBusy.value = true;
  try {
    const count = await aiApi.tagNormalizationApply(mergeSuggestions.value);
    mergeSuggestions.value = [];
    emit('toast', `同义标签归并完成，共规整 ${count} 条影片标签`);
  } catch (err) {
    emit('toast', String(err));
  } finally {
    mergeBusy.value = false;
  }
}

async function saveWebSearch() {
  try {
    const saved = await aiApi.saveWebsearchSettings(
      webEngine.value,
      webEndpoint.value,
      webApiKey.value,
    );
    webCfg.value = saved;
    webApiKey.value = '';
    emit('toast', `联网检索已切换为 ${saved.engine}`);
  } catch (err) {
    emit('toast', String(err));
  }
}

onMounted(async () => {
  unlistenProgress = await tauriListen<AsrDownloadProgressView>(
    'cinema://asr-download-progress',
    (ev) => {
      if (!ev) return;
      if (ev.id === downloadingId.value) {
        downloadPct.value = ev.percent || 0;
      }
      if (ev.done && ev.error) {
        emit('toast', ev.error);
      }
    },
  );
});

onBeforeUnmount(() => {
  unlistenProgress?.();
});
</script>

<template>
  <Transition name="cinema-modal">
    <div v-if="visible" class="modal" @click.self="emit('close')">
      <div class="modal-card ai-hub-card">
        <div class="ai-hub-head">
          <div>
            <h3>✨ AI 影院大脑</h3>
            <p class="muted" style="margin: 2px 0 0; font-size: 12px">
              端侧 GPU 实时双语字幕 · 自然语言语义搜片 · 标签智能归一 · 代理多引擎检索
            </p>
          </div>
          <button class="btn ghost" type="button" @click="emit('close')">关闭</button>
        </div>

        <div class="ai-tabs">
          <button
            class="ai-tab"
            :class="{ on: activeTab === 'asr' }"
            type="button"
            @click="activeTab = 'asr'"
          >
            GPU 实时字幕与模型
          </button>
          <button
            class="ai-tab"
            :class="{ on: activeTab === 'search' }"
            type="button"
            @click="activeTab = 'search'"
          >
            AI 自然语言搜片
          </button>
          <button
            class="ai-tab"
            :class="{ on: activeTab === 'tools' }"
            type="button"
            @click="activeTab = 'tools'"
          >
            标签归一与联网检索
          </button>
        </div>

        <!-- Tab 1: GPU 实时字幕与模型管理 -->
        <div v-if="activeTab === 'asr'" class="ai-body">
          <div v-if="asrStatus" class="ai-status-strip">
            <span class="ai-pill" :class="{ ok: asrStatus.engineReady }">
              {{ asrStatus.engineReady ? '✓ Whisper 推理引擎就绪' : '○ 尚未安装 Whisper 引擎' }}
            </span>
            <span class="ai-pill" :class="{ ok: !!asrStatus.activeModelPath }">
              {{ asrStatus.activeModelPath ? '✓ 语音模型已激活' : '○ 未激活语音模型' }}
            </span>
            <span class="ai-pill" :class="{ ok: asrStatus.llmReady }">
              {{ asrStatus.llmReady ? '✓ LLM 语境双语翻译就绪' : '○ 仅原语识别（配置大模型可开双语）' }}
            </span>
          </div>

          <div class="ai-list">
            <div
              v-for="art in asrStatus?.artifacts || []"
              :key="art.id"
              class="ai-row"
              :class="{ active: art.active }"
            >
              <div class="ai-row-info">
                <div class="ai-row-title">
                  <span>{{ art.name }}</span>
                  <span v-if="art.recommended" class="ai-badge rec">推荐</span>
                  <span v-if="art.active" class="ai-badge on">当前使用</span>
                  <span v-else-if="art.installed" class="ai-badge ok">已安装</span>
                </div>
                <div class="ai-row-desc">{{ art.description }}</div>
                <div v-if="downloadingId === art.id" class="ai-prog">
                  <div class="ai-prog-fill" :style="{ width: `${downloadPct}%` }" />
                  <span>下载中 {{ downloadPct }}%</span>
                </div>
              </div>
              <div class="ai-row-act">
                <button
                  v-if="art.installed && art.kind === 'model' && !art.active"
                  class="btn primary"
                  type="button"
                  @click="activateModel(art.installedPath)"
                >
                  启用
                </button>
                <button
                  v-else-if="!art.installed"
                  class="btn primary"
                  type="button"
                  :disabled="!!downloadingId"
                  @click="startDownload(art.id)"
                >
                  {{ downloadingId === art.id ? `${downloadPct}%` : `一键下载 (${art.sizeMb}MB)` }}
                </button>
                <span v-else class="muted" style="font-size: 12px">已就绪</span>
              </div>
            </div>
          </div>

          <div class="ai-sub-box">
            <div class="ai-row-title" style="margin-bottom: 6px">高级：连接已有本地 Whisper HTTP 服务（可选）</div>
            <div class="storage-actions" style="align-items: center">
              <input
                v-model="serverUrl"
                class="dir-input"
                type="text"
                spellcheck="false"
                placeholder="留空自动托管，或填写如 http://127.0.0.1:8080/inference"
                style="flex: 1; margin: 0"
              />
              <button class="btn" type="button" @click="saveServerUrl">保存</button>
            </div>
          </div>
        </div>

        <!-- Tab 2: AI 自然语言搜片 -->
        <div v-else-if="activeTab === 'search'" class="ai-body">
          <div class="storage-actions" style="align-items: center">
            <input
              v-model="nlPrompt"
              class="dir-input"
              type="text"
              placeholder="用自然语言描述想看的片，如：找 2024 年以后评分高、还没看过的治愈片…"
              style="flex: 1; margin: 0"
              @keydown.enter="runNaturalSearch()"
            />
            <button
              class="btn primary"
              type="button"
              :disabled="nlBusy"
              @click="runNaturalSearch()"
            >
              {{ nlBusy ? '解析中…' : 'AI 搜片' }}
            </button>
          </div>

          <div class="ai-chips">
            <button
              v-for="p in nlPresets"
              :key="p"
              type="button"
              class="ai-chip"
              @click="runNaturalSearch(p)"
            >
              {{ p }}
            </button>
          </div>

          <div v-if="nlResult" class="ai-result-card">
            <div class="ai-row-title">
              <span>{{ nlResult.plan.explanation }}</span>
              <span class="ai-badge on">{{ nlResult.plan.engine === 'llm' ? 'LLM 语义' : '本地极速引擎' }}</span>
            </div>
            <p class="muted" style="margin: 6px 0 0; font-size: 12px">
              已同步至主海报墙，共命中 <strong>{{ nlResult.total }}</strong> 部影片（排序：{{ nlResult.plan.sort }}）
            </p>
            <div class="modal-actions" style="margin-top: 10px">
              <button class="btn primary" type="button" @click="emit('close')">查看海报墙结果</button>
            </div>
          </div>
        </div>

        <!-- Tab 3: 标签归一 & 代理多引擎联网搜索 -->
        <div v-else class="ai-body">
          <div class="ai-sub-box">
            <div class="ai-row-title" style="justify-content: space-between; display: flex; align-items: center">
              <span>同义标签自动体检与归并</span>
              <div style="display: flex; gap: 6px">
                <button class="btn" type="button" :disabled="mergeBusy" @click="scanTagMerges">
                  扫描脏标签
                </button>
                <button
                  v-if="mergeSuggestions.length"
                  class="btn primary"
                  type="button"
                  :disabled="mergeBusy"
                  @click="applyTagMerges"
                >
                  一键安全归并 ({{ mergeSuggestions.length }})
                </button>
              </div>
            </div>
            <div v-if="mergeSuggestions.length" class="ai-list" style="margin-top: 8px; max-height: 150px">
              <div v-for="(s, i) in mergeSuggestions" :key="i" class="ai-row">
                <span class="ai-badge">{{ s.dimensionLabel }}</span>
                <span style="font-size: 12px">
                  {{ s.aliases.join(' / ') }} → <strong>{{ s.canonical }}</strong>
                </span>
              </div>
            </div>
            <div v-else-if="mergeScanned" class="muted" style="font-size: 12px; margin-top: 6px">
              当前片库标签整洁，无待合并同义词。
            </div>
          </div>

          <div class="ai-sub-box" style="margin-top: 12px">
            <div class="ai-row-title" style="margin-bottom: 6px">
              代理多引擎联网检索（用于 AI 核心看点资料补全）
            </div>
            <div class="muted" style="font-size: 11px; margin-bottom: 8px">
              系统代理检测：{{ webCfg.proxyDetected || '直连（未检测到系统代理）' }}
            </div>
            <div class="pin-grid" style="margin-bottom: 8px">
              <select v-model="webEngine" class="select">
                <option value="auto">自动（DuckDuckGo → Bing 回退 · 推荐）</option>
                <option value="duckduckgo">DuckDuckGo</option>
                <option value="bing">Bing 中文</option>
                <option value="tavily">Tavily Search API（需 Key）</option>
                <option value="searxng">自托管 SearXNG（需端点）</option>
              </select>
              <input
                v-model="webEndpoint"
                class="dir-input"
                type="text"
                spellcheck="false"
                placeholder="SearXNG 地址（可选，如 http://127.0.0.1:8080）"
                style="margin: 0"
              />
            </div>
            <div class="storage-actions" style="align-items: center">
              <input
                v-model="webApiKey"
                class="dir-input"
                type="password"
                spellcheck="false"
                :placeholder="webCfg.hasKey ? '已安全保存 Tavily Key（留空保留）' : 'Tavily API Key（可选，自动加密存系统凭据）'"
                style="flex: 1; margin: 0"
              />
              <button class="btn primary" type="button" @click="saveWebSearch">保存检索引擎</button>
            </div>
          </div>
        </div>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.ai-hub-card {
  width: min(760px, 92vw);
  max-height: 86vh;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.ai-hub-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.ai-tabs {
  display: flex;
  gap: 6px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.1);
  padding-bottom: 10px;
}
.ai-tab {
  height: 32px;
  padding: 0 14px;
  border-radius: 8px;
  border: 1px solid rgba(255, 255, 255, 0.1);
  background: rgba(255, 255, 255, 0.04);
  color: #b7c4da;
  font-size: 13px;
  cursor: pointer;
}
.ai-tab.on {
  background: rgba(106, 162, 255, 0.22);
  border-color: #6aa2ff;
  color: #fff;
  font-weight: 600;
}
.ai-body {
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.ai-status-strip {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.ai-pill {
  padding: 4px 10px;
  border-radius: 999px;
  font-size: 11px;
  background: rgba(255, 255, 255, 0.06);
  border: 1px solid rgba(255, 255, 255, 0.1);
  color: #9ba8bf;
}
.ai-pill.ok {
  background: rgba(34, 197, 94, 0.14);
  border-color: rgba(34, 197, 94, 0.35);
  color: #86efac;
}
.ai-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.ai-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 12px;
  border-radius: 10px;
  background: rgba(255, 255, 255, 0.04);
  border: 1px solid rgba(255, 255, 255, 0.08);
}
.ai-row.active {
  border-color: rgba(106, 162, 255, 0.55);
  background: rgba(106, 162, 255, 0.1);
}
.ai-row-info {
  flex: 1;
  min-width: 0;
}
.ai-row-title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 13px;
  font-weight: 600;
  color: #eef2ff;
}
.ai-row-desc {
  margin-top: 3px;
  font-size: 11px;
  color: rgba(205, 216, 236, 0.65);
}
.ai-badge {
  padding: 1px 6px;
  border-radius: 5px;
  font-size: 10px;
  font-weight: 600;
  background: rgba(255, 255, 255, 0.1);
  color: #cbd5e1;
}
.ai-badge.rec {
  background: rgba(245, 158, 11, 0.22);
  color: #fcd34d;
}
.ai-badge.on {
  background: rgba(106, 162, 255, 0.28);
  color: #bfdbfe;
}
.ai-badge.ok {
  background: rgba(34, 197, 94, 0.22);
  color: #86efac;
}
.ai-prog {
  margin-top: 6px;
  position: relative;
  height: 16px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.1);
  overflow: hidden;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 10px;
}
.ai-prog-fill {
  position: absolute;
  left: 0;
  top: 0;
  bottom: 0;
  background: linear-gradient(90deg, #3b82f6, #8b5cf6);
}
.ai-prog span {
  position: relative;
  z-index: 1;
}
.ai-sub-box {
  padding: 12px;
  border-radius: 10px;
  background: rgba(255, 255, 255, 0.03);
  border: 1px solid rgba(255, 255, 255, 0.08);
}
.ai-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.ai-chip {
  padding: 5px 10px;
  border-radius: 999px;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: #cbd5e1;
  font-size: 12px;
  cursor: pointer;
}
.ai-chip:hover {
  border-color: #6aa2ff;
  color: #fff;
}
.ai-result-card {
  padding: 12px;
  border-radius: 10px;
  background: rgba(106, 162, 255, 0.1);
  border: 1px solid rgba(106, 162, 255, 0.35);
}
</style>
