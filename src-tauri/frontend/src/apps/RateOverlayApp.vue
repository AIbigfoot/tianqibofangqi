<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue';
import { cinemaApi, tauriListen } from '@/api/cinema';

const MIN_RATE = 0.5;
const MAX_RATE = 8;
const PRESETS = [0.5, 0.75, 1, 1.25, 1.5, 2, 3, 4, 6, 8];

const rate = ref(1);
let throttleTimer: ReturnType<typeof setTimeout> | null = null;
let unlistenShow: (() => void) | null = null;

function roundRate(v: number): number {
  return Math.round(v * 100) / 100;
}

function formatRate(v: number): string {
  return `${Number(v.toFixed(2))}×`;
}

async function applyRate(next: number) {
  rate.value = roundRate(Math.min(MAX_RATE, Math.max(MIN_RATE, next)));
  try {
    const applied = await cinemaApi.setRate(rate.value);
    if (typeof applied === 'number' && Number.isFinite(applied)) {
      rate.value = roundRate(applied);
    }
  } catch {
    /* ignore */
  }
}

function onSliderInput(ev: Event) {
  const val = Number((ev.target as HTMLInputElement).value);
  rate.value = roundRate(val);
  if (throttleTimer) clearTimeout(throttleTimer);
  throttleTimer = setTimeout(() => {
    throttleTimer = null;
    void applyRate(val);
  }, 140);
}

function onSliderChange(ev: Event) {
  if (throttleTimer) {
    clearTimeout(throttleTimer);
    throttleTimer = null;
  }
  void applyRate(Number((ev.target as HTMLInputElement).value));
}

function close() {
  void cinemaApi.closeRateOverlay().catch(() => {});
}

const onKeyDown = (ev: KeyboardEvent) => {
  if (ev.key === 'Escape') close();
};

onMounted(async () => {
  document.addEventListener('keydown', onKeyDown);
  unlistenShow = await tauriListen<number>('rate-overlay-show', (val) => {
    const n = Number(val);
    if (Number.isFinite(n) && n > 0) rate.value = roundRate(n);
  });
  try {
    const cur = await cinemaApi.rateOverlayState();
    if (Number.isFinite(cur) && cur > 0) rate.value = roundRate(cur);
  } catch {
    /* ignore */
  }
});

onBeforeUnmount(() => {
  document.removeEventListener('keydown', onKeyDown);
  if (throttleTimer) clearTimeout(throttleTimer);
  unlistenShow?.();
});
</script>

<template>
  <div class="panel">
    <div class="head">
      <span class="title">播放倍速</span>
      <span class="value">{{ formatRate(rate) }}</span>
      <button class="close" type="button" title="收起" @click="close">×</button>
    </div>
    <div class="presets">
      <button
        v-for="p in PRESETS"
        :key="p"
        type="button"
        class="preset"
        :class="{ on: p === rate }"
        @click="applyRate(p)"
      >
        {{ formatRate(p) }}
      </button>
    </div>
    <input
      class="range"
      type="range"
      :min="MIN_RATE"
      :max="MAX_RATE"
      step="0.05"
      :value="rate"
      @input="onSliderInput"
      @change="onSliderChange"
    />
    <div class="note">拖动滑块可自由调节 0.5×–8×，倍率在本机记忆并在下次播放时自动应用</div>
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
.panel {
  box-sizing: border-box;
  width: 100vw;
  height: 100vh;
  padding: 14px 16px;
  border: 1px solid rgba(255, 255, 255, 0.14);
  border-radius: 14px;
  background: rgba(14, 18, 27, 0.84);
  backdrop-filter: blur(20px);
  box-shadow: 0 16px 40px rgba(0, 0, 0, 0.55);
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
.value {
  margin-left: auto;
  font-family: ui-monospace, Consolas, monospace;
  font-size: 13px;
  color: #6aa2ff;
}
.close {
  width: 22px;
  height: 22px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: #97a3b6;
  font-size: 16px;
  line-height: 1;
  cursor: pointer;
}
.close:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}
.presets {
  display: grid;
  grid-template-columns: repeat(5, 1fr);
  gap: 6px;
}
.preset {
  height: 28px;
  border: 1px solid rgba(255, 255, 255, 0.14);
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.06);
  color: #c3cad6;
  font-size: 12px;
  font-family: ui-monospace, Consolas, monospace;
  cursor: pointer;
  transition: border-color 0.15s ease, background 0.15s ease, color 0.15s ease;
}
.preset:hover {
  border-color: #6aa2ff;
  color: #fff;
}
.preset.on {
  border-color: #6aa2ff;
  color: #fff;
  background: rgba(106, 162, 255, 0.32);
}
.range {
  width: 100%;
  height: 4px;
  margin: 14px 0 8px;
  appearance: none;
  background: rgba(255, 255, 255, 0.18);
  border-radius: 999px;
  cursor: pointer;
}
.range::-webkit-slider-thumb {
  appearance: none;
  width: 13px;
  height: 13px;
  border-radius: 50%;
  background: #6aa2ff;
}
.note {
  font-size: 11px;
  line-height: 1.5;
  color: #8a94a6;
}
</style>
