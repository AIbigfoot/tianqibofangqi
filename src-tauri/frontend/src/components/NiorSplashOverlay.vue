<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from 'vue';
import NiorLogo from '@/components/NiorLogo.vue';
import { resolvedTheme } from '@/composables/useTheme';

const props = withDefaults(
  defineProps<{
    visible: boolean;
    /** 首屏片库数据与封面是否已就绪（满足后才允许谢幕，避免露出空框架） */
    contentReady?: boolean;
  }>(),
  {
    contentReady: true,
  },
);

const emit = defineEmits<{
  done: [];
}>();

const leaving = ref(false);
const minElapsed = ref(false);
const renderKey = ref(1);

let tMin: ReturnType<typeof setTimeout> | null = null;
let tCap: ReturnType<typeof setTimeout> | null = null;
let tDone: ReturnType<typeof setTimeout> | null = null;

function clearTimers() {
  if (tMin) clearTimeout(tMin);
  if (tCap) clearTimeout(tCap);
  if (tDone) clearTimeout(tDone);
  tMin = null;
  tCap = null;
  tDone = null;
}

function removeBootCurtain() {
  const el = document.getElementById('nior-boot-curtain');
  if (el) {
    el.style.opacity = '0';
    el.style.pointerEvents = 'none';
    setTimeout(() => el.remove(), 120);
  }
}

function triggerExit() {
  if (leaving.value) return;
  leaving.value = true;
  if (tCap) {
    clearTimeout(tCap);
    tCap = null;
  }
  tDone = setTimeout(() => {
    emit('done');
  }, 520);
}

function tryExitIfReady() {
  if (props.visible && minElapsed.value && props.contentReady) {
    triggerExit();
  }
}

function startSequence() {
  clearTimers();
  leaving.value = false;
  minElapsed.value = false;
  renderKey.value += 1;

  // Vue 开屏层挂载完成后平滑接管 0ms 预渲染幕布，全程零闪烁
  requestAnimationFrame(() => removeBootCurtain());

  const reduceMotion =
    typeof window !== 'undefined' &&
    window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
  if (reduceMotion) {
    removeBootCurtain();
    emit('done');
    return;
  }

  // 最短保证 2.05 秒完整电影级「光束启幕」动效时长
  tMin = setTimeout(() => {
    minElapsed.value = true;
    tryExitIfReady();
  }, 2050);

  // 保底最大等待 4.6 秒，极端慢盘也不卡死开屏
  tCap = setTimeout(() => {
    triggerExit();
  }, 4600);
}

watch(
  () => props.visible,
  (show) => {
    if (show) {
      startSequence();
    } else {
      clearTimers();
      removeBootCurtain();
    }
  },
  { immediate: true },
);

watch(
  () => props.contentReady,
  () => {
    tryExitIfReady();
  },
);

onBeforeUnmount(() => {
  clearTimers();
});
</script>

<template>
  <div
    v-if="visible"
    :key="renderKey"
    class="nior-splash"
    :class="[resolvedTheme, { leaving }]"
    aria-hidden="true"
  >
    <!-- 方案 A · 光束启幕（Prism Reveal 2.0）：从容舒展的 2.05s 银幕光缝拉开 -->
    <div class="nior-prism-slit" />
    <div class="nior-prism-halo" />

    <div class="nior-splash-center">
      <div class="nior-splash-tile">
        <NiorLogo :size="76" :badge="true" :animated="true" />
        <div class="nior-tile-sheen" />
      </div>
      <div class="nior-splash-wordmark">NIOR</div>
      <div class="nior-splash-sub">PRIVATE CINEMA</div>
      <div class="nior-splash-bar">
        <div class="nior-splash-bar-fill" :class="{ ready: contentReady }" />
      </div>
    </div>
  </div>
</template>

