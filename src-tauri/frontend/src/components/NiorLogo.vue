<script setup lang="ts">
withDefaults(
  defineProps<{
    size?: number;
    badge?: boolean;
    animated?: boolean;
  }>(),
  {
    size: 28,
    badge: true,
    animated: false,
  },
);
</script>

<template>
  <svg
    :width="size"
    :height="size"
    viewBox="0 0 64 64"
    fill="none"
    class="nior-logo-svg"
    aria-label="Nior"
  >
    <template v-if="badge">
      <rect x="2" y="2" width="60" height="60" rx="15" fill="#111318" />
      <rect
        x="2.75"
        y="2.75"
        width="58.5"
        height="58.5"
        rx="14.25"
        stroke="rgba(255,255,255,0.12)"
        stroke-width="1.5"
      />
    </template>
    <path
      :class="{ 'nior-n-anim': animated }"
      d="M16 48V18C16 16.9 16.9 16 18 16H22.2L42 40.5V28H48V46C48 47.1 47.1 48 46 48H41.8L22 23.5V48H16Z"
      :fill="badge ? '#F8FAFC' : 'currentColor'"
    />
    <circle
      :class="{ 'nior-dot-anim': animated }"
      cx="45"
      cy="18.5"
      r="5"
      fill="#EF4444"
    />
  </svg>
</template>

<style scoped>
.nior-logo-svg {
  display: block;
  flex: none;
}
.nior-n-anim {
  transform-origin: 32px 32px;
  animation: niorNSpring 0.72s cubic-bezier(0.32, 1.25, 0.48, 1) 0.16s both;
}
.nior-dot-anim {
  transform-origin: 45px 18.5px;
  animation: niorDotGlow 0.54s cubic-bezier(0.34, 1.56, 0.64, 1) 0.5s both;
}
@keyframes niorNSpring {
  0% {
    opacity: 0;
    transform: scale(0.82) translateY(8px);
  }
  65% {
    opacity: 1;
    transform: scale(1.03) translateY(0);
  }
  100% {
    opacity: 1;
    transform: scale(1) translateY(0);
  }
}
@keyframes niorDotGlow {
  0% {
    opacity: 0;
    transform: scale(0);
    filter: drop-shadow(0 0 0 rgba(239, 68, 68, 0));
  }
  60% {
    opacity: 1;
    transform: scale(1.32);
    filter: drop-shadow(0 0 10px rgba(239, 68, 68, 0.9));
  }
  100% {
    opacity: 1;
    transform: scale(1);
    filter: drop-shadow(0 0 4px rgba(239, 68, 68, 0.45));
  }
}
</style>
