<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';
import SlidingSegmented from '@/components/SlidingSegmented.vue';
import {
  aiApi,
  formatDuration,
  tauriListen,
  v1Api,
  type AppUpdateView,
  type AsrDownloadProgressView,
  type AsrModelsStatusView,
  type DialogueHitView,
  type ItemView,
  type LanServerStatusView,
  type MultimodalStatusView,
  type NaturalSearchResultView,
  type SimilarItemView,
  type TagMergeSuggestionView,
  type WebSearchSettingsView,
} from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  close: [];
  applySearchResults: [items: ItemView[], total: number, explanation: string];
  playAt: [itemId: string, startMs: number, title: string];
  toast: [message: string];
}>();

type TabId = 'asr' | 'search' | 'multimodal' | 'lan' | 'tools';
const activeTab = ref<TabId>('asr');
const aiTabOptions = [
  { value: 'asr', label: 'GPU 字幕' },
  { value: 'search', label: '自然语言' },
  { value: 'multimodal', label: '🔍 相似/以图' },
  { value: 'lan', label: '📡 多端/遥控' },
  { value: 'tools', label: '标签与联网' },
];

// Tab 4: 多模态语义相似 & 以图搜片 (v1.0.0)
const mmStatus = ref<MultimodalStatusView | null>(null);
const mmBusy = ref(false);
const simQuery = ref('');
const simResults = ref<SimilarItemView[]>([]);
const simLabel = ref('');

// Tab 5: 一核多端局域网串流 & 客厅无线遥控器 + 版本更新 (v1.0.0)
const lanStatus = ref<LanServerStatusView | null>(null);
const lanPort = ref(8765);
const lanPin = ref('');
const lanBusy = ref(false);
const updateInfo = ref<AppUpdateView | null>(null);
const updateBusy = ref(false);

// Tab 1: GPU 实时字幕与模型管理
const asrStatus = ref<AsrModelsStatusView | null>(null);
const serverUrl = ref('');
const downloadingId = ref<string | null>(null);
const downloadPct = ref(0);

// Tab 2: AI 自然语言搜片
const nlPrompt = ref('');
const nlBusy = ref(false);
const nlResult = ref<NaturalSearchResultView | null>(null);

// AI 影院 2.0：台词全文检索直达画面
const dialogueQuery = ref('');
const dialogueBusy = ref(false);
const dialogueHits = ref<DialogueHitView[]>([]);
const dialogueSearched = ref(false);

async function runDialogueSearch() {
  if (!dialogueQuery.value.trim() || dialogueBusy.value) return;
  dialogueBusy.value = true;
  dialogueSearched.value = true;
  try {
    dialogueHits.value = await aiApi.searchDialogue(dialogueQuery.value.trim(), 40);
    if (!dialogueHits.value.length) {
      emit('toast', '未在已生成的 AI/外挂字幕中搜到该台词');
    }
  } catch (err) {
    emit('toast', String(err));
  } finally {
    dialogueBusy.value = false;
  }
}

function jumpToDialogue(hit: DialogueHitView) {
  emit('close');
  emit('playAt', hit.itemId, hit.startMs, hit.title);
}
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
    const [asr, ws, mm, lan] = await Promise.all([
      aiApi.asrModelsStatus(),
      aiApi.websearchSettings(),
      v1Api.multimodalStatus().catch(() => null),
      v1Api.lanServerStatus().catch(() => null),
    ]);
    asrStatus.value = asr;
    serverUrl.value = asr.asrServerUrl || '';
    webCfg.value = ws;
    webEngine.value = ws.engine || 'auto';
    webEndpoint.value = ws.endpoint || '';
    if (mm) mmStatus.value = mm;
    if (lan) {
      lanStatus.value = lan;
      lanPort.value = lan.port || 8765;
      lanPin.value = lan.pin || '';
    }
  } catch (err) {
    emit('toast', String(err));
  }
}

async function buildSemantic() {
  mmBusy.value = true;
  try {
    const rep = await v1Api.buildSemanticIndex();
    emit('toast', `语义向量建库完成：${rep.indexed}/${rep.total} 部（耗时 ${rep.elapsedMs}ms）`);
    mmStatus.value = await v1Api.multimodalStatus();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    mmBusy.value = false;
  }
}

