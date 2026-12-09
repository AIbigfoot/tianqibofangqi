<script setup lang="ts">
import { computed, ref } from 'vue';
import { assetUrl, cinemaApi, hueOf, type ItemView } from '@/api/cinema';

const props = defineProps<{
  items: ItemView[];
  coverGen: number;
}>();

const emit = defineEmits<{
  resume: [item: ItemView];
  detail: [item: ItemView];
  cleared: [itemId: string];
  toast: [msg: string];
}>();

const collapsed = ref(false);
const dismissed = ref<Set<string>>(new Set());

const resumingItems = computed(() => {
  const out: ItemView[] = [];
  const skip = dismissed.value;
  for (const it of props.items) {
    if (
      !skip.has(it.id) &&
      !it.watched &&
      it.resumePercent !== null &&
      it.resumePercent > 0 &&
      it.resumePercent < 96
    ) {
      out.push(it);
      if (out.length >= 12) break;
    }
  }
  return out;
});

function remainingText(item: ItemView): string {
  if (!item.durationMs || item.durationMs <= 0) {
    return `已看 ${item.resumePercent ?? 0}%`;
  }
  const remMin = Math.max(1, Math.round((item.durationMs - item.positionMs) / 60000));
  return remMin >= 60
    ? `剩 ${Math.floor(remMin / 60)}h ${remMin % 60}m`
    : `剩 ${remMin} 分钟`;
}

async function dismissItem(item: ItemView) {
  const next = new Set(dismissed.value);
  next.add(item.id);
  dismissed.value = next;
  try {
    await cinemaApi.clearItemProgress(item.id);
    emit('cleared', item.id);
    emit('toast', `已移出继续观看：${item.title}`);
  } catch (err) {
    emit('toast', String(err));
  }
}
</script>

<template>
  <section v-if="resumingItems.length" class="cw-wrap">
    <div class="cw-head">
      <div class="cw-title-row">
        <span class="cw-dot" aria-hidden="true" />
        <span class="cw-title">继续观看</span>
        <span class="cw-count">{{ resumingItems.length }}</span>
      </div>
      <button class="cw-toggle" type="button" @click="collapsed = !collapsed">
        {{ collapsed ? '展开' : '收起' }}
      </button>
    </div>

    <div v-if="!collapsed" class="cw-shelf">
      <div
        v-for="item in resumingItems"
        :key="item.id"
        class="cw-card"
        role="button"
        tabindex="0"
        :title="`点击立即续播：${item.title}`"
        @click="emit('resume', item)"
        @keydown.enter="emit('resume', item)"
      >
        <div class="cw-thumb" :style="{ '--hue': hueOf(item.id) }">
          <img
            v-if="item.hasPoster"
            :src="assetUrl('thumb', item.id, coverGen)"
            :alt="item.title"
          />
          <div class="cw-play-badge" aria-hidden="true">
            <svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor">
              <path d="M8 5.14v13.72a1 1 0 0 0 1.52.85l11.02-6.86a1 1 0 0 0 0-1.7L9.52 4.29A1 1 0 0 0 8 5.14z" />
            </svg>
          </div>

          <div class="cw-card-actions" @click.stop>
            <button
              class="cw-mini-act"
              type="button"
              title="查看影片详情"
              @click="emit('detail', item)"
            >
              ⓘ
            </button>
            <button
              class="cw-mini-act"
              type="button"
              title="清除进度并移出继续观看"
              @click="dismissItem(item)"
            >
              ✕
            </button>
          </div>

          <span class="cw-rem">{{ remainingText(item) }}</span>
          <div class="cw-prog">
            <div class="cw-prog-fill" :style="{ width: `${item.resumePercent ?? 0}%` }" />
          </div>
        </div>

        <div class="cw-meta">
          <div class="cw-name">{{ item.title }}</div>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
.cw-wrap {
  margin-bottom: 18px;
}

