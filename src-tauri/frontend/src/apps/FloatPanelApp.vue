<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue';
import {
  cinemaApi,
  formatDuration,
  proApi,
  tauriEmit,
  tauriListen,
  type BookmarkView,
  type FloatEngineItem,
  type FloatOnlineSubtitle,
  type FloatPanelPayload,
  type VideoPresetView,
} from '@/api/cinema';

const WIDTH: Record<FloatPanelPayload['kind'], number> = {
  more: 220,
  settings: 368,
  subtitle: 392,
  picture: 410,
  privacy: 440,
  failure: 440,
  external: 420,
};

const RATE_PRESETS = [0.5, 0.75, 1, 1.25, 1.5, 2, 3];
const STEP_PRESETS = [5, 10, 15, 30];
const SKIP_PRESETS = [0, 60, 90, 120];

const payload = ref<FloatPanelPayload | null>(null);
const sheetRef = ref<HTMLElement | null>(null);

const forwardVal = ref('10');
const delayVal = ref('1');
const soundVal = ref(false);
const rateVal = ref(1);
const skipIntroSec = ref(0);
const subScalePct = ref(100);
const subPosPct = ref(95);
const subQuery = ref('');
const extPath = ref('');
const pickedEngine = ref<FloatEngineItem | null>(null);
const loadingSubUrl = ref<string | null>(null);

// Step 4: 画质超分 / EQ / 旋转 / A-B循环 / 书签
const presets = ref<VideoPresetView[]>([
  { id: 'original', name: '原画直出', description: '' },
  { id: 'anime4k', name: 'Anime4K 动漫超分', description: '' },
  { id: 'sharpen', name: '写实锐化 (CAS)', description: '' },
  { id: 'hdr_cinema', name: 'HDR 电影映射', description: '' },
  { id: 'night_boost', name: '暗部提亮', description: '' },
]);
const activePreset = ref('original');
const eqB = ref(0);
const eqC = ref(0);
const eqS = ref(0);
const eqG = ref(0);
const rotateDeg = ref(0);
const hflipOn = ref(false);
const loopAMs = ref<number | null>(null);
const loopBMs = ref<number | null>(null);
const bmLabel = ref('');
const picNote = ref('');
const bookmarks = ref<BookmarkView[]>([]);

async function pickPreset(id: string) {
  try {
    activePreset.value = await proApi.applyPreset(id);
    picNote.value = `已切换画质预设：${presets.value.find((p) => p.id === activePreset.value)?.name || activePreset.value}`;
  } catch (err) {
    picNote.value = String(err);
  }
}

function pushEq() {
  void proApi.setEq(eqB.value, eqC.value, eqS.value, eqG.value);
}

function resetEq() {
  eqB.value = 0;
  eqC.value = 0;
  eqS.value = 0;
  eqG.value = 0;
  pushEq();
}

function cycleRotate() {
  rotateDeg.value = (rotateDeg.value + 90) % 360;
  void proApi.setGeometry(rotateDeg.value, hflipOn.value);
}

function toggleFlip() {
  hflipOn.value = !hflipOn.value;
  void proApi.setGeometry(rotateDeg.value, hflipOn.value);
}

function setLoopA() {
  loopAMs.value = payload.value?.picture?.positionMs ?? 0;
  void proApi.setAbLoop(loopAMs.value, loopBMs.value);
  picNote.value = `已设 A 点：${formatDuration(loopAMs.value) || '0:00'}`;
}

function setLoopB() {
  loopBMs.value = payload.value?.picture?.positionMs ?? 0;
  void proApi.setAbLoop(loopAMs.value, loopBMs.value);
  picNote.value = `A-B 循环已生效（至 ${formatDuration(loopBMs.value) || '0:00'}）`;
}

function clearLoop() {
  loopAMs.value = null;
  loopBMs.value = null;
  void proApi.setAbLoop(null, null);
  picNote.value = '已清除 A-B 循环';
}

async function captureFrame() {
  try {
    const path = await proApi.captureScreenshot();
    picNote.value = `高清截图已保存：${path}`;
  } catch (err) {
    picNote.value = String(err);
  }
}