async function buildVisual() {
  mmBusy.value = true;
  try {
    const rep = await v1Api.buildVisualIndex(1200);
    emit('toast', `视觉指纹增量建库完成：新增 ${rep.indexed} 部（耗时 ${rep.elapsedMs}ms）`);
    mmStatus.value = await v1Api.multimodalStatus();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    mmBusy.value = false;
  }
}

async function runSemanticSimilar() {
  const q = simQuery.value.trim();
  if (!q) return;
  mmBusy.value = true;
  try {
    const hits = await v1Api.findSimilarItems(null, q, 24);
    simResults.value = hits;
    simLabel.value = `语义相似「${q}」`;
    mmStatus.value = await v1Api.multimodalStatus();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    mmBusy.value = false;
  }
}

async function runImageSearch() {
  mmBusy.value = true;
  try {
    const hits = await v1Api.pickAndSearchImage(24);
    if (hits.length) {
      simResults.value = hits;
      simLabel.value = '以图搜片视觉匹配';
      mmStatus.value = await v1Api.multimodalStatus();
    }
  } catch (err) {
    emit('toast', String(err));
  } finally {
    mmBusy.value = false;
  }
}

function pushSimilarToWall() {
  if (!simResults.value.length) return;
  emit(
    'applySearchResults',
    simResults.value.map((r) => r.item),
    simResults.value.length,
    simLabel.value || '多模态检索',
  );
  emit('close');
}

async function toggleLanServer() {
  lanBusy.value = true;
  try {
    if (lanStatus.value?.running) {
      lanStatus.value = await v1Api.lanServerStop();
      emit('toast', '局域网移动串流与遥控服务已停止');
    } else {
      lanStatus.value = await v1Api.lanServerStart(Number(lanPort.value) || 8765, lanPin.value.trim());
      emit('toast', `局域网服务已启动：${lanStatus.value.lanUrl}`);
    }
  } catch (err) {
    emit('toast', String(err));
  } finally {
    lanBusy.value = false;
  }
}

async function copyLanUrl() {
  if (!lanStatus.value?.lanUrl) return;
  try {
    await navigator.clipboard.writeText(lanStatus.value.lanUrl);
    emit('toast', '已复制手机访问地址');
  } catch {
    emit('toast', lanStatus.value.lanUrl);
  }
}

async function runCheckUpdate() {
  updateBusy.value = true;
  try {
    updateInfo.value = await v1Api.checkAppUpdate();
    emit('toast', updateInfo.value.message);
  } catch (err) {
    emit('toast', String(err));
  } finally {
    updateBusy.value = false;
  }
}

