<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue';
import {
  assetUrl,
  cinemaApi,
  proApi,
  tauriEmit,
  tauriListen,
  v1Api,
  type BookmarkView,
  type ChapterView,
  type EnergyCurveView,
  type NextEpisodeView,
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
  forwardSeconds: number;
  skipIntroSec: number;
  miniActive: boolean;
  subtitleOpen: boolean;
  pictureOpen: boolean;
  settingsOpen: boolean;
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
  forwardSeconds: 10,
  skipIntroSec: 0,
  miniActive: false,
  subtitleOpen: false,
  pictureOpen: false,
  settingsOpen: false,
  moreOpen: false,
  volume: 100,
  muted: false,
  bookmarks: [],
});

const spriteMeta = ref<SpriteMetaView | null>(null);
const lastSpriteItem = ref<string | null>(null);
const energyCurve = ref<EnergyCurveView | null>(null);
const chapters = ref<ChapterView[]>([]);
const nextEpisode = ref<NextEpisodeView | null>(null);

const showNextEpPill = computed(() => {
  if (!nextEpisode.value || !state.durationMs) return false;
  const remMs = state.durationMs - (state.positionMs || 0);
  return remMs <= 60_000 && remMs >= -2000;
});

const chapterTicks = computed(() => {
  const dur = state.durationMs;
  if (!dur || !chapters.value.length) return [];
  return chapters.value
    .filter((c) => c.timeMs > 1500 && c.timeMs < dur - 1500)
    .map((c) => ({
      ...c,
      pct: Math.min(99, Math.max(1, (c.timeMs / dur) * 100)),
    }));
});

const hoverChapterTitle = computed(() => {
  if (!chapters.value.length || !state.durationMs) return '';
  const hoverMs = (hoverRatio.value / 100) * state.durationMs;
  let cur = '';
  for (const c of chapters.value) {
    if (c.timeMs <= hoverMs) cur = c.title;
    else break;
  }
  return cur;
});

/** 自动判定是否处于「片头/OP」区间：支持内嵌章节 OP/Intro 识别，或用户手动设定的跳过片头秒数。 */
const skipIntroTargetMs = computed<number | null>(() => {
  const pos = state.positionMs || 0;
  const dur = state.durationMs || 0;
  if (dur <= 0 || pos >= dur - 5000) return null;

  // 1. 优先识别内嵌 OP / Intro / 片头 章节
  for (let i = 0; i < chapters.value.length; i += 1) {
    const ch = chapters.value[i];
    if (!ch) continue;
    const isIntro = /\b(op|opening|intro|theme)\b|片头|主题曲/i.test(ch.title);
    if (!isIntro) continue;
    const nextMs = chapters.value[i + 1]?.timeMs ?? Math.min(dur, ch.timeMs + 100_000);
    if (pos >= ch.timeMs && pos < nextMs - 2000) {
      return nextMs;
    }
  }

  // 2. 兜底使用用户配置的片头秒数（例如 60s / 90s / 120s）
  const sec = Number(state.skipIntroSec) || 0;
  if (sec > 0 && pos < sec * 1000 - 1500 && sec * 1000 < dur - 5000) {
    return sec * 1000;
  }
  return null;
});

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

// 触觉微动效状态（快退/快进轻扭、截图快门闪光）
const nudgeDir = ref<'back' | 'fwd' | null>(null);
const shutterFlash = ref(false);
let nudgeTimer: ReturnType<typeof setTimeout> | null = null;
let shutterTimer: ReturnType<typeof setTimeout> | null = null;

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

const seekStepSec = computed(() => {
  const s = Math.round(Number(state.forwardSeconds) || 10);
  return Math.max(1, Math.min(300, s));
});

