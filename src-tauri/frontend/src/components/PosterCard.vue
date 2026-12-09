<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue';
import { assetUrl, formatDuration, hueOf, type ItemView } from '@/api/cinema';

const props = defineProps<{
  item: ItemView;
  coverGen: number;
  retryTick: number;
  selectMode: boolean;
  selected: boolean;
}>();

const emit = defineEmits<{
  click: [item: ItemView];
  hoverStart: [item: ItemView, el: HTMLElement];
  hoverLeave: [];
  toggleSelect: [itemId: string];
  posterLoaded: [itemId: string];
}>();

const cardRef = ref<HTMLElement | null>(null);
const imgRef = ref<HTMLImageElement | null>(null);
const imgHidden = ref(false);
const retriedVersion = ref<number | null>(null);

function syncCachedImgState() {
  const el = imgRef.value;
  if (el && el.complete && el.naturalWidth > 0) {
    imgHidden.value = false;
    emit('posterLoaded', props.item.id);
  }
}

const hue = computed(() => hueOf(props.item.id));

const placeholderBg = computed(
  () =>
    `linear-gradient(155deg, hsl(${hue.value}, 42%, 28%), hsl(${(hue.value + 44) % 360}, 38%, 12%))`,
);

const posterSrc = computed(() => {
  if (!props.item.hasPoster) return '';
  const bust = retriedVersion.value ?? props.coverGen;
  return assetUrl('thumb', props.item.id, bust);
});

const durationLabel = computed(() => formatDuration(props.item.durationMs));

const downloadLabel = computed(() => {
  switch (props.item.downloadState) {
    case 'downloaded':
      return '已下载';
    case 'downloading':
      return '下载中';
    case 'online':
      return '在线';
    default:
      return '';
  }
});

watch(
  () => [props.item.id, props.coverGen],
  () => {
    retriedVersion.value = null;
    imgHidden.value = false;
    void nextTick(syncCachedImgState);
  },
);

onMounted(() => {
  syncCachedImgState();
});

watch(
  () => props.retryTick,
  (nextTickVal) => {
    if (imgHidden.value && props.item.hasPoster) {
      retriedVersion.value = nextTickVal;
      imgHidden.value = false;
    }
  },
);

function onImgLoad() {
  imgHidden.value = false;
  emit('posterLoaded', props.item.id);
}

function onImgError() {
  imgHidden.value = true;
}

function onCardClick() {
  if (props.selectMode) {
    emit('toggleSelect', props.item.id);
  } else {
    emit('click', props.item);
  }
}

function onMouseEnter() {
  if (!props.selectMode && cardRef.value) {
    emit('hoverStart', props.item, cardRef.value);
  }
}

function onMouseLeave() {
  emit('hoverLeave');
}
</script>

<template>
  <article
    ref="cardRef"
    class="vwall-card"
    :class="{ selected, missing: item.missing }"
    :data-id="item.id"
    @click="onCardClick"
    @mouseenter="onMouseEnter"
    @mouseleave="onMouseLeave"
  >
    <div class="vwall-poster" :style="{ background: placeholderBg }">
      <img
        v-if="item.hasPoster && !imgHidden"
        ref="imgRef"
        :src="posterSrc"
        :alt="item.title"
        loading="lazy"
        decoding="async"
        @load="onImgLoad"
        @error="onImgError"
      />

      <span v-if="selectMode" class="vwall-check" aria-hidden="true">
        {{ selected ? '✓' : '' }}
      </span>

      <span
        v-else-if="downloadLabel"
        class="vwall-badge dl"
        :class="item.downloadState || ''"
      >
        {{ downloadLabel }}
      </span>

      <span v-if="item.watched" class="vwall-badge watched">已看</span>
      <span v-if="item.episodeNote" class="vwall-badge ep">{{ item.episodeNote }}</span>
      <span v-if="durationLabel" class="vwall-badge dur">{{ durationLabel }}</span>

      <div v-if="item.resumePercent && item.resumePercent > 0" class="vwall-progress">
        <div
          class="vwall-progress-fill"
          :style="{ width: `${Math.min(100, item.resumePercent)}%` }"
        />
      </div>
    </div>

    <div class="vwall-meta">
      <div class="vwall-title" :title="item.title">{{ item.title }}</div>
      <div class="vwall-sub">
        <span v-if="item.missing">文件不可达</span>
        <span v-else-if="item.resumePercent">继续观看 {{ item.resumePercent }}%</span>
        <span v-else-if="item.watched">已观看</span>
        <span v-else>&nbsp;</span>
      </div>
    </div>
  </article>
</template>