<style scoped>
.nior-splash {
  position: fixed;
  inset: 0;
  z-index: 12000;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  transition:
    opacity 0.52s cubic-bezier(0.22, 1, 0.36, 1),
    transform 0.52s cubic-bezier(0.22, 1, 0.36, 1),
    filter 0.52s cubic-bezier(0.22, 1, 0.36, 1);
}
.nior-splash.light {
  background: radial-gradient(circle at 50% 42%, #ffffff 0%, #f1f2f6 76%);
  --slit-color: rgba(29, 29, 31, 0.42);
  --halo-color: rgba(239, 68, 68, 0.14);
  --word-color: #1d1d1f;
  --sub-color: rgba(29, 29, 31, 0.48);
  --bar-track: rgba(15, 23, 42, 0.08);
  --tile-shadow: 0 28px 68px rgba(15, 23, 42, 0.14), 0 4px 16px rgba(15, 23, 42, 0.06);
}
.nior-splash.dark {
  background: radial-gradient(circle at 50% 42%, #171b27 0%, #0b0c10 74%);
  --slit-color: rgba(239, 68, 68, 0.8);
  --halo-color: rgba(239, 68, 68, 0.24);
  --word-color: #f8fafc;
  --sub-color: rgba(248, 250, 252, 0.46);
  --bar-track: rgba(255, 255, 255, 0.1);
  --tile-shadow: 0 32px 76px rgba(0, 0, 0, 0.72), 0 0 48px rgba(239, 68, 68, 0.16);
}
.nior-splash.leaving {
  opacity: 0;
  transform: scale(1.035);
  filter: blur(4px);
  pointer-events: none;
}

.nior-prism-slit {
  position: absolute;
  width: 3px;
  height: 260px;
  border-radius: 999px;
  background: var(--slit-color);
  filter: blur(2px);
  animation: prismCurtain 1.35s cubic-bezier(0.22, 1, 0.36, 1) forwards;
}

.nior-prism-halo {
  position: absolute;
  width: 320px;
  height: 320px;
  border-radius: 50%;
  background: radial-gradient(circle, var(--halo-color) 0%, transparent 68%);
  animation: haloBloom 1.2s cubic-bezier(0.22, 1, 0.36, 1) 0.55s both;
}

.nior-splash-center {
  position: relative;
  display: flex;
  flex-direction: column;
  align-items: center;
}

.nior-splash-tile {
  position: relative;
  width: 102px;
  height: 102px;
  border-radius: 28px;
  display: grid;
  place-items: center;
  background: rgba(17, 19, 24, 0.96);
  border: 1px solid rgba(255, 255, 255, 0.14);
  box-shadow: var(--tile-shadow);
  overflow: hidden;
  animation: tileSpring 0.9s cubic-bezier(0.32, 1.25, 0.48, 1) 0.18s both;
}

.nior-tile-sheen {
  position: absolute;
  inset: 0 auto 0 0;
  width: 48px;
  background: linear-gradient(90deg, transparent, rgba(255, 255, 255, 0.4), transparent);
  animation: sheenGlide 0.95s ease-out 0.72s both;
}

.nior-splash-wordmark {
  margin-top: 24px;
  font-size: 24px;
  font-weight: 800;
  color: var(--word-color);
  animation: wordSettle 0.88s cubic-bezier(0.22, 1, 0.36, 1) 0.52s both;
}

.nior-splash-sub {
  margin-top: 6px;
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.36em;
  color: var(--sub-color);
  animation: subFade 0.7s ease 0.72s both;
}

.nior-splash-bar {
  margin-top: 22px;
  width: 96px;
  height: 2.5px;
  border-radius: 999px;
  background: var(--bar-track);
  overflow: hidden;
  animation: subFade 0.6s ease 0.85s both;
}
.nior-splash-bar-fill {
  height: 100%;
  width: 58%;
  border-radius: 999px;
  background: linear-gradient(90deg, #ef4444, #0071e3);
  transition: width 0.55s cubic-bezier(0.22, 1, 0.36, 1);
  animation: barProgress 1.6s cubic-bezier(0.22, 1, 0.36, 1) 0.7s both;
}
.nior-splash-bar-fill.ready {
  width: 100%;
}

@keyframes prismCurtain {
  0% {
    transform: scaleY(0);
    opacity: 0;
  }
  32% {
    transform: scaleY(1);
    opacity: 1;
  }
  72% {
    transform: scaleY(1.12) scaleX(48);
    opacity: 0.14;
  }
  100% {
    transform: scaleY(1.24) scaleX(104);
    opacity: 0;
  }
}

@keyframes haloBloom {
  0% {
    opacity: 0;
    transform: scale(0.5);
  }
  65% {
    opacity: 1;
    transform: scale(1.08);
  }
  100% {
    opacity: 0.76;
    transform: scale(1);
  }
}

@keyframes tileSpring {
  0% {
    opacity: 0;
    transform: scale(0.74) translateY(16px);
    filter: blur(8px);
  }
  65% {
    opacity: 1;
    transform: scale(1.03) translateY(0);
    filter: blur(0);
  }
  100% {
    opacity: 1;
    transform: scale(1) translateY(0);
    filter: blur(0);
  }
}

@keyframes sheenGlide {
  0% {
    transform: translateX(-140%) skewX(-24deg);
    opacity: 0;
  }
  30% {
    opacity: 0.9;
  }
  100% {
    transform: translateX(340%) skewX(-24deg);
    opacity: 0;
  }
}

@keyframes wordSettle {
  0% {
    opacity: 0;
    letter-spacing: 0.72em;
    transform: translateY(8px);
  }
  100% {
    opacity: 1;
    letter-spacing: 0.3em;
    transform: translateY(0);
  }
}

@keyframes subFade {
  0% {
    opacity: 0;
    transform: translateY(5px);
  }
  100% {
    opacity: 1;
    transform: translateY(0);
  }
}

@keyframes barProgress {
  0% {
    transform: translateX(-100%);
  }
  100% {
    transform: translateX(0);
  }
}
</style>