const displayPosMs = computed(() => (dragging.value ? dragPositionMs.value : state.positionMs));
const progressPct = computed(() => {
  if (!state.durationMs) return 0;
  return Math.min(100, Math.max(0, (displayPosMs.value / state.durationMs) * 100));
});
const clampedTipPct = computed(() => Math.min(94, Math.max(6, hoverRatio.value)));
const timeText = computed(
  () =>
    `${formatTime(displayPosMs.value)} / ${state.durationMs ? formatTime(state.durationMs) : '--:--'}`,
);
const isMuted = computed(() => state.muted || Number(state.volume) <= 0);
const isCustomRate = computed(() => !!state.rate && state.rate !== '1×' && state.rate !== '1.0×');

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
  chapters.value = [];
  nextEpisode.value = null;
  try {
    const [meta, curve, chs, nextEp] = await Promise.all([
      proApi.getTimelineSprite(itemId).catch(() => null),
      v1Api.getEnergyCurve(itemId, false).catch(() => null),
      proApi.getChapters().catch(() => [] as ChapterView[]),
      cinemaApi.nextEpisodeFor(itemId).catch(() => null),
    ]);
    if (meta && meta.itemId === state.itemId) {
      spriteMeta.value = meta;
    }
    if (curve && curve.itemId === state.itemId) {
      energyCurve.value = curve;
    }
    if (chs && chs.length && itemId === state.itemId) {
      chapters.value = chs;
    }
    if (nextEp && itemId === state.itemId) {
      nextEpisode.value = nextEp;
    }
  } catch {
    /* ignore */
  }
}

function send(action: string, value?: unknown) {
  void tauriEmit('player-bar-action', { action, value }).catch(() => {});
}

function triggerSeekRel(dir: 'back' | 'fwd') {
  const deltaMs = (dir === 'back' ? -1 : 1) * seekStepSec.value * 1000;
  nudgeDir.value = dir;
  if (nudgeTimer) clearTimeout(nudgeTimer);
  nudgeTimer = setTimeout(() => {
    nudgeDir.value = null;
  }, 260);
  send('seek-rel', deltaMs);
}

function triggerCapture() {
  shutterFlash.value = true;
  if (shutterTimer) clearTimeout(shutterTimer);
  shutterTimer = setTimeout(() => {
    shutterFlash.value = false;
  }, 360);
  send('capture');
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

function onStageWheel(ev: WheelEvent) {
  if (!ev.deltaY) return;
  ev.preventDefault();
  if (ev.shiftKey) {
    const step = ev.deltaY < 0 ? 5000 : -5000;
    send('seek-rel', step);
  } else {
    const delta = ev.deltaY < 0 ? 5 : -5;
    send('wheel-vol', delta);
  }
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
  if (nudgeTimer) clearTimeout(nudgeTimer);
  if (shutterTimer) clearTimeout(shutterTimer);
  document.removeEventListener('mousemove', onDocMove);
  document.removeEventListener('mouseenter', onDocEnter);
  document.removeEventListener('mouseleave', onDocLeave);
  for (const fn of unlisteners) fn();
});
</script>

