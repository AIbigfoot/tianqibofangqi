<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue';
import TactileIcon, { type IconName } from '@/components/TactileIcon.vue';

export type DockAction = 'library' | 'ai' | 'download' | 'eco' | 'settings';

defineProps<{
  activeId?: DockAction;
  downloadCount?: number;
}>();

const emit = defineEmits<{
  select: [action: DockAction];
}>();

const dockItems: Array<{ id: DockAction; icon: IconName; label: string; tip: string }> = [
  { id: 'library', icon: 'library', label: '片库', tip: '回到顶部 / 浏览全部海报画廊' },
  { id: 'ai', icon: 'sparkles', label: 'AI 大脑', tip: 'GPU 实时字幕 · 自然语言 · 以图搜片 · 手机遥控' },
  { id: 'download', icon: 'download', label: '下载中心', tip: '磁链 · .torrent 种子 · ed2k · HTTP 下载与边下边播' },
  { id: 'eco', icon: 'globe', label: '生态', tip: 'WebDAV / NAS · NFO 互通 · 去重重命名 · 站点插件' },
  { id: 'settings', icon: 'settings', label: '设置', tip: '外观皮肤 · 片库管理 · 存储迁移 · 安全与体检 (Ctrl+,)' },
];

const barRef = ref<HTMLElement | null>(null);
const gliderX = ref(0);
const gliderW = ref(0);
const gliderVisible = ref(false);
const receded = ref(false);

let lastScrollTop = 0;
let scrollEl: HTMLElement | null = null;

function onBtnEnter(ev: MouseEvent) {
  const btn = ev.currentTarget as HTMLElement | null;
  if (!btn || !barRef.value) return;
  gliderX.value = btn.offsetLeft;
  gliderW.value = btn.offsetWidth;
  gliderVisible.value = true;
}

function onBarLeave() {
  gliderVisible.value = false;
}

function onWallScroll() {
  if (!scrollEl) return;
  const st = scrollEl.scrollTop;
  if (st > lastScrollTop + 18 && st > 120) {
    receded.value = true;
  } else if (st < lastScrollTop - 10 || st < 60) {
    receded.value = false;
  }
  lastScrollTop = st;
}

onMounted(() => {
  scrollEl = document.getElementById('wall');
  scrollEl?.addEventListener('scroll', onWallScroll, { passive: true });
});

onBeforeUnmount(() => {
  scrollEl?.removeEventListener('scroll', onWallScroll);
});
</script>

<template>
  <div
    class="dock-zone"
    :class="{ receded }"
    @mouseenter="receded = false"
  >
    <nav
      ref="barRef"
      class="dock-pill"
      aria-label="主功能导航"
      @mouseleave="onBarLeave"
    >
      <!-- 水银滑移高亮胶囊背板（Vercel / Apple Dock 质感） -->
      <span
        class="dock-glider"
        :style="{
          opacity: gliderVisible ? 1 : 0,
          width: `${gliderW}px`,
          transform: `translate3d(${gliderX}px, 0, 0)`,
        }"
        aria-hidden="true"
      />

      <button
        v-for="item in dockItems"
        :key="item.id"
        type="button"
        class="dock-btn"
        :class="{ active: activeId === item.id }"
        :title="item.tip"
        @mouseenter="onBtnEnter"
        @click="emit('select', item.id)"
      >
        <span class="dock-ico-box">
          <TactileIcon :name="item.icon" :size="17" :active="activeId === item.id" />
          <span v-if="item.id === 'download' && (downloadCount || 0) > 0" class="dock-dot">
            {{ downloadCount }}
          </span>
        </span>
        <span class="dock-lbl">{{ item.label }}</span>
      </button>
    </nav>
  </div>
</template>

<style scoped>
.dock-zone {
  position: fixed;
  left: 50%;
  bottom: 18px;
  transform: translateX(-50%);
  z-index: 45;
  padding: 10px 14px 4px;
  transition:
    transform 0.36s cubic-bezier(0.22, 1, 0.36, 1),
    opacity 0.3s ease;
}
.dock-zone.receded {
  transform: translateX(-50%) translateY(20px) scale(0.95);
  opacity: 0.38;
}
.dock-zone.receded:hover {
  transform: translateX(-50%) translateY(0) scale(1);
  opacity: 1;
}

.dock-pill {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 5px;
  border-radius: 999px;
  background: var(--cinema-glass-bg);
  border: 1px solid var(--cinema-glass-border);
  box-shadow:
    var(--cinema-shadow-modal),
    inset 0 1px 0 rgba(255, 255, 255, 0.32);
  backdrop-filter: blur(26px) saturate(180%);
  -webkit-backdrop-filter: blur(26px) saturate(180%);
}

.dock-glider {
  position: absolute;
  top: 5px;
  bottom: 5px;
  left: 0;
  border-radius: 999px;
  background: var(--bg-pill);
  pointer-events: none;
  z-index: 0;
  transition:
    transform 0.3s cubic-bezier(0.32, 1.25, 0.48, 1),
    width 0.28s cubic-bezier(0.32, 1.25, 0.48, 1),
    opacity 0.18s ease;
}

.dock-btn {
  position: relative;
  z-index: 1;
  height: 38px;
  padding: 0 14px;
  border: none;
  border-radius: 999px;
  background: transparent;
  color: var(--txt-dim);
  font-size: 13px;
  font-weight: 500;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  cursor: pointer;
  white-space: nowrap;
  transition:
    color 0.16s ease,
    transform 0.16s cubic-bezier(0.32, 1.28, 0.48, 1);
}
.dock-btn:hover {
  color: var(--txt);
  transform: translateY(-1px);
}
.dock-btn:active {
  transform: scale(0.93);
}
.dock-btn.active {
  color: var(--blue-ink);
  font-weight: 600;
}

.dock-ico-box {
  position: relative;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.dock-dot {
  position: absolute;
  top: -6px;
  right: -9px;
  min-width: 15px;
  height: 15px;
  padding: 0 4px;
  border-radius: 999px;
  background: #ef4444;
  color: #ffffff;
  font-size: 10px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  box-shadow: 0 2px 6px rgba(239, 68, 68, 0.5);
  animation: dockPulse 2s ease-in-out infinite;
}
@keyframes dockPulse {
  0%, 100% { transform: scale(1); }
  50% { transform: scale(1.12); }
}
</style>