async function addCurrentBookmark() {
  const itemId = payload.value?.picture?.itemId;
  const pos = payload.value?.picture?.positionMs ?? 0;
  if (!itemId) return;
  try {
    await proApi.addBookmark(itemId, pos, bmLabel.value.trim() || `精彩时刻 ${formatDuration(pos) || '0:00'}`);
    bmLabel.value = '';
    bookmarks.value = await proApi.listBookmarks(itemId);
    send('picture-bookmarks-changed');
    picNote.value = '已添加精彩时间点书签';
    void fitWindow();
  } catch (err) {
    picNote.value = String(err);
  }
}

async function removeBookmark(id: string) {
  const itemId = payload.value?.picture?.itemId;
  await proApi.deleteBookmark(id);
  if (itemId) {
    bookmarks.value = await proApi.listBookmarks(itemId);
    send('picture-bookmarks-changed');
    void fitWindow();
  }
}

let lastAwake = 0;
let unlisten: (() => void) | null = null;

const kind = computed(() => payload.value?.kind ?? null);
const delayText = computed(() => {
  const ms = payload.value?.subtitle?.delayMs ?? 0;
  return `${ms > 0 ? '+' : ''}${(ms / 1000).toFixed(1)}s`;
});

function send(action: string, extra?: Record<string, unknown>) {
  void tauriEmit('float-panel-action', { action, ...(extra || {}) }).catch(() => {});
}

async function fitWindow() {
  await nextTick();
  requestAnimationFrame(() => {
    const k = kind.value;
    const el = sheetRef.value;
    if (!k || !el) return;
    const height = Math.max(120, Math.ceil(el.offsetHeight));
    const width = WIDTH[k] || 360;
    void cinemaApi.placeFloatPanel(width, height).catch(() => {});
  });
}

function saveSettings() {
  send('settings-save', {
    forward: Number(forwardVal.value),
    delay: Number(delayVal.value),
    sound: soundVal.value,
  });
}

function pickRate(r: number) {
  rateVal.value = r;
  send('settings-rate', { rate: r });
}

function pickStep(sec: number) {
  forwardVal.value = String(sec);
  saveSettings();
}

function pickSkipIntro(sec: number) {
  skipIntroSec.value = sec;
  send('settings-skip-intro', { sec });
}

function pushSubStyle() {
  void proApi.setSubtitleStyle(subScalePct.value / 100, subPosPct.value).catch(() => {});
  send('subtitle-style', { scale: subScalePct.value / 100, posPct: subPosPct.value });
}

function stepSub(dir: number) {
  void proApi.stepSubtitle(dir).catch(() => {});
}

function loadOnline(item: FloatOnlineSubtitle) {
  loadingSubUrl.value = item.url || null;
  send('subtitle-load', {
    name: item.name,
    url: item.url,
    lang: item.lang,
    source: item.source,
  });
}

async function browseExternal() {
  const open = window.__TAURI__?.dialog?.open;
  if (!open) return;
  const picked = await open({
    title: '选择外挂字幕文件',
    multiple: false,
    filters: [{ name: '字幕文件', extensions: ['srt', 'ass', 'ssa', 'vtt', 'sub'] }],
  }).catch(() => null);
  if (typeof picked === 'string' && picked) {
    extPath.value = picked;
  }
}

const onKeyDown = (ev: KeyboardEvent) => {
  if (ev.key === 'Escape') send('close');
};
const onMouseMove = () => {
  const now = Date.now();
  if (now - lastAwake < 400) return;
  lastAwake = now;
  send('awake');
};

onMounted(async () => {
  document.addEventListener('keydown', onKeyDown);
  document.addEventListener('mousemove', onMouseMove);
  unlisten = await tauriListen<FloatPanelPayload>('float-panel-state', (data) => {
    if (!data || !data.kind) return;
    payload.value = data;
    loadingSubUrl.value = null;
    if (data.kind === 'settings' && data.settings) {
      forwardVal.value = data.settings.forward != null ? String(data.settings.forward) : '';
      delayVal.value = data.settings.delay != null ? String(data.settings.delay) : '';
      soundVal.value = !!data.settings.sound;
      rateVal.value = typeof data.settings.rate === 'number' ? data.settings.rate : 1;
      const sk = (data.settings as Record<string, unknown>).skipIntroSec;
      if (typeof sk === 'number') skipIntroSec.value = sk;
    } else if (data.kind === 'picture' && data.picture) {
      if (data.picture.preset) activePreset.value = data.picture.preset;
      bookmarks.value = Array.isArray(data.picture.bookmarks) ? data.picture.bookmarks : [];
    } else if (data.kind === 'privacy' && data.privacy?.engines) {
      const engines = data.privacy.engines;
      pickedEngine.value =
        engines.find((e) => e.selected) ||
        engines.find((e) => e.locality !== 'remote' || e.authorized) ||
        null;
    }
    void fitWindow();
  });
  send('ready');
});