watch(
  () => props.visible,
  (open) => {
    if (open) void refreshAll();
  },
  { immediate: true },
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

        <SlidingSegmented
          :model-value="activeTab"
          :options="aiTabOptions"
          size="sm"
          block
          @update:model-value="(v) => (activeTab = v as TabId)"
        />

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

          <!-- AI 影院 2.0：台词全文检索直达画面（独家王牌） -->
          <div class="ai-sub-box" style="margin-top: 6px">
            <div class="ai-row-title" style="margin-bottom: 6px">
              <span>💬 台词全文搜片（搜一句台词，一键空降对应画面秒数）</span>
            </div>
            <div class="storage-actions" style="align-items: center">
              <input
                v-model="dialogueQuery"
                class="dir-input"
                type="text"
                placeholder="输入记忆中的一句中文或外语台词，如：你好 / dawn…"
                style="flex: 1; margin: 0"
                @keydown.enter="runDialogueSearch"
              />
              <button class="btn primary" type="button" :disabled="dialogueBusy" @click="runDialogueSearch">
                {{ dialogueBusy ? '检索中…' : '搜台词' }}
              </button>
            </div>
            <div v-if="dialogueHits.length" class="ai-list" style="margin-top: 8px; max-height: 220px; overflow-y: auto">
              <button
                v-for="(h, idx) in dialogueHits"
                :key="`${h.itemId}-${h.startMs}-${idx}`"
                type="button"
                class="ai-dlg-row"
                @click="jumpToDialogue(h)"
              >
                <span class="ai-dlg-time">▶ {{ formatDuration(h.startMs) || '0:00' }}</span>
                <div style="flex: 1; min-width: 0; text-align: left">
                  <div class="ai-dlg-text">{{ h.text }}</div>
                  <div class="muted" style="font-size: 11px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap">
                    {{ h.title }}
                  </div>
                </div>
              </button>
            </div>
            <div v-else-if="dialogueSearched && !dialogueBusy" class="muted" style="font-size: 12px; margin-top: 8px">
              未命中台词（仅检索已挂载外挂字幕或已开启 AI 实时字幕生成的影片）
            </div>
          </div>
        </div>

        <!-- Tab 3: 标签归一 & 代理多引擎联网搜索 -->
        <div v-else-if="activeTab === 'tools'" class="ai-body">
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

        <!-- Tab 4: 多模态语义相似 & 以图搜片 (v1.0.0) -->
        <div v-else-if="activeTab === 'multimodal'" class="ai-body">
          <div v-if="mmStatus" class="ai-status-strip">
            <span class="ai-pill" :class="{ ok: mmStatus.textIndexed > 0 }">
              语义向量：{{ mmStatus.textIndexed }} / {{ mmStatus.totalItems }}
            </span>
            <span class="ai-pill" :class="{ ok: mmStatus.visualIndexed > 0 }">
              视觉指纹：{{ mmStatus.visualIndexed }} / {{ mmStatus.totalItems }}
            </span>
            <span class="ai-pill" :class="{ ok: mmStatus.energyCurves > 0 }">
              高能曲线缓存：{{ mmStatus.energyCurves }}
            </span>
          </div>

          <div class="ai-sub-box">
            <div style="display: flex; gap: 8px; flex-wrap: wrap; margin-bottom: 10px">
              <button class="btn primary" type="button" :disabled="mmBusy" @click="buildSemantic">
                {{ mmBusy ? '处理中...' : '⚡ 一键构建全库语义索引' }}
              </button>
              <button class="btn" type="button" :disabled="mmBusy" @click="buildVisual">
                🖼️ 增量构建视觉指纹库
              </button>
              <button class="btn primary" type="button" :disabled="mmBusy" @click="runImageSearch">
                📷 选择截图「以图搜片」
              </button>
            </div>
            <div class="storage-actions" style="align-items: center">
              <input
                v-model="simQuery"
                class="dir-input"
                type="text"
                placeholder="输入风格/题材/演员/番号前缀，例如：太空科幻 诺兰 或 SSIS"
                style="flex: 1; margin: 0"
                @keyup.enter="runSemanticSimilar"
              />
              <button class="btn primary" type="button" :disabled="mmBusy" @click="runSemanticSimilar">
                语义相似检索
              </button>
            </div>
          </div>

          <div v-if="simResults.length" class="ai-result-card">
            <div style="display: flex; align-items: center; justify-content: space-between; margin-bottom: 8px">
              <strong>{{ simLabel }}（命中 {{ simResults.length }} 部）</strong>
              <button class="btn primary" type="button" @click="pushSimilarToWall">
                应用到海报墙
              </button>
            </div>
            <div class="ai-list" style="max-height: 220px; overflow-y: auto">
              <div v-for="hit in simResults.slice(0, 12)" :key="hit.item.id" class="ai-row">
                <div class="ai-row-info">
                  <div class="ai-row-title">{{ hit.item.title }}</div>
                </div>
                <span class="ai-badge ok">相似度 {{ Math.round(hit.score * 100) }}%</span>
              </div>
            </div>
          </div>
        </div>

        <!-- Tab 5: 一核多端局域网服务 & 客厅无线遥控器 + v1.0.0 更新检查 -->
        <div v-else-if="activeTab === 'lan'" class="ai-body">
          <div class="ai-sub-box">
            <div style="display: flex; align-items: center; justify-content: space-between; margin-bottom: 10px">
              <div>
                <strong>📡 局域网移动影院 PWA & 客厅无线遥控器</strong>
                <p class="muted" style="margin: 3px 0 0; font-size: 12px">
                  手机/iPad 浏览器直连即可原画串流（HTTP Range 206）或化身客厅遥控器控制电脑 F10 影院模式。
                </p>
              </div>
              <span class="ai-pill" :class="{ ok: !!lanStatus?.running }">
                {{ lanStatus?.running ? '● 运行中' : '○ 未启动' }}
              </span>
            </div>
            <div class="storage-actions" style="align-items: center; margin-bottom: 10px">
              <input
                v-model.number="lanPort"
                class="dir-input"
                type="number"
                min="1024"
                max="65535"
                placeholder="端口 8765"
                style="width: 120px; margin: 0"
              />
              <input
                v-model="lanPin"
                class="dir-input"
                type="text"
                maxlength="12"
                placeholder="可选配对 PIN（如 2026，留空直连）"
                style="flex: 1; margin: 0"
              />
              <button class="btn primary" type="button" :disabled="lanBusy" @click="toggleLanServer">
                {{ lanStatus?.running ? '停止局域网服务' : '一键启动局域网服务' }}
              </button>
            </div>
            <div v-if="lanStatus?.running" class="ai-result-card">
              <div style="display: flex; align-items: center; justify-content: space-between; gap: 10px">
                <div>
                  <div style="font-size: 12px; color: var(--txt-dim)">同一 Wi-Fi 下手机/平板浏览器打开：</div>
                  <div style="font-size: 16px; font-weight: 700; color: var(--blue-ink); margin-top: 2px">
                    {{ lanStatus.lanUrl }}
                  </div>
                </div>
                <button class="btn primary" type="button" @click="copyLanUrl">复制地址</button>
              </div>
            </div>
          </div>

          <div class="ai-sub-box">
            <div style="display: flex; align-items: center; justify-content: space-between">
              <div>
                <strong>🚀 AI Cinema v1.0.0 · 跨平台核心与更新检查</strong>
                <p class="muted" style="margin: 3px 0 0; font-size: 12px">
                  {{ updateInfo ? `${updateInfo.message} · ${updateInfo.platform.os}/${updateInfo.platform.arch} · ${updateInfo.platform.hwdecRecommended}` : '支持 Windows 桌面端 + Docker / NAS 无头服务端（cinema-server）' }}
                </p>
              </div>
              <button class="btn" type="button" :disabled="updateBusy" @click="runCheckUpdate">
                {{ updateBusy ? '检查中...' : '检查版本更新' }}
              </button>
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
  max-height: calc(100vh - 108px);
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
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
  color: var(--txt-dim);
}
.ai-pill.ok {
  background: rgba(22, 163, 74, 0.13);
  border-color: rgba(22, 163, 74, 0.32);
  color: var(--green);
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
  border-radius: 12px;
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
}
.ai-row.active {
  border-color: var(--blue-border);
  background: var(--blue-soft);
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
  color: var(--txt);
}
.ai-row-desc {
  margin-top: 3px;
  font-size: 11px;
  color: var(--txt-faint);
}
.ai-badge {
  padding: 2px 7px;
  border-radius: 6px;
  font-size: 10px;
  font-weight: 600;
  background: var(--bg-pill-hover);
  color: var(--txt-dim);
}
.ai-badge.rec {
  background: rgba(217, 130, 24, 0.16);
  color: var(--gold);
}
.ai-badge.on {
  background: var(--blue-soft);
  color: var(--blue-ink);
}
.ai-badge.ok {
  background: rgba(22, 163, 74, 0.15);
  color: var(--green);
}
.ai-prog {
  margin-top: 6px;
  position: relative;
  height: 16px;
  border-radius: 999px;
  background: var(--bg-pill-hover);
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
  background: linear-gradient(90deg, var(--blue), #8b5cf6);
}
.ai-prog span {
  position: relative;
  z-index: 1;
  color: #ffffff;
}
.ai-sub-box {
  padding: 13px 14px;
  border-radius: 12px;
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
}
.ai-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.ai-chip {
  padding: 5px 11px;
  border-radius: 999px;
  border: 1px solid var(--line-soft);
  background: var(--bg-surface);
  color: var(--txt-dim);
  font-size: 12px;
  cursor: pointer;
  transition: border-color 0.16s ease, color 0.16s ease, transform 0.14s var(--cinema-spring);
}
.ai-chip:hover {
  border-color: var(--blue-border);
  color: var(--blue-ink);
}
.ai-chip:active {
  transform: scale(0.95);
}
.ai-result-card {
  padding: 13px 14px;
  border-radius: 12px;
  background: var(--blue-soft);
  border: 1px solid var(--blue-border);
}
.ai-dlg-row {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 10px;
  border-radius: 10px;
  border: 1px solid var(--line-soft);
  background: var(--bg-surface);
  color: var(--txt);
  cursor: pointer;
  transition: border-color 0.15s ease, background-color 0.15s ease;
}
.ai-dlg-row:hover {
  border-color: var(--blue-border);
  background: var(--blue-soft);
}
.ai-dlg-time {
  flex: none;
  padding: 2px 8px;
  border-radius: 7px;
  background: var(--blue-soft);
  color: var(--blue-ink);
  font-size: 11px;
  font-weight: 700;
  font-family: ui-monospace, Consolas, monospace;
}
.ai-dlg-text {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--txt);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>