.cw-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 10px;
}
.cw-title-row {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}
.cw-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: #ef4444;
  box-shadow: 0 0 8px rgba(239, 68, 68, 0.55);
}
.cw-title {
  font-size: 13.5px;
  font-weight: 700;
  color: var(--txt);
  letter-spacing: 0.2px;
}
.cw-count {
  padding: 1px 7px;
  border-radius: 999px;
  background: var(--bg-pill);
  color: var(--txt-faint);
  font-size: 11px;
  font-weight: 600;
  font-family: ui-monospace, Consolas, monospace;
}
.cw-toggle {
  border: none;
  background: transparent;
  color: var(--txt-faint);
  font-size: 12px;
  cursor: pointer;
  padding: 3px 8px;
  border-radius: 7px;
  transition: background-color 0.15s ease, color 0.15s ease;
}
.cw-toggle:hover {
  background: var(--bg-pill);
  color: var(--txt);
}

.cw-shelf {
  display: flex;
  gap: 14px;
  overflow-x: auto;
  padding: 2px 2px 6px;
}

.cw-card {
  flex: none;
  width: 232px;
  border-radius: 13px;
  background: var(--bg-card);
  border: 1px solid var(--line-soft);
  box-shadow: var(--cinema-shadow-card);
  overflow: hidden;
  cursor: pointer;
  transition:
    transform 0.22s var(--cinema-spring),
    border-color 0.18s ease,
    box-shadow 0.22s ease;
}
.cw-card:hover {
  transform: translateY(-4px);
  border-color: var(--blue-border);
  box-shadow: var(--cinema-shadow-card-hover);
}

.cw-thumb {
  position: relative;
  width: 100%;
  aspect-ratio: 16 / 9;
  background: linear-gradient(
    145deg,
    hsl(var(--hue, 215), 35%, 30%),
    hsl(calc(var(--hue, 215) + 25), 32%, 20%)
  );
  overflow: hidden;
}
.cw-thumb img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
  transition: transform 0.35s var(--cinema-ease);
}
.cw-card:hover .cw-thumb img {
  transform: scale(1.04);
}

.cw-play-badge {
  position: absolute;
  left: 50%;
  top: 50%;
  width: 38px;
  height: 38px;
  border-radius: 50%;
  background: rgba(14, 16, 22, 0.72);
  backdrop-filter: blur(8px);
  border: 1px solid rgba(255, 255, 255, 0.28);
  color: #ffffff;
  display: grid;
  place-items: center;
  transform: translate(-50%, -50%) scale(0.84);
  opacity: 0;
  transition: opacity 0.18s ease, transform 0.22s var(--cinema-spring);
}
.cw-card:hover .cw-play-badge {
  opacity: 1;
  transform: translate(-50%, -50%) scale(1);
}

.cw-card-actions {
  position: absolute;
  top: 6px;
  right: 6px;
  display: flex;
  gap: 4px;
  opacity: 0;
  transition: opacity 0.16s ease;
}
.cw-card:hover .cw-card-actions {
  opacity: 1;
}
.cw-mini-act {
  width: 24px;
  height: 24px;
  border-radius: 50%;
  border: 1px solid rgba(255, 255, 255, 0.22);
  background: rgba(12, 14, 20, 0.74);
  color: #ffffff;
  font-size: 11px;
  display: grid;
  place-items: center;
  cursor: pointer;
}
.cw-mini-act:hover {
  background: rgba(239, 68, 68, 0.88);
}

.cw-rem {
  position: absolute;
  right: 7px;
  bottom: 9px;
  padding: 2px 7px;
  border-radius: 6px;
  background: rgba(10, 12, 18, 0.74);
  color: #f3f5f9;
  font-size: 10.5px;
  font-family: ui-monospace, Consolas, monospace;
}

.cw-prog {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  height: 3.5px;
  background: rgba(255, 255, 255, 0.22);
}
.cw-prog-fill {
  height: 100%;
  background: linear-gradient(90deg, #ef4444, #f97316);
}

.cw-meta {
  padding: 8px 10px 9px;
}
.cw-name {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--txt);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>