<template>
  <div class="bar-stage" :class="{ out: !visible }" @wheel.prevent="onStageWheel">
    <!-- 跳过片头 / 下一集悬浮胶囊（Frame Player / SenPlayer / Plex 风格） -->
    <button
      v-if="showNextEpPill && nextEpisode"
      class="skip-intro-pill"
      type="button"
      :title="`点击立即连播下一集：${nextEpisode.title}`"
      @click="send('next-episode', nextEpisode.id)"
    >
      ▶ 下一集：{{ nextEpisode.title.slice(0, 22) }}
    </button>
    <button
      v-else-if="skipIntroTargetMs !== null"
      class="skip-intro-pill"
      type="button"
      title="一键跳过当前片头 / OP"
      @click="send('seek', skipIntroTargetMs)"
    >
      ⏭ 跳过片头
    </button>

    <!-- Nior 悬浮圆角毛玻璃控制岛（YouTube 2025/2026 + IINA 1.5.0 风格） -->
    <div class="osc-pill">
      <!-- 顶部交互进度条（悬停自动增粗 + 徕卡红指示点 + AI 高能曲线 + 书签打点） -->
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
          <span
            v-for="(ch, idx) in chapterTicks"
            :key="idx"
            class="timeline-chapter"
            :style="{ left: `${ch.pct}%` }"
            :title="ch.title"
          />
          <div class="timeline-thumb" :style="{ left: `${progressPct}%` }" />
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

        <div class="timeline-tip" :style="{ left: `${clampedTipPct}%` }">
          <div v-if="hoverSpriteStyle" class="timeline-sprite" :style="hoverSpriteStyle" />
          <span v-if="hoverChapterTitle" class="timeline-ch-lbl">{{ hoverChapterTitle }}</span>
          <span>{{ hoverTimeText }}</span>
        </div>
      </div>

      <!-- 主控制行：左侧播放控制 + 音量 + 时间/片名 | 右侧 YouTube 黄金 5 图标 -->
      <div class="row">
        <!-- 快退 -Ns -->
        <button
          class="ico-btn seek-btn"
          :class="{ 'nudge-back': nudgeDir === 'back' }"
          type="button"
          :title="`快退 ${seekStepSec} 秒（←）`"
          @click="triggerSeekRel('back')"
        >
          <svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M3 12a9 9 0 1 0 3-6.7L3 8" />
            <path d="M3 3v5h5" />
          </svg>
          <span class="seek-num">{{ seekStepSec }}</span>
        </button>

        <!-- 主播放 / 暂停按钮 -->
        <button
          class="ico-btn play-btn"
          type="button"
          :title="state.paused ? '播放（空格）' : '暂停（空格）'"
          aria-label="播放 / 暂停"
          @click="send('toggle')"
        >
          <svg v-if="state.paused" viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true">
            <path d="M8 5.14v13.72a1 1 0 0 0 1.52.85l11.02-6.86a1 1 0 0 0 0-1.7L9.52 4.29A1 1 0 0 0 8 5.14z" />
          </svg>
          <svg v-else viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true">
            <rect x="6.5" y="4.5" width="4" height="15" rx="1.4" />
            <rect x="13.5" y="4.5" width="4" height="15" rx="1.4" />
          </svg>
        </button>

        <!-- 快进 +Ns -->
        <button
          class="ico-btn seek-btn"
          :class="{ 'nudge-fwd': nudgeDir === 'fwd' }"
          type="button"
          :title="`快进 ${seekStepSec} 秒（→）`"
          @click="triggerSeekRel('fwd')"
        >
          <svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M21 12a9 9 0 1 1-3-6.7L21 8" />
            <path d="M21 3v5h-5" />
          </svg>
          <span class="seek-num">{{ seekStepSec }}</span>
        </button>

        <!-- 音量图标 + 悬停展开滑条 -->
        <div class="vol">
          <button
            class="ico-btn"
            type="button"
            :title="isMuted ? '取消静音（M）' : '静音（M）'"
            aria-label="静音"
            @click="send('mute')"
          >
            <svg v-if="isMuted" viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M11 5L6 9H2v6h4l5 4V5z" fill="currentColor" stroke="none" />
              <path d="M22 9l-6 6M16 9l6 6" />
            </svg>
            <svg v-else viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M11 5L6 9H2v6h4l5 4V5z" fill="currentColor" stroke="none" />
              <path d="M15.5 8.5a5 5 0 0 1 0 7" />
              <path v-if="state.volume >= 50" d="M18.8 5.8a9 9 0 0 1 0 12.4" opacity="0.72" />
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
        <span class="sep" aria-hidden="true">·</span>
        <div class="title" :title="state.title || '—'">{{ state.title || '—' }}</div>

        <!-- 非 1× 倍速时显示轻量可点胶囊，点击直达统一齿轮设置面板 -->
        <button
          v-if="isCustomRate"
          class="rate-pill"
          type="button"
          title="当前倍速，点击调整播放设置"
          @click="send('settings')"
        >
          {{ state.rate }}
        </button>

        <div class="spacer" />

        <!-- 右侧 YouTube 黄金 5 图标（极简线性 SVG，彻底消除「更多 → 设置」套娃） -->
        <div class="right-group">
          <!-- 1. 画质超分 / EQ 调色 / A-B 循环 / 书签 -->
          <button
            class="ico-btn"
            :class="{ on: state.pictureOpen }"
            type="button"
            title="画质超分 · 调色 · 精彩书签"
            @click="send('picture')"
          >
            <svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M12 3l1.9 4.6L18.5 9.5l-4.6 1.9L12 16l-1.9-4.6L5.5 9.5l4.6-1.9L12 3z" />
              <path d="M19 15l.9 2.1L22 18l-2.1.9L19 21l-.9-2.1L16 18l2.1-.9L19 15z" />
            </svg>
          </button>

          <!-- 2. 字幕与实时 AI 翻译（激活态底部徕卡红指示条） -->
          <button
            class="ico-btn cc-btn"
            :class="{ on: state.subtitleOpen }"
            type="button"
            title="字幕与 AI 实时翻译"
            @click="send('subtitle')"
          >
            <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <rect x="2.5" y="4.5" width="19" height="15" rx="3" />
              <path d="M10.4 10.2a2.2 2.2 0 1 0 0 3.6" />
              <path d="M16.4 10.2a2.2 2.2 0 1 0 0 3.6" />
            </svg>
            <span class="cc-indicator" />
          </button>

          <!-- 3. 统一齿轮设置（一级融合面板：倍速 + 步长 + 悬停预览 + 加入多屏） -->
          <button
            class="ico-btn gear-btn"
            :class="{ on: state.settingsOpen }"
            type="button"
            :title="`播放设置（当前 ${state.rate || '1×'} · 倍速 / 步长 / 多屏同播）`"
            @click="send('settings')"
          >
            <svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <circle cx="12" cy="12" r="3" />
              <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.08a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.08a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
            </svg>
          </button>

          <!-- 4. 一键无损 PNG 截图 -->
          <button
            class="ico-btn"
            :class="{ flash: shutterFlash }"
            type="button"
            title="一键高清 PNG 截图"
            @click="triggerCapture"
          >
            <svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z" />
              <circle cx="12" cy="13" r="4" />
            </svg>
          </button>

          <!-- 4.5. 置顶迷你画中画小窗（Frame Player / IINA Mini Player） -->
          <button
            class="ico-btn"
            :class="{ on: state.miniActive }"
            type="button"
            :title="state.miniActive ? '退出迷你置顶小窗' : '切换置顶迷你小窗（Mini Player）'"
            @click="send('mini-toggle')"
          >
            <svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <rect x="2.5" y="4.5" width="19" height="15" rx="2.5" />
              <rect x="11.5" y="11" width="7.5" height="5.5" rx="1.2" fill="currentColor" stroke="none" />
            </svg>
          </button>

          <span class="v-div" aria-hidden="true" />

          <!-- 5. 关闭播放返回海报墙 -->
          <button
            class="ico-btn close-btn"
            type="button"
            title="退出播放返回海报墙（Esc）"
            @click="send('close')"
          >
            <svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.95" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M18 6L6 18M6 6l12 12" />
            </svg>
          </button>
        </div>
      </div>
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
  font-family: 'Microsoft YaHei', 'PingFang SC', system-ui, -apple-system, sans-serif;
  color: #f3f5f9;
  user-select: none;
}

