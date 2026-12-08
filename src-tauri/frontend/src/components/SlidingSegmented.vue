<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';

export interface SegmentOption {
  value: string;
  label: string;
  icon?: string;
  title?: string;
}

const props = withDefaults(
  defineProps<{
    modelValue: string;
    options: SegmentOption[];
    size?: 'sm' | 'md';
    block?: boolean;
  }>(),
  {
    size: 'md',
    block: false,
  },
);

const emit = defineEmits<{
  'update:modelValue': [value: string];
  select: [value: string, event: MouseEvent];
}>();

const wrapRef = ref<HTMLElement | null>(null);
const itemRefs = ref<HTMLElement[]>([]);
const thumbX = ref(0);
const thumbW = ref(0);
const ready = ref(false);
let ro: ResizeObserver | null = null;

function measure() {
  const idx = props.options.findIndex((o) => o.value === props.modelValue);
  const el = idx >= 0 ? itemRefs.value[idx] : null;
  if (!el) return;
  thumbX.value = el.offsetLeft;
  thumbW.value = el.offsetWidth;
  ready.value = true;
}

function setItemRef(el: unknown, idx: number) {
  if (el instanceof HTMLElement) {
    itemRefs.value[idx] = el;
  }
}

function onPick(opt: SegmentOption, ev: MouseEvent) {
  emit('update:modelValue', opt.value);
  emit('select', opt.value, ev);
}

watch(
  () => [props.modelValue, props.options.length],
  () => {
    void nextTick(measure);
  },
  { flush: 'post' },
);

onMounted(() => {
  void nextTick(measure);
  if (typeof ResizeObserver !== 'undefined' && wrapRef.value) {
    ro = new ResizeObserver(() => measure());
    ro.observe(wrapRef.value);
  }
});

onBeforeUnmount(() => {
  ro?.disconnect();
});
</script>

<template>
  <div
    ref="wrapRef"
    class="sseg"
    :class="[`sseg-${size}`, { 'sseg-block': block }]"
    role="tablist"
  >
    <span
      v-if="ready && thumbW > 0"
      class="sseg-thumb"
      :style="{
        width: `${thumbW}px`,
        transform: `translate3d(${thumbX}px, 0, 0)`,
      }"
      aria-hidden="true"
    />
    <button
      v-for="(opt, idx) in options"
      :key="opt.value"
      :ref="(el) => setItemRef(el, idx)"
      type="button"
      role="tab"
      :aria-selected="opt.value === modelValue"
      :title="opt.title || opt.label"
      class="sseg-btn"
      :class="{ active: opt.value === modelValue }"
      @click="onPick(opt, $event)"
    >
      <span v-if="opt.icon" class="sseg-ico">{{ opt.icon }}</span>
      <span>{{ opt.label }}</span>
    </button>
  </div>
</template>

<style scoped>
.sseg {
  position: relative;
  display: inline-flex;
  align-items: center;
  padding: 3px;
  border-radius: 11px;
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
  user-select: none;
  gap: 2px;
}
.sseg-block {
  display: flex;
  width: 100%;
}
.sseg-block .sseg-btn {
  flex: 1;
}
.sseg-thumb {
  position: absolute;
  top: 3px;
  bottom: 3px;
  left: 0;
  border-radius: 8px;
  background: var(--bg-pill-thumb);
  box-shadow: var(--cinema-shadow-thumb);
  transition:
    transform 0.34s var(--cinema-spring),
    width 0.32s var(--cinema-spring),
    background-color 0.2s ease;
  pointer-events: none;
  z-index: 0;
}
.sseg-btn {
  position: relative;
  z-index: 1;
  border: none;
  background: transparent;
  color: var(--txt-dim);
  font-weight: 500;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  white-space: nowrap;
  border-radius: 8px;
  transition: color 0.18s ease, transform 0.14s var(--cinema-spring);
}
.sseg-btn:hover {
  color: var(--txt);
}
.sseg-btn:active {
  transform: scale(0.95);
}
.sseg-btn.active {
  color: var(--txt);
  font-weight: 600;
}
.sseg-sm {
  border-radius: 10px;
}
.sseg-sm .sseg-btn {
  height: 26px;
  padding: 0 10px;
  font-size: 12px;
}
.sseg-md .sseg-btn {
  height: 30px;
  padding: 0 13px;
  font-size: 13px;
}
.sseg-ico {
  font-size: 13px;
  line-height: 1;
}
</style>
