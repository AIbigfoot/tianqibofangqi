<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue';
import {
  cinemaApi,
  tauriEmit,
  tauriListen,
  type FloatEngineItem,
  type FloatOnlineSubtitle,
  type FloatPanelPayload,
} from '@/api/cinema';

const WIDTH: Record<FloatPanelPayload['kind'], number> = {
  more: 220,
  settings: 340,
  subtitle: 392,
  privacy: 440,
  failure: 440,
  external: 420,
};

const payload = ref<FloatPanelPayload | null>(null);
const sheetRef = ref<HTMLElement | null>(null);

const forwardVal = ref('10');
const delayVal = ref('1');
const soundVal = ref(false);
const subQuery = ref('');
const extPath = ref('');
const pickedEngine = ref<FloatEngineItem | null>(null);
const loadingSubUrl = ref<string | null>(null);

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

    <!-- 播放设置 -->
    <template v-else-if="kind === 'settings'">
      <div class="head">
        <span class="title">播放设置</span>
        <button class="close" type="button" title="收起" @click="send('close')">×</button>
      </div>
      <div class="row">
        <label class="label" for="fp-forward">快进 / 快退</label>
        <input id="fp-forward" v-model="forwardVal" class="input" type="number" min="1" max="300" step="1" @keydown.enter="saveSettings" />
        <span class="unit">秒</span>
      </div>
      <div class="row">
        <label class="label" for="fp-delay">停留预览</label>
        <input id="fp-delay" v-model="delayVal" class="input" type="number" min="0.5" max="10" step="0.5" @keydown.enter="saveSettings" />
        <span class="unit">秒</span>
      </div>
      <div class="row">
        <label class="label" for="fp-sound">预览声音</label>
        <input id="fp-sound" v-model="soundVal" type="checkbox" />
      </div>
      <div class="actions">
        <button class="btn primary" type="button" @click="saveSettings">保存</button>
      </div>
      <div class="note">设置保存在本机，经典模式与主机模式同时生效</div>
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
</style>
