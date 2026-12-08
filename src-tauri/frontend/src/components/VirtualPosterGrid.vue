<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useVirtualizer } from '@tanstack/vue-virtual';
import type { ItemView, PosterSize } from '@/api/cinema';
import PosterCard from './PosterCard.vue';

const props = defineProps<{
  items: ItemView[];
  total: number;
  size: PosterSize;
  coverGen: number;
  retryTick: number;
  selectMode: boolean;
  selectedSet: Set<string>;
  scrollContainerId?: string;
}>();

const emit = defineEmits<{
  cardClick: [item: ItemView];
  cardHoverStart: [item: ItemView, el: HTMLElement];
  cardHoverLeave: [];
  toggleSelect: [itemId: string];
  posterLoaded: [itemId: string];
}>();

const hostRef = ref<HTMLElement | null>(null);
const containerWidth = ref(1120);
let resizeObserver: ResizeObserver | null = null;

const MIN_CARD_WIDTH: Record<PosterSize, number> = {
  large: 280,
  mid: 218,
  small: 162,
};

const GAP_PX = 18;
const META_HEIGHT_PX = 72;

const columns = computed(() => {
  const minW = MIN_CARD_WIDTH[props.size] || 218;
  return Math.max(2, Math.floor((containerWidth.value + GAP_PX) / (minW + GAP_PX)));
});

const cardWidth = computed(() => {
  const cols = columns.value;
  return Math.max(120, (containerWidth.value - GAP_PX * (cols - 1)) / cols);
});

const estimatedRowHeight = computed(() => {
  const posterH = cardWidth.value * (10 / 16);
  return Math.round(posterH + META_HEIGHT_PX + GAP_PX);
});

const rowCount = computed(() => Math.ceil(props.items.length / columns.value));

const scrollElementGetter = () => {
  if (props.scrollContainerId) {
    const el = document.getElementById(props.scrollContainerId);
    if (el) return el;
  }
  return hostRef.value?.parentElement ?? null;
};

const rowVirtualizerOptions = computed(() => ({
  count: rowCount.value,
  getScrollElement: scrollElementGetter,
  estimateSize: () => estimatedRowHeight.value,
  overscan: 4,
}));

const rowVirtualizer = useVirtualizer(rowVirtualizerOptions);

const virtualRows = computed(() => rowVirtualizer.value.getVirtualItems());
const totalHeight = computed(() => rowVirtualizer.value.getTotalSize());

function itemsForRow(rowIndex: number): ItemView[] {
  const start = rowIndex * columns.value;
  return props.items.slice(start, start + columns.value);
}

watch([columns, () => props.size], () => {
  rowVirtualizer.value.measure();
});

onMounted(() => {
  const measureTarget = hostRef.value?.parentElement ?? hostRef.value;
  if (measureTarget) {
    const updateWidth = () => {
      // 播放中 #wall 被设为 display:none（clientWidth === 0），此时冻结列数与滚动位置，
      // 避免退出播放后强制变更列数并触发全屏卡片重挂载闪烁。
      if (measureTarget.clientWidth <= 0) return;
      const style = window.getComputedStyle(measureTarget);
      const padX = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
      const next = Math.max(320, measureTarget.clientWidth - padX);
      if (Math.abs(next - containerWidth.value) > 2) {
        containerWidth.value = next;
      }
    };
    updateWidth();
    resizeObserver = new ResizeObserver(updateWidth);
    resizeObserver.observe(measureTarget);
  }
});

onBeforeUnmount(() => {
  resizeObserver?.disconnect();
  resizeObserver = null;
});
</script>

<template>
  <div ref="hostRef" class="vwall-root">
    <div
      v-if="items.length > 0"
      :style="{ height: `${totalHeight}px`, width: '100%', position: 'relative' }"
    >
      <div
        v-for="vRow in virtualRows"
        :key="String(vRow.key)"
        class="vwall-row"
        :style="{
          transform: `translateY(${vRow.start}px)`,
          gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))`,
        }"
      >
        <PosterCard
          v-for="item in itemsForRow(vRow.index)"
          :key="item.id"
          :item="item"
          :cover-gen="coverGen"
          :retry-tick="retryTick"
          :select-mode="selectMode"
          :selected="selectedSet.has(item.id)"
          @click="(it) => emit('cardClick', it)"
          @hover-start="(it, el) => emit('cardHoverStart', it, el)"
          @hover-leave="emit('cardHoverLeave')"
          @toggle-select="(id) => emit('toggleSelect', id)"
          @poster-loaded="(id) => emit('posterLoaded', id)"
        />
      </div>
    </div>

    <div v-if="items.length > 0" class="vwall-footer-pill">
      Vue 3 虚拟海报墙 · 共 {{ total || items.length }} 部（当前仅渲染可见行，60fps 零卡顿）
    </div>
  </div>
</template>