onBeforeUnmount(() => {
  document.removeEventListener('keydown', onKeyDown);
  document.removeEventListener('mousemove', onMouseMove);
  unlisten?.();
});
</script>

<template>
  <div v-if="kind" ref="sheetRef" class="sheet">
    <!-- 更多 -->
    <template v-if="kind === 'more'">
      <div class="head">
        <span class="title">更多</span>
        <button class="close" type="button" title="收起" @click="send('close')">×</button>
      </div>
      <div class="menu">
        <button class="menu-item" type="button" @click="send('more-settings')">设置</button>
        <button class="menu-item" type="button" @click="send('more-multi')">加入多屏</button>
      </div>
    </template>

    <!-- 统一一级齿轮播放设置（YouTube 风格：倍速 + 步长 + 悬停预览 + 多屏同播一站直达） -->
    <template v-else-if="kind === 'settings'">
      <div class="head">
        <span class="title">播放设置</span>
        <span class="state">当前 {{ rateVal }}×</span>
        <button class="close" type="button" title="收起" @click="send('close')">×</button>
      </div>

      <div class="sub-title">播放速度</div>
      <div class="pill-grid">
        <button
          v-for="r in RATE_PRESETS"
          :key="r"
          type="button"
          class="pill-opt"
          :class="{ active: Math.abs(rateVal - r) < 0.01 }"
          @click="pickRate(r)"
        >
          {{ r === 1 ? '正常' : `${r}×` }}
        </button>
      </div>

      <div class="sub-title">快进 / 快退步长</div>
      <div class="row" style="gap: 5px; margin-bottom: 10px">
        <button
          v-for="s in STEP_PRESETS"
          :key="s"
          type="button"
          class="pill-opt step-opt"
          :class="{ active: Number(forwardVal) === s }"
          @click="pickStep(s)"
        >
          {{ s }}s
        </button>
        <input
          id="fp-forward"
          v-model="forwardVal"
          class="input"
          style="width: 58px; margin-left: auto; text-align: center"
          type="number"
          min="1"
          max="300"
          step="1"
          title="自定义步长（秒）"
          @keydown.enter="saveSettings"
        />
        <span class="unit">秒</span>
      </div>

      <div class="sub-title">跳过片头（OP / 追剧自动提示）</div>
      <div class="row" style="gap: 5px; margin-bottom: 10px">
        <button
          v-for="s in SKIP_PRESETS"
          :key="s"
          type="button"
          class="pill-opt step-opt"
          :class="{ active: skipIntroSec === s }"
          @click="pickSkipIntro(s)"
        >
          {{ s === 0 ? '关闭' : `${s}s` }}
        </button>
      </div>

      <div class="sub-title">悬停预览</div>
      <div class="row">
        <label class="label" for="fp-delay">停留延迟</label>
        <input id="fp-delay" v-model="delayVal" class="input" style="width: 72px" type="number" min="0.5" max="10" step="0.5" @keydown.enter="saveSettings" />
        <span class="unit">秒</span>
        <label class="toggle-inline">
          <input id="fp-sound" v-model="soundVal" type="checkbox" />
          <span>预览声音</span>
        </label>
      </div>

      <div class="actions" style="justify-content: space-between; margin-top: 10px">
        <button class="btn multi-btn" type="button" @click="send('more-multi')">📺 加入多屏同播</button>
        <button class="btn primary" type="button" @click="saveSettings">保存设置</button>
      </div>
      <div class="note">设置保存在本机，经典模式与 Nior 主机模式同步生效</div>
    </template>

    <!-- 字幕面板 -->
    <template v-else-if="kind === 'subtitle'">
      <div class="head">
        <span class="title">字幕</span>
        <span class="state">{{ payload?.subtitle?.stateText || '未挂载字幕' }}</span>
        <button class="close" type="button" title="收起" @click="send('close')">×</button>
      </div>

      <div v-if="payload?.subtitle?.notices?.length" class="notices">
        <div v-for="(n, idx) in payload.subtitle.notices" :key="idx" class="warn">{{ n }}</div>
      </div>

      <div v-if="payload?.subtitle?.tracks?.length" class="tracks">
        <div class="sub-title">字幕轨道</div>
        <div
          v-for="(t, idx) in payload.subtitle.tracks"
          :key="idx"
          class="track"
          :class="{ on: t.active }"
        >
          <span class="name">{{ t.kind || '字幕' }}</span>
          <span v-if="t.lang" class="tag">{{ t.lang }}</span>
          <span v-if="typeof t.cueCount === 'number'" class="meta">{{ t.cueCount }} 句</span>
        </div>
      </div>

      <div class="sub-title">本地字幕与时间轴偏移</div>
      <div class="search" style="gap: 4px; margin-bottom: 6px; flex-wrap: wrap">
        <button class="btn" type="button" title="提前 0.5 秒" @click="send('subtitle-delay', { deltaMs: -500 })">-0.5s</button>
        <button class="btn" type="button" title="提前 0.1 秒" @click="send('subtitle-delay', { deltaMs: -100 })">-0.1s</button>
        <button class="btn" type="button" title="点击归零" style="min-width: 58px" @click="send('subtitle-delay-reset')">{{ delayText }}</button>
        <button class="btn" type="button" title="延后 0.1 秒" @click="send('subtitle-delay', { deltaMs: 100 })">+0.1s</button>
        <button class="btn" type="button" title="延后 0.5 秒" @click="send('subtitle-delay', { deltaMs: 500 })">+0.5s</button>
        <button class="btn primary" type="button" style="margin-left: auto" @click="send('subtitle-pick-local')">加载本地…</button>
      </div>
      <div class="search" style="gap: 6px; margin-bottom: 6px; flex-wrap: wrap">
        <button class="btn" type="button" title="跳回上一句字幕（快捷键 [ ）" @click="stepSub(-1)">⏮ 上一句 [</button>
        <button class="btn" type="button" title="跳至下一句字幕（快捷键 ] ）" @click="stepSub(1)">下一句 ] ⏭</button>
        <button class="btn" type="button" @click="send('subtitle-export', { format: 'srt' })">导出 .srt</button>
        <button class="btn" type="button" @click="send('subtitle-export', { format: 'ass' })">导出 .ass</button>
      </div>

      <div class="sub-title">字幕外观实时调节（nPlayer / IINA）</div>
      <div class="eq-grid">
        <label class="eq-item">
          <span>字号 {{ subScalePct }}%</span>
          <input v-model.number="subScalePct" type="range" min="70" max="160" step="5" @input="pushSubStyle" />
        </label>
        <label class="eq-item">
          <span>垂直位置 {{ subPosPct }}%</span>
          <input v-model.number="subPosPct" type="range" min="65" max="100" step="1" @input="pushSubStyle" />
        </label>
      </div>

      <div class="sub-title">在线字幕</div>
      <div class="search">
        <input
          v-model="subQuery"
          class="input grow"
          type="text"
          placeholder="番号或片名，留空自动识别"
          @keydown.enter="send('subtitle-search', { query: subQuery })"
        />
        <button class="btn primary" type="button" @click="send('subtitle-search', { query: subQuery })">搜索</button>
      </div>
      <div v-if="payload?.subtitle?.status" class="status">{{ payload.subtitle.status }}</div>
      <div v-if="payload?.subtitle?.results?.length" class="list">
        <button
          v-for="(item, idx) in payload.subtitle.results"
          :key="idx"
          type="button"
          class="item"
          :disabled="loadingSubUrl === item.url"
          @click="loadOnline(item)"
        >
          <span class="name">{{ item.name || '字幕' }}</span>
          <span class="tag">{{ item.lang || '未标注' }}</span>
          <span class="meta">{{ String(item.ext || '').toUpperCase() }} · {{ item.source || '' }}</span>
        </button>
      </div>
      <div class="note">字幕来源：迅雷影音字幕库，点选后立即挂载</div>
    </template>

    <!-- 画质超分 / 实时调色 / A-B循环 / 精彩书签（Step 4） -->
    <template v-else-if="kind === 'picture'">
      <div class="head">
        <span class="title">画质超分与影院工具箱</span>
        <button class="close" type="button" title="收起" @click="send('close')">×</button>
      </div>

      <div class="sub-title">GLSL 一键画质预设（热切换）</div>
      <div class="search" style="flex-wrap: wrap; gap: 5px; margin-bottom: 6px">
        <button
          v-for="p in presets"
          :key="p.id"
          type="button"
          class="btn"
          :class="{ primary: activePreset === p.id }"
          @click="pickPreset(p.id)"
        >
          {{ p.name }}
        </button>
      </div>

      <div class="sub-title" style="display: flex; justify-content: space-between; align-items: center">
        <span>实时画面调色 (EQ)</span>
        <button class="btn" style="height: 22px; font-size: 11px" type="button" @click="resetEq">归零</button>
      </div>
      <div class="eq-grid">
        <label class="eq-item"><span>亮度 {{ eqB }}</span><input v-model.number="eqB" type="range" min="-50" max="50" @input="pushEq" /></label>
        <label class="eq-item"><span>对比 {{ eqC }}</span><input v-model.number="eqC" type="range" min="-50" max="50" @input="pushEq" /></label>
        <label class="eq-item"><span>饱和 {{ eqS }}</span><input v-model.number="eqS" type="range" min="-50" max="50" @input="pushEq" /></label>
        <label class="eq-item"><span>伽马 {{ eqG }}</span><input v-model.number="eqG" type="range" min="-50" max="50" @input="pushEq" /></label>
      </div>

      <div class="sub-title">画面几何 · A-B 循环 · 高清截图</div>
      <div class="search" style="flex-wrap: wrap; gap: 5px; margin-bottom: 6px">
        <button class="btn" type="button" @click="cycleRotate">旋转 {{ rotateDeg }}°</button>
        <button class="btn" :class="{ primary: hflipOn }" type="button" @click="toggleFlip">水平镜像</button>
        <button class="btn" :class="{ primary: loopAMs !== null }" type="button" @click="setLoopA">设 A 点</button>
        <button class="btn" :class="{ primary: loopBMs !== null }" type="button" @click="setLoopB">设 B 点</button>
        <button v-if="loopAMs !== null || loopBMs !== null" class="btn" type="button" @click="clearLoop">清循环</button>
        <button class="btn primary" type="button" style="margin-left: auto" @click="captureFrame">高清截图</button>
      </div>

      <div class="sub-title">精彩时间点书签</div>
      <div class="search" style="margin-bottom: 6px">
        <input
          v-model="bmLabel"
          class="input grow"
          type="text"
          placeholder="书签备注（留空自动以时间命名）"
          @keydown.enter="addCurrentBookmark"
        />
        <button class="btn primary" type="button" @click="addCurrentBookmark">打点</button>
      </div>
      <div v-if="bookmarks.length" class="list" style="max-height: 110px">
        <div v-for="bm in bookmarks" :key="bm.id" class="track">
          <button
            class="btn"
            style="height: 22px; padding: 0 6px; font-family: monospace"
            type="button"
            @click="send('picture-seek', { positionMs: bm.positionMs })"
          >
            {{ formatDuration(bm.positionMs) || '0:00' }}
          </button>
          <span class="name">{{ bm.label }}</span>
          <button class="close" style="margin-left: 0" type="button" title="删除" @click="removeBookmark(bm.id)">×</button>
        </div>
      </div>
      <div v-if="picNote" class="status">{{ picNote }}</div>
    </template>

    <!-- 隐私告知 -->
    <template v-else-if="kind === 'privacy'">
      <div class="head">
        <span class="title">开启实时字幕</span>
        <button class="close" type="button" title="收起" @click="send('close')">×</button>
      </div>
      <p>实时字幕会在播放时识别音频。开启前请确认音频是否会离开本机：</p>
      <div v-if="payload?.privacy?.note" class="warn">{{ payload.privacy.note }}</div>
      <div>
        <button
          v-for="engine in payload?.privacy?.engines || []"
          :key="engine.id"
          type="button"
          class="engine"
          :class="{ on: pickedEngine?.id === engine.id }"
          :disabled="engine.locality === 'remote' && !engine.authorized"
          @click="pickedEngine = engine"
        >
          <span class="name">{{ engine.locality === 'remote' ? '远端引擎' : '本地引擎' }} · {{ engine.id }}</span>
          <span class="desc">
            {{
              engine.locality === 'remote'
                ? engine.authorized
                  ? '音频会上传到远端服务'
                  : '未授权，无法使用'
                : '完全离线，音频不会离开本机'
            }}
          </span>
        </button>
      </div>
      <p>选择本地引擎即为「仅本地模式」：识别完全离线，音频不会离开本机。</p>
      <div class="actions">
        <button class="btn" type="button" @click="send('privacy-cancel')">取消</button>
        <button
          class="btn primary"
          type="button"
          @click="
            send('privacy-confirm', {
              engineId: pickedEngine?.id,
              locality: pickedEngine?.locality || 'local',
            })
          "
        >
          确认开启
        </button>
      </div>
    </template>

    <!-- 失败三出口 -->
    <template v-else-if="kind === 'failure'">
      <div class="head">
        <span class="title">实时字幕生成失败</span>
        <button class="close" type="button" title="收起" @click="send('close')">×</button>
      </div>
      <p>{{ payload?.failure?.reason || '实时字幕生成失败。' }}</p>
      <p>播放与界面不受影响，可继续观看。</p>
      <div class="actions">
        <button class="btn primary" type="button" @click="send('failure-external')">加载外挂字幕</button>
        <button class="btn" type="button" @click="send('failure-dictation')">仅做原文听写</button>
        <button class="btn" type="button" @click="send('failure-close')">关闭实时字幕</button>
      </div>
    </template>

    <!-- 外挂字幕 -->
    <template v-else-if="kind === 'external'">
      <div class="head">
        <span class="title">加载外挂字幕</span>
        <button class="close" type="button" title="收起" @click="send('close')">×</button>
      </div>
      <p>请选择本地字幕文件（.srt / .ass / .vtt）或输入绝对路径：</p>
      <div class="search" style="margin-bottom: 8px">
        <input
          v-model="extPath"
          class="input grow"
          type="text"
          spellcheck="false"
          placeholder="例如 D:\Movies\影片名.srt"
          @keydown.enter="send('external-confirm', { path: extPath })"
        />
        <button class="btn" type="button" @click="browseExternal">浏览…</button>
      </div>
      <div class="actions">
        <button class="btn" type="button" @click="send('external-cancel')">取消</button>
        <button class="btn primary" type="button" @click="send('external-confirm', { path: extPath })">加载</button>
      </div>
    </template>
  </div>
