<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue';
import {
  assetUrl,
  proApi,
  tauriEmit,
  tauriListen,
  v1Api,
  type BookmarkView,
  type EnergyCurveView,
  type SpriteMetaView,
} from '@/api/cinema';

interface BarState {
  itemId: string | null;
  title: string;
  paused: boolean;
  positionMs: number;
  durationMs: number;
  rate: string;
  rateOpen: boolean;
  subtitleOpen: boolean;
  pictureOpen: boolean;
  moreOpen: boolean;
  volume: number;
  muted: boolean;
  bookmarks: BookmarkView[];
}

const state = reactive<BarState>({
  itemId: null,
  title: '—',
  paused: false,
  positionMs: 0,
  durationMs: 0,
  rate: '1×',
  rateOpen: false,
  subtitleOpen: false,
  pictureOpen: false,
  moreOpen: false,
  volume: 100,
  muted: false,
  bookmarks: [],
});

const spriteMeta = ref<SpriteMetaView | null>(null);
const lastSpriteItem = ref<string | null>(null);
const energyCurve = ref<EnergyCurveView | null>(null);

const energyPathD = computed(() => {
  const c = energyCurve.value;
  if (!c || c.itemId !== state.itemId || !c.buckets.length) return '';
  const n = c.buckets.length;
  const pts: string[] = ['M 0 18'];
  for (let i = 0; i < n; i++) {
    const x = ((i / Math.max(1, n - 1)) * 100).toFixed(2);
    const v = Math.max(0.05, Math.min(1, c.buckets[i] ?? 0.1));
    const y = (18 - v * 16).toFixed(2);
    pts.push(`L ${x} ${y}`);
  }
  pts.push('L 100 18 Z');
  return pts.join(' ');
});

const peakPct = computed(() => {
  const c = energyCurve.value;
  const dur = state.durationMs || c?.durationMs || 0;
  if (!c || c.itemId !== state.itemId || !dur) return null;
  return Math.min(98, Math.max(2, (c.peakMs / dur) * 100));
});

const visible = ref(true);
const dragging = ref(false);
const dragPositionMs = ref(0);
const hoverRatio = ref(0);
const hoverTimeText = ref('0:00');
const timelineRef = ref<HTMLElement | null>(null);
const volumeEditing = ref(false);

let lastAwake = 0;
const unlisteners: Array<() => void> = [];

