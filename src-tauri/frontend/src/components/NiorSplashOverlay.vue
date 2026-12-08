<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from 'vue';
import NiorLogo from '@/components/NiorLogo.vue';
import { resolvedTheme } from '@/composables/useTheme';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  done: [];
}>();

const leaving = ref(false);
const renderKey = ref(1);
let tLeave: ReturnType<typeof setTimeout> | null = null;
let tDone: ReturnType<typeof setTimeout> | null = null;

function clearTimers() {
  if (tLeave) clearTimeout(tLeave);
  if (tDone) clearTimeout(tDone);
  tLeave = null;
  tDone = null;
}

function startSequence() {
  clearTimers();
  leaving.value = false;
  renderKey.value += 1;

  const reduceMotion =
    typeof window !== 'undefined' &&
    window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
  if (reduceMotion) {
    emit('done');
    return;
  }

  // 1.15s 完成光束启幕 + 红点点亮 + NIOR 字标落位，随后 360ms 丝滑淡出
  tLeave = setTimeout(() => {
    leaving.value = true;
  }, 1150);
  tDone = setTimeout(() => {
    emit('done');
  }, 1520);
}

watch(
  () => props.visible,
  (show) => {
    if (show) {
      startSequence();
    } else {
      clearTimers();
    }
  },
  { immediate: true },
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
    <!-- 方案 A · 光束启幕（Prism Reveal）：中央银幕光缝纵向绽开并向两侧推开幕布 -->
    <div class="nior-prism-slit" />
    <div class="nior-prism-halo" />

    <div class="nior-splash-center">
      <div class="nior-splash-tile">
        <NiorLogo :size="72" :badge="true" :animated="true" />
        <div class="nior-tile-sheen" />
      </div>
      <div class="nior-splash-wordmark">NIOR</div>
      <div class="nior-splash-sub">PRIVATE CINEMA</div>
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
    opacity 0.36s cubic-bezier(0.22, 1, 0.36, 1),
    transform 0.36s cubic-bezier(0.22, 1, 0.36, 1);
}
.nior-splash.light {
  background: radial-gradient(circle at 50% 42%, #ffffff 0%, #f2f3f7 76%);
  --slit-color: rgba(29, 29, 31, 0.45);
  --halo-color: rgba(239, 68, 68, 0.14);
  --word-color: #1d1d1f;
  --sub-color: rgba(29, 29, 31, 0.48);
  --tile-shadow: 0 24px 60px rgba(15, 23, 42, 0.14), 0 4px 14px rgba(15, 23, 42, 0.06);
}
.nior-splash.dark {
  background: radial-gradient(circle at 50% 42%, #181c28 0%, #0b0c10 74%);
  --slit-color: rgba(239, 68, 68, 0.78);
  --halo-color: rgba(239, 68, 68, 0.22);
  --word-color: #f8fafc;
  --sub-color: rgba(248, 250, 252, 0.46);
  --tile-shadow: 0 28px 72px rgba(0, 0, 0, 0.7), 0 0 42px rgba(239, 68, 68, 0.14);
}
.nior-splash.leaving {
  opacity: 0;
  transform: scale(1.03);
  pointer-events: none;
}

.nior-prism-slit {
  position: absolute;
  width: 3px;
  height: 220px;
  border-radius: 999px;
  background: var(--slit-color);
  filter: blur(2px);
  animation: prismCurtain 0.92s cubic-bezier(0.22, 1, 0.36, 1) forwards;
}

.nior-prism-halo {
  position: absolute;
  width: 280px;
  height: 280px;
  border-radius: 50%;
  background: radial-gradient(circle, var(--halo-color) 0%, transparent 68%);
  animation: haloBloom 0.9s cubic-bezier(0.22, 1, 0.36, 1) 0.42s both;
}

.nior-splash-center {
  position: relative;
  display: flex;
  flex-direction: column;
  align-items: center;
}

.nior-splash-tile {
  position: relative;
  width: 96px;
  height: 96px;
  border-radius: 26px;
  display: grid;
  place-items: center;
  background: rgba(17, 19, 24, 0.96);
  border: 1px solid rgba(255, 255, 255, 0.14);
  box-shadow: var(--tile-shadow);
  overflow: hidden;
  animation: tileSpring 0.72s cubic-bezier(0.32, 1.25, 0.48, 1) 0.12s both;
}

.nior-tile-sheen {
  position: absolute;
  inset: 0 auto 0 0;
  width: 44px;
  background: linear-gradient(90deg, transparent, rgba(255, 255, 255, 0.38), transparent);
  animation: sheenGlide 0.82s ease-out 0.48s both;
}

.nior-splash-wordmark {
  margin-top: 22px;
  font-size: 22px;
  font-weight: 800;
  color: var(--word-color);
  animation: wordSettle 0.72s cubic-bezier(0.22, 1, 0.36, 1) 0.34s both;
}

.nior-splash-sub {
  margin-top: 5px;
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.34em;
  color: var(--sub-color);
  animation: subFade 0.6s ease 0.48s both;
}

@keyframes prismCurtain {
  0% {
    transform: scaleY(0);
    opacity: 0;
  }
  30% {
    transform: scaleY(1);
    opacity: 1;
  }
  70% {
    transform: scaleY(1.1) scaleX(44);
    opacity: 0.12;
  }
  100% {
    transform: scaleY(1.2) scaleX(92);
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
    transform: scale(1.06);
  }
  100% {
    opacity: 0.72;
    transform: scale(1);
  }
}

@keyframes tileSpring {
  0% {
    opacity: 0;
    transform: scale(0.76) translateY(14px);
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
    transform: translateX(320%) skewX(-24deg);
    opacity: 0;
  }
}

@keyframes wordSettle {
  0% {
    opacity: 0;
    letter-spacing: 0.68em;
    transform: translateY(8px);
  }
  100% {
    opacity: 1;
    letter-spacing: 0.28em;
    transform: translateY(0);
  }
}

@keyframes subFade {
  0% {
    opacity: 0;
    transform: translateY(4px);
  }
  100% {
    opacity: 1;
    transform: translateY(0);
  }
}
</style>