.bar-stage {
  box-sizing: border-box;
  width: 100vw;
  height: 100vh;
  display: flex;
  flex-direction: column;
  justify-content: flex-end;
  padding: 0 18px 10px;
  background: linear-gradient(
    to top,
    rgba(0, 0, 0, 0.52) 0%,
    rgba(0, 0, 0, 0.14) 52%,
    rgba(0, 0, 0, 0) 100%
  );
  opacity: 1;
  transform: translateY(0);
  transition: opacity 0.22s ease, transform 0.24s cubic-bezier(0.22, 1, 0.36, 1);
}

.bar-stage.out {
  opacity: 0;
  transform: translateY(6px);
}

/* 悬浮圆角毛玻璃控制岛 */
.osc-pill {
  position: relative;
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 6px 12px 7px;
  border-radius: 16px;
  background: rgba(14, 16, 22, 0.74);
  backdrop-filter: blur(22px) saturate(160%);
  -webkit-backdrop-filter: blur(22px) saturate(160%);
  border: 1px solid rgba(255, 255, 255, 0.14);
  box-shadow:
    0 12px 34px rgba(0, 0, 0, 0.48),
    inset 0 1px 0 rgba(255, 255, 255, 0.08);
}

/* 交互进度条：悬停从 3px 优雅增粗到 6px + 徕卡红滑块圆点 */
.timeline {
  position: relative;
  height: 14px;
  margin: 0 2px;
  cursor: pointer;
  display: flex;
  align-items: center;
}

.timeline-track {
  position: relative;
  width: 100%;
  height: 3px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.22);
  transition: height 0.14s cubic-bezier(0.22, 1, 0.36, 1);
}