function formatTime(ms: number): string {
  const total = Math.max(0, Math.floor((Number(ms) || 0) / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const mm = h > 0 ? String(m).padStart(2, '0') : String(m);
  const body = `${mm}:${String(s).padStart(2, '0')}`;
  return h > 0 ? `${h}:${body}` : body;
}

const displayPosMs = computed(() => (dragging.value ? dragPositionMs.value : state.positionMs));
const progressPct = computed(() => {
  if (!state.durationMs) return 0;
  return Math.min(100, Math.max(0, (displayPosMs.value / state.durationMs) * 100));
});
const timeText = computed(
  () =>
    `${formatTime(displayPosMs.value)} / ${state.durationMs ? formatTime(state.durationMs) : '--:--'}`,
);
const isMuted = computed(() => state.muted || Number(state.volume) <= 0);

const hoverSpriteStyle = computed(() => {
  const m = spriteMeta.value;
  if (!m || !state.durationMs || m.itemId !== state.itemId) return null;
  const hoverSec = ((hoverRatio.value / 100) * state.durationMs) / 1000;
  const idx = Math.min(m.count - 1, Math.max(0, Math.floor(hoverSec / Math.max(0.1, m.intervalSec))));
  const col = idx % m.cols;
  const row = Math.floor(idx / m.cols);
  return {
    width: `${m.thumbW}px`,
    height: `${m.thumbH}px`,
    backgroundImage: `url("${assetUrl('sprite', m.itemId)}")`,
    backgroundPosition: `-${col * m.thumbW}px -${row * m.thumbH}px`,
    backgroundSize: `${m.cols * m.thumbW}px ${m.rows * m.thumbH}px`,
  };
});

async function ensureSpriteFor(itemId: string | null) {
  if (!itemId || itemId === lastSpriteItem.value) return;
  lastSpriteItem.value = itemId;
  spriteMeta.value = null;
  energyCurve.value = null;
  try {
    const [meta, curve] = await Promise.all([
      proApi.getTimelineSprite(itemId).catch(() => null),
      v1Api.getEnergyCurve(itemId, false).catch(() => null),
    ]);
    if (meta && meta.itemId === state.itemId) {
      spriteMeta.value = meta;
    }
    if (curve && curve.itemId === state.itemId) {
      energyCurve.value = curve;
    }
  } catch {
    /* ignore */
  }
}

function send(action: string, value?: unknown) {
  void tauriEmit('player-bar-action', { action, value }).catch(() => {});
}

function ratioAt(ev: MouseEvent | PointerEvent): number {
  const el = timelineRef.value;
  if (!el) return 0;
  const rect = el.getBoundingClientRect();
  if (!rect.width) return 0;
  return Math.min(1, Math.max(0, (ev.clientX - rect.left) / rect.width));
}

function previewAt(ev: MouseEvent | PointerEvent): number {
  const ratio = ratioAt(ev);
  const ms = Math.round(ratio * (state.durationMs || 0));
  hoverRatio.value = ratio * 100;
  hoverTimeText.value = state.durationMs ? formatTime(ms) : '0:00';
  return ms;
}

function onTimelineMove(ev: MouseEvent) {
  if (!dragging.value) previewAt(ev);
}

function onTimelineDown(ev: PointerEvent) {
  dragging.value = true;
  timelineRef.value?.setPointerCapture(ev.pointerId);
  dragPositionMs.value = previewAt(ev);
  send('seek-input');
}

function onTimelinePointerMove(ev: PointerEvent) {
  if (!dragging.value) return;
  dragPositionMs.value = previewAt(ev);
}

function onTimelineUp(ev: PointerEvent) {
  if (!dragging.value) return;
  dragging.value = false;
  const ms = previewAt(ev);
  send('seek', ms);
}

function onTimelineCancel() {
  dragging.value = false;
}

function onVolumeInput(ev: Event) {
  const v = Number((ev.target as HTMLInputElement).value);
  state.volume = v;
  send('volume', v);
}

const onDocMove = () => {
  const now = Date.now();
  if (now - lastAwake < 400) return;
  lastAwake = now;
  send('awake');
};
const onDocEnter = () => send('hover', true);
const onDocLeave = () => send('hover', false);

onMounted(async () => {
  document.addEventListener('mousemove', onDocMove);
  document.addEventListener('mouseenter', onDocEnter);
  document.addEventListener('mouseleave', onDocLeave);
  unlisteners.push(
    await tauriListen<Partial<BarState>>('player-bar-state', (next) => {
      if (!next) return;
      if (volumeEditing.value && typeof next.volume === 'number') {
        const { volume: _skip, ...rest } = next;
        Object.assign(state, rest);
      } else {
        Object.assign(state, next);
      }
      if (next.itemId !== undefined) {
        void ensureSpriteFor(next.itemId || null);
      }
    }),
  );
  unlisteners.push(
    await tauriListen<SpriteMetaView>('cinema://sprite-ready', (meta) => {
      if (meta && meta.itemId === state.itemId) {
        spriteMeta.value = meta;
        void v1Api
          .getEnergyCurve(meta.itemId, true)
          .then((curve) => {
            if (curve && curve.itemId === state.itemId) energyCurve.value = curve;
          })
          .catch(() => {});
      }
    }),
  );
  unlisteners.push(
    await tauriListen<boolean>('player-bar-visibility', (show) => {
      visible.value = !!show;
    }),
  );
  send('ready');
});

onBeforeUnmount(() => {
  document.removeEventListener('mousemove', onDocMove);
  document.removeEventListener('mouseenter', onDocEnter);
  document.removeEventListener('mouseleave', onDocLeave);
  for (const fn of unlisteners) fn();
});
</script>

<template>
  <div class="bar" :class="{ out: !visible }">
    <div
      ref="timelineRef"
      class="timeline"
      :class="{ dragging }"
      @mousemove="onTimelineMove"
      @pointerdown="onTimelineDown"
      @pointermove="onTimelinePointerMove"
      @pointerup="onTimelineUp"
      @pointercancel="onTimelineCancel"
    >
      <!-- AI 高能时间轴曲线（悬浮在进度条上方，峰值支持一键空降） -->
      <svg
        v-if="energyPathD"
        class="timeline-energy-svg"
        viewBox="0 0 100 18"
        preserveAspectRatio="none"
        aria-hidden="true"
      >
        <defs>
          <linearGradient id="cinemaEnergyGrad" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="#f59e0b" stop-opacity="0.72" />
            <stop offset="100%" stop-color="#f59e0b" stop-opacity="0.04" />
          </linearGradient>
        </defs>
        <path :d="energyPathD" fill="url(#cinemaEnergyGrad)" />
      </svg>
      <button
        v-if="peakPct !== null && energyCurve"
        type="button"
        class="timeline-peak"
        :style="{ left: `${peakPct}%` }"
        :title="`🔥 高能峰值 ${formatTime(energyCurve.peakMs)}（点击一键空降）`"
        @pointerdown.stop
        @click.stop="send('seek', energyCurve.peakMs)"
      >
        🔥
      </button>
      <div class="timeline-track">
        <div class="timeline-hover" :style="{ width: `${hoverRatio}%` }" />
        <div class="timeline-fill" :style="{ width: `${progressPct}%` }" />
        <button
          v-for="bm in state.bookmarks"
          :key="bm.id"
          type="button"
          class="timeline-bm"
          :title="`${bm.label} (${formatTime(bm.positionMs)})`"
          :style="{
            left: `${state.durationMs ? Math.min(100, Math.max(0, (bm.positionMs / state.durationMs) * 100)) : 0}%`,
          }"
          @pointerdown.stop
          @click.stop="send('seek', bm.positionMs)"
        />
      </div>
      <div class="timeline-tip" :style="{ left: `${hoverRatio}%` }">
        <div v-if="hoverSpriteStyle" class="timeline-sprite" :style="hoverSpriteStyle" />
        <span>{{ hoverTimeText }}</span>
      </div>
    </div>

    <div class="row">
      <button
        class="btn icon"
        type="button"
        :title="state.paused ? '播放（空格）' : '暂停（空格）'"
        aria-label="播放 / 暂停"
        @click="send('toggle')"
      >
        <svg v-if="state.paused" viewBox="0 0 24 24" width="18" height="18" aria-hidden="true">
          <path d="M7 4.5v15l13-7.5z" />
        </svg>
        <svg v-else viewBox="0 0 24 24" width="18" height="18" aria-hidden="true">
          <rect x="6" y="4" width="4" height="16" rx="1" />
          <rect x="14" y="4" width="4" height="16" rx="1" />
        </svg>
      </button>

      <div class="vol">
        <button
          class="btn icon"
          type="button"
          :title="isMuted ? '取消静音（M）' : '静音（M）'"
          aria-label="静音"
          @click="send('mute')"
        >
          <svg v-if="isMuted" viewBox="0 0 24 24" width="18" height="18" aria-hidden="true">
            <path d="M4 9h4l5-4v14l-5-4H4z" />
            <path d="M17 10l5 5M22 10l-5 5" fill="none" stroke="currentColor" stroke-width="1.6" />
          </svg>
          <svg v-else viewBox="0 0 24 24" width="18" height="18" aria-hidden="true">
            <path d="M4 9h4l5-4v14l-5-4H4z" />
            <path d="M16 9a4 4 0 010 6" fill="none" stroke="currentColor" stroke-width="1.6" />
          </svg>
        </button>
        <input
          class="vol-slider"
          type="range"
          min="0"
          max="100"
          step="1"
          :value="Math.round(state.volume)"
          title="音量"
          @focus="volumeEditing = true"
          @blur="volumeEditing = false"
          @input="onVolumeInput"
        />
      </div>

      <div class="time">{{ timeText }}</div>
      <div class="title">{{ state.title || '—' }}</div>
      <div class="spacer" />

      <button class="btn" :class="{ on: state.pictureOpen }" type="button" title="画质超分 / 调色 / 书签 / A-B循环" @click="send('picture')">
        画质
      </button>
      <button class="btn" :class="{ on: state.subtitleOpen }" type="button" title="字幕" @click="send('subtitle')">
        字幕
      </button>
      <button
        class="btn"
        :class="{ on: state.rateOpen }"
        type="button"
        :title="`倍速，当前 ${state.rate || '1×'}`"
        @click="send('rate')"
      >
        倍速
      </button>
      <button class="btn" :class="{ on: state.moreOpen }" type="button" title="更多" @click="send('more')">
        更多
      </button>
      <button class="btn" type="button" title="返回海报墙" @click="send('close')">返回</button>
    </div>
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
  color: #f1f3f6;
  user-select: none;
}
.bar {
  box-sizing: border-box;
  width: 100vw;
  height: 100vh;
  display: flex;
  flex-direction: column;
  justify-content: flex-end;
  padding: 0 12px 6px;
  background: linear-gradient(
    to top,
    rgba(0, 0, 0, 0.74) 0%,
    rgba(0, 0, 0, 0.28) 46%,
    rgba(0, 0, 0, 0) 100%
  );
  opacity: 1;
  transition: opacity 0.2s ease;
}
.bar.out {
  opacity: 0;
}
.timeline {
  position: relative;
  height: 14px;
  margin: 0 2px 2px;
  cursor: pointer;
  display: flex;
  align-items: flex-end;
}
.timeline-track {
  position: relative;
  width: 100%;
  height: 2px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.28);
  transition: height 0.12s ease;
}
.bar:hover .timeline-track,
.timeline.dragging .timeline-track {
  height: 5px;
}
.timeline-fill,
.timeline-hover {
  position: absolute;
  left: 0;
  top: 0;
  bottom: 0;
  border-radius: inherit;
  pointer-events: none;
}
.timeline-fill {
  background: #ff4e45;
}
.timeline-hover {
  background: rgba(255, 255, 255, 0.45);
}
.timeline-tip {
  position: absolute;
  bottom: 16px;
  transform: translateX(-50%);
  padding: 4px 6px;
  border-radius: 6px;
  background: rgba(8, 10, 16, 0.9);
  border: 1px solid rgba(255, 255, 255, 0.14);
  color: #fff;
  font-size: 11px;
  font-family: ui-monospace, Consolas, monospace;
  pointer-events: none;
  display: none;
  flex-direction: column;
  align-items: center;
  gap: 3px;
  white-space: nowrap;
}
.timeline:hover .timeline-tip,
.timeline.dragging .timeline-tip {
  display: flex;
}
.timeline-sprite {
  border-radius: 4px;
  background-repeat: no-repeat;
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.5);
}
.timeline-bm {
  position: absolute;
  top: -3px;
  width: 7px;
  height: 11px;
  padding: 0;
  border: none;
  border-radius: 2px;
  background: #fbbf24;
  transform: translateX(-50%);
  cursor: pointer;
  z-index: 3;
}
.timeline-bm:hover {
  transform: translateX(-50%) scale(1.3);
  background: #fde047;
}
.timeline-energy-svg {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 9px;
  width: 100%;
  height: 16px;
  pointer-events: none;
  opacity: 0.48;
  transition: opacity 0.2s ease;
}
.timeline:hover .timeline-energy-svg,
.timeline.dragging .timeline-energy-svg {
  opacity: 0.92;
}
.timeline-peak {
  position: absolute;
  bottom: 10px;
  transform: translateX(-50%);
  border: none;
  background: transparent;
  padding: 0;
  font-size: 11px;
  line-height: 1;
  cursor: pointer;
  opacity: 0.72;
  transition: transform 0.15s ease, opacity 0.15s ease;
  z-index: 4;
}
.timeline-peak:hover {
  opacity: 1;
  transform: translateX(-50%) scale(1.3);
}
.row {
  display: flex;
  align-items: center;
  gap: 4px;
  min-height: 32px;
}
.title {
  flex: none;
  max-width: 18%;
  margin-right: 6px;
  font-size: 12px;
  color: rgba(255, 255, 255, 0.82);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.btn {
  flex: none;
  height: 28px;
  padding: 0 10px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: #f1f3f6;
  font-size: 13px;
  cursor: pointer;
}
.btn:hover {
  background: rgba(255, 255, 255, 0.14);
}
.btn.on {
  background: rgba(255, 255, 255, 0.2);
}
.btn.icon {
  width: 32px;
  padding: 0;
  display: grid;
  place-items: center;
}
.btn.icon svg {
  fill: currentColor;
}
.spacer {
  flex: 1;
}
.time {
  flex: none;
  margin: 0 8px 0 4px;
  font-family: ui-monospace, Consolas, monospace;
  font-size: 12px;
  color: #f1f3f6;
}
.vol {
  display: flex;
  align-items: center;
  width: 32px;
  overflow: hidden;
  transition: width 0.15s ease;
}
.vol:hover,
.vol:focus-within {
  width: 118px;
}
.vol-slider {
  width: 72px;
  height: 3px;
  margin: 0 6px 0 2px;
  appearance: none;
  background: rgba(255, 255, 255, 0.35);
  border-radius: 999px;
  cursor: pointer;
  opacity: 0;
  transition: opacity 0.15s ease;
}
.vol:hover .vol-slider,
.vol:focus-within .vol-slider {
  opacity: 1;
}
.vol-slider::-webkit-slider-thumb {
  appearance: none;
  width: 11px;
  height: 11px;
  border-radius: 50%;
  background: #fff;
}
</style>