</template>

<style>
html,
body {
  margin: 0;
  padding: 0;
  background: transparent;
  overflow: hidden;
  font-family: 'Microsoft YaHei', 'PingFang SC', system-ui, sans-serif;
  color: #e8edf5;
  user-select: none;
}
.sheet {
  box-sizing: border-box;
  width: 100vw;
  padding: 14px 16px;
  border: 1px solid rgba(255, 255, 255, 0.14);
  border-radius: 14px;
  background: rgba(14, 18, 27, 0.86);
  backdrop-filter: blur(22px);
  box-shadow: 0 18px 46px rgba(0, 0, 0, 0.6);
}
.head {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 10px;
}
.title {
  font-size: 14px;
  font-weight: 700;
}
.state {
  font-size: 11px;
  color: #8a94a6;
}
.close {
  margin-left: auto;
  width: 22px;
  height: 22px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: #97a3b6;
  font-size: 16px;
  cursor: pointer;
}
.close:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}
.menu {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.menu-item {
  height: 34px;
  padding: 0 12px;
  border: 1px solid rgba(255, 255, 255, 0.08);
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.05);
  color: #e8edf5;
  text-align: left;
  font-size: 13px;
  cursor: pointer;
}
.menu-item:hover {
  border-color: #6aa2ff;
  background: rgba(106, 162, 255, 0.16);
}
.row {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-bottom: 10px;
}
.label {
  width: 82px;
  font-size: 12px;
  color: #b7c1d4;
}
.unit {
  font-size: 12px;
  color: #8a94a6;
}
.input {
  height: 30px;
  padding: 0 10px;
  border: 1px solid rgba(255, 255, 255, 0.14);
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.06);
  color: #eef2ff;
  font-size: 12px;
  box-sizing: border-box;
}
.input.grow {
  flex: 1;
  min-width: 0;
}
.btn {
  height: 30px;
  padding: 0 10px;
  border: 1px solid rgba(255, 255, 255, 0.14);
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.07);
  color: #e8edf5;
  font-size: 12px;
  cursor: pointer;
}
.btn:hover {
  border-color: #6aa2ff;
}
.btn.primary {
  background: #3b7be5;
  border-color: #4f8ef7;
  color: #fff;
}
.actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 10px;
}
.sub-title {
  font-size: 11px;
  font-weight: 600;
  color: #96a4bd;
  margin: 8px 0 6px;
}
.search {
  display: flex;
  gap: 6px;
  align-items: center;
}
.note {
  margin-top: 8px;
  font-size: 11px;
  color: #8a94a6;
  line-height: 1.45;
}
.warn {
  padding: 8px 10px;
  border-radius: 8px;
  background: rgba(245, 158, 11, 0.14);
  border: 1px solid rgba(245, 158, 11, 0.3);
  color: #fde68a;
  font-size: 12px;
  margin-bottom: 8px;
}
.status {
  margin-top: 6px;
  font-size: 12px;
  color: #93c5fd;
}
.tracks,
.list {
  display: flex;
  flex-direction: column;
  gap: 5px;
  max-height: 170px;
  overflow-y: auto;
  margin-top: 6px;
}
.track,
.item,
.engine {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 7px 9px;
  border-radius: 8px;
  border: 1px solid rgba(255, 255, 255, 0.1);
  background: rgba(255, 255, 255, 0.04);
  color: #e8edf5;
  font-size: 12px;
  text-align: left;
  width: 100%;
  box-sizing: border-box;
  cursor: pointer;
}
.track.on,
.engine.on {
  border-color: #6aa2ff;
  background: rgba(106, 162, 255, 0.18);
}
.engine {
  flex-direction: column;
  align-items: flex-start;
  margin-bottom: 6px;
}
.engine .desc {
  font-size: 11px;
  color: #8a94a6;
}
.name {
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.tag {
  padding: 1px 6px;
  border-radius: 5px;
  background: rgba(106, 162, 255, 0.2);
  color: #bfdbfe;
  font-size: 11px;
}
.meta {
  font-size: 11px;
  color: #8a94a6;
}
p {
  margin: 6px 0;
  font-size: 12px;
  color: #b7c1d4;
  line-height: 1.5;
}
.eq-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 6px 10px;
  margin-bottom: 6px;
}
.eq-item {
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 11px;
  color: #b7c1d4;
}
.eq-item input {
  width: 100%;
}
.pill-grid {
  display: grid;
  grid-template-columns: repeat(7, 1fr);
  gap: 4px;
  margin-bottom: 10px;
}
.pill-opt {
  height: 28px;
  padding: 0 4px;
  border-radius: 8px;
  border: 1px solid rgba(255, 255, 255, 0.12);
  background: rgba(255, 255, 255, 0.05);
  color: #d6deec;
  font-size: 11.5px;
  font-weight: 600;
  font-family: ui-monospace, Consolas, monospace;
  cursor: pointer;
  transition: background 0.15s ease, border-color 0.15s ease, color 0.15s ease, transform 0.14s ease;
}
.pill-opt:hover {
  background: rgba(255, 255, 255, 0.14);
  color: #fff;
}
.pill-opt:active {
  transform: scale(0.94);
}
.pill-opt.active {
  background: rgba(239, 68, 68, 0.24);
  border-color: rgba(239, 68, 68, 0.72);
  color: #fecaca;
}
.step-opt {
  padding: 0 9px;
}
.toggle-inline {
  margin-left: auto;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 12px;
  color: #c5cfe0;
  cursor: pointer;
}
.multi-btn {
  background: rgba(255, 255, 255, 0.08);
  border-color: rgba(255, 255, 255, 0.18);
}
.multi-btn:hover {
  border-color: #6aa2ff;
  background: rgba(106, 162, 255, 0.18);
}
</style>