.timeline:hover .timeline-track,
.timeline.dragging .timeline-track {
  height: 6px;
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
  background: linear-gradient(90deg, #ef4444 0%, #f97316 100%);
}

.timeline-hover {
  background: rgba(255, 255, 255, 0.38);
}

.timeline-thumb {
  position: absolute;
  top: 50%;
  width: 12px;
  height: 12px;
  border-radius: 50%;
  background: #ef4444;
  border: 2px solid #fff;
  box-shadow: 0 0 10px rgba(239, 68, 68, 0.7);
  transform: translate(-50%, -50%) scale(0);
  transition: transform 0.16s cubic-bezier(0.34, 1.56, 0.64, 1);
  pointer-events: none;
  z-index: 4;
}

.timeline:hover .timeline-thumb,
.timeline.dragging .timeline-thumb {
  transform: translate(-50%, -50%) scale(1);
}

.timeline-tip {
  position: absolute;
  bottom: 18px;
  transform: translateX(-50%);
  padding: 4px 8px;
  border-radius: 8px;
  background: rgba(10, 12, 18, 0.92);
  border: 1px solid rgba(255, 255, 255, 0.16);
  box-shadow: 0 8px 22px rgba(0, 0, 0, 0.55);
  color: #fff;
  font-size: 11px;
  font-weight: 600;
  font-family: ui-monospace, Consolas, monospace;
  pointer-events: none;
  display: none;
  flex-direction: column;
  align-items: center;
  gap: 3px;
  white-space: nowrap;
  z-index: 8;
}

.timeline:hover .timeline-tip,
.timeline.dragging .timeline-tip {
  display: flex;
}

.timeline-sprite {
  border-radius: 5px;
  background-repeat: no-repeat;
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.5);
}

.timeline-bm {
  position: absolute;
  top: 50%;
  width: 6px;
  height: 11px;
  padding: 0;
  border: none;
  border-radius: 2px;
  background: #fbbf24;
  transform: translate(-50%, -50%);
  cursor: pointer;
  z-index: 3;
  transition: transform 0.15s ease, background 0.15s ease;
}

.timeline-bm:hover {
  transform: translate(-50%, -50%) scale(1.35);
  background: #fde047;
}

.timeline-energy-svg {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 10px;
  width: 100%;
  height: 15px;
  pointer-events: none;
  opacity: 0.42;
  transition: opacity 0.2s ease;
}

.timeline:hover .timeline-energy-svg,
.timeline.dragging .timeline-energy-svg {
  opacity: 0.9;
}

.timeline-peak {
  position: absolute;
  bottom: 11px;
  transform: translateX(-50%);
  border: none;
  background: transparent;
  padding: 0;
  font-size: 11px;
  line-height: 1;
  cursor: pointer;
  opacity: 0.76;
  transition: transform 0.15s ease, opacity 0.15s ease;
  z-index: 5;
}

.timeline-peak:hover {
  opacity: 1;
  transform: translateX(-50%) scale(1.3);
}

/* 控制行 */
.row {
  display: flex;
  align-items: center;
  gap: 4px;
  min-height: 36px;
}

.right-group {
  display: flex;
  align-items: center;
  gap: 3px;
  flex: none;
}

.ico-btn {
  position: relative;
  flex: none;
  width: 34px;
  height: 34px;
  padding: 0;
  border: none;
  border-radius: 10px;
  background: transparent;
  color: rgba(243, 245, 249, 0.88);
  display: grid;
  place-items: center;
  cursor: pointer;
  transition:
    background 0.16s ease,
    color 0.16s ease,
    transform 0.16s cubic-bezier(0.34, 1.56, 0.64, 1);
}

.ico-btn:hover {
  background: rgba(255, 255, 255, 0.14);
  color: #ffffff;
}

.ico-btn:active {
  transform: scale(0.9);
}

.ico-btn.on {
  background: rgba(255, 255, 255, 0.2);
  color: #ffffff;
}

/* 主播放按钮：圆润对比胶囊 */
.play-btn {
  width: 36px;
  height: 36px;
  border-radius: 50%;
  background: rgba(255, 255, 255, 0.16);
  color: #ffffff;
}

.play-btn:hover {
  background: #ffffff;
  color: #111318;
  transform: scale(1.06);
}

.play-btn:active {
  transform: scale(0.93);
}

/* 快退/快进带步长微标 + 弹性轻扭 */
.seek-btn .seek-num {
  position: absolute;
  font-size: 7.5px;
  font-weight: 800;
  font-family: ui-monospace, Consolas, monospace;
  letter-spacing: -0.3px;
  line-height: 1;
  top: 52%;
  left: 50%;
  transform: translate(-50%, -44%);
  pointer-events: none;
}

.seek-btn.nudge-back svg {
  transform: rotate(-28deg);
  transition: transform 0.22s cubic-bezier(0.34, 1.56, 0.64, 1);
}

.seek-btn.nudge-fwd svg {
  transform: rotate(28deg);
  transition: transform 0.22s cubic-bezier(0.34, 1.56, 0.64, 1);
}

/* CC 字幕按钮 + 底部徕卡红激活指示条 */
.cc-indicator {
  position: absolute;
  bottom: 3px;
  left: 50%;
  width: 14px;
  height: 2.5px;
  border-radius: 999px;
  background: #ef4444;
  box-shadow: 0 0 8px rgba(239, 68, 68, 0.85);
  transform: translateX(-50%) scaleX(0);
  opacity: 0;
  transition: transform 0.2s cubic-bezier(0.34, 1.56, 0.64, 1), opacity 0.2s ease;
}

.cc-btn.on .cc-indicator {
  transform: translateX(-50%) scaleX(1);
  opacity: 1;
}

/* 齿轮设置旋转微动效 */
.gear-btn svg {
  transition: transform 0.34s cubic-bezier(0.34, 1.56, 0.64, 1);
}

.gear-btn:hover svg,
.gear-btn.on svg {
  transform: rotate(45deg);
}

/* 截图快门闪光反馈 */
.ico-btn.flash {
  background: rgba(255, 255, 255, 0.92);
  color: #111318;
  transform: scale(1.12);
}

.close-btn:hover {
  background: rgba(239, 68, 68, 0.26);
  color: #fecaca;
}

.v-div {
  width: 1px;
  height: 16px;
  margin: 0 3px;
  background: rgba(255, 255, 255, 0.16);
}

.vol {
  display: flex;
  align-items: center;
  width: 34px;
  overflow: hidden;
  transition: width 0.2s cubic-bezier(0.22, 1, 0.36, 1);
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
  background: rgba(255, 255, 255, 0.32);
  border-radius: 999px;
  cursor: pointer;
  opacity: 0;
  transition: opacity 0.16s ease;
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
  background: #ffffff;
  box-shadow: 0 1px 5px rgba(0, 0, 0, 0.45);
}

.time {
  flex: none;
  margin-left: 6px;
  font-family: ui-monospace, Consolas, monospace;
  font-size: 12px;
  font-weight: 500;
  letter-spacing: -0.2px;
  color: rgba(243, 245, 249, 0.92);
}

.sep {
  flex: none;
  margin: 0 6px;
  color: rgba(255, 255, 255, 0.32);
  font-size: 12px;
}

.title {
  flex: 0 1 240px;
  min-width: 0;
  font-size: 12.5px;
  font-weight: 500;
  color: rgba(255, 255, 255, 0.78);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.rate-pill {
  flex: none;
  margin-left: 8px;
  height: 21px;
  padding: 0 7px;
  border-radius: 999px;
  border: 1px solid rgba(239, 68, 68, 0.45);
  background: rgba(239, 68, 68, 0.18);
  color: #fecaca;
  font-size: 11px;
  font-weight: 700;
  font-family: ui-monospace, Consolas, monospace;
  cursor: pointer;
  transition: background 0.15s ease, transform 0.15s ease;
}

.rate-pill:hover {
  background: rgba(239, 68, 68, 0.34);
  transform: scale(1.05);
}

.spacer {
  flex: 1;
  min-width: 12px;
}

.timeline-chapter {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 2px;
  background: rgba(255, 255, 255, 0.72);
  transform: translateX(-50%);
  pointer-events: none;
  z-index: 2;
}

.timeline-ch-lbl {
  font-family: 'Microsoft YaHei', 'PingFang SC', system-ui, sans-serif;
  font-size: 10.5px;
  color: #fde68a;
  max-width: 180px;
  overflow: hidden;
  text-overflow: ellipsis;
}

.skip-intro-pill {
  align-self: flex-end;
  margin-bottom: 6px;
  height: 28px;
  padding: 0 13px;
  border-radius: 999px;
  border: 1px solid rgba(255, 255, 255, 0.24);
  background: rgba(14, 16, 22, 0.84);
  backdrop-filter: blur(16px);
  color: #ffffff;
  font-size: 12px;
  font-weight: 700;
  cursor: pointer;
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.45);
  transition: transform 0.16s cubic-bezier(0.34, 1.56, 0.64, 1), background 0.16s ease;
}
.skip-intro-pill:hover {
  background: #ef4444;
  border-color: #ef4444;
  transform: translateY(-1px) scale(1.03);
}
</style>
