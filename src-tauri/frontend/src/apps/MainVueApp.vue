<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, shallowRef } from 'vue';
import {
  cinemaApi,
  hasTauri,
  tauriEmit,
  tauriListen,
  type ItemView,
  type PosterSize,
  type PrivacyStatusView,
} from '@/api/cinema';
import VirtualPosterGrid from '@/components/VirtualPosterGrid.vue';
import PinLockOverlay from '@/components/PinLockOverlay.vue';
import PrivacyShieldModal from '@/components/PrivacyShieldModal.vue';
import AiHubModal from '@/components/AiHubModal.vue';
import CinemaDoctorModal from '@/components/CinemaDoctorModal.vue';
import EcosystemHubModal from '@/components/EcosystemHubModal.vue';
import { startGamepadConsoleLoop } from '@/composables/useGamepadConsole';

const wallItems = shallowRef<ItemView[]>([]);
const wallTotal = ref(0);
const wallSize = ref<PosterSize>('mid');
const coverGen = ref(1);
const retryTick = ref(1);
const selectMode = ref(false);
const selectedSet = shallowRef<Set<string>>(new Set());

const privacyModalOpen = ref(false);
const aiHubModalOpen = ref(false);
const doctorModalOpen = ref(false);
const ecosystemModalOpen = ref(false);
let stopGamepad: (() => void) | null = null;
const privacyStatus = ref<PrivacyStatusView>({
  pinEnabled: false,
  locked: false,
  idleLockMinutes: 0,
  bossKey: 'Alt+X',
  bossHidden: false,
});

const toastText = ref('');
let toastTimer: ReturnType<typeof setTimeout> | null = null;
let lastActivityAt = Date.now();
let idleTimer: ReturnType<typeof setInterval> | null = null;
const unlisteners: Array<() => void> = [];

function showLocalToast(msg: string) {
  toastText.value = msg;
  if (toastTimer) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => {
    toastText.value = '';
  }, 2600);
}

async function syncPrivacyLock() {
  if (!hasTauri()) return;
  try {
    privacyStatus.value = await cinemaApi.privacyStatus();
  } catch {
    /* ignore */
  }
}

function handleCardClick(item: ItemView) {
  window.__CINEMA_LEGACY_ACTIONS__?.onCardClick(item);
}

function handleCardHoverStart(item: ItemView, el: HTMLElement) {
  window.__CINEMA_LEGACY_ACTIONS__?.onCardHoverStart(item, el);
}

function handleCardHoverLeave() {
  window.__CINEMA_LEGACY_ACTIONS__?.onCardHoverLeave();
}

function handleToggleSelect(itemId: string) {
  window.__CINEMA_LEGACY_ACTIONS__?.onToggleSelect(itemId);
}

function handlePosterLoaded(itemId: string) {
  window.__CINEMA_LEGACY_ACTIONS__?.onPosterLoaded(itemId);
}

function onUnlocked() {
  lastActivityAt = Date.now();
  privacyStatus.value = { ...privacyStatus.value, locked: false };
}

const touchActivity = () => {
  lastActivityAt = Date.now();
};

// 同步暴露桥接接口，确保随后的 app.js 初始化 100% 命中 Vue 3 虚拟海报墙
window.__CINEMA_VUE__ = {
  setWallItems(items, total) {
    wallItems.value = items;
    wallTotal.value = total;
  },
  setWallSize(size) {
    wallSize.value = size;
  },
  setSelectMode(on, selectedIds) {
    selectMode.value = on;
    selectedSet.value = new Set(selectedIds);
  },
  bumpCoverGen() {
    coverGen.value += 1;
  },
  retryMissingCovers() {
    retryTick.value = Date.now();
  },
  openPrivacyModal() {
    privacyModalOpen.value = true;
  },
  openAiHubModal() {
    aiHubModalOpen.value = true;
  },
  openDoctorModal() {
    doctorModalOpen.value = true;
  },
  openEcosystemModal() {
    ecosystemModalOpen.value = true;
  },
  syncPrivacyLock,
};

function onApplyAiSearch(items: ItemView[], total: number, explanation: string) {
  wallItems.value = items;
  wallTotal.value = total;
  showLocalToast(`${explanation}（命中 ${total} 部）`);
}

onMounted(async () => {
  stopGamepad = startGamepadConsoleLoop();
  for (const ev of ['mousemove', 'keydown', 'mousedown', 'wheel'] as const) {
    window.addEventListener(ev, touchActivity, { passive: true });
  }

  if (hasTauri()) {
    await syncPrivacyLock();
    unlisteners.push(
      await tauriListen<string>('cinema://covers-ready', () => {
        retryTick.value = Date.now();
      }),
    );
    unlisteners.push(
      await tauriListen<boolean>('cinema://boss-state', (hidden) => {
        if (!hidden) void syncPrivacyLock();
      }),
    );
    unlisteners.push(
      await tauriListen<{ url: string; title: string }>('cinema://userscript-push', (ev) => {
        if (ev?.url) {
          showLocalToast(`收到浏览器油猴推送：${ev.title || ev.url}`);
          const onlineInput = document.getElementById('online-url') as HTMLInputElement | null;
          const onlineModal = document.getElementById('online-modal');
          if (onlineInput && onlineModal) {
            onlineInput.value = ev.url;
            onlineModal.classList.remove('hidden');
          }
        }
      }),
    );
    unlisteners.push(
      await tauriListen<{ action: string; value?: string | null }>('cinema://remote-control', (cmd) => {
        if (!cmd?.action) return;
        const dispatchKey = (key: string) =>
          window.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
        switch (cmd.action) {
          case 'dpad_up':
            dispatchKey('ArrowUp');
            break;
          case 'dpad_down':
            dispatchKey('ArrowDown');
            break;
          case 'dpad_left':
            dispatchKey('ArrowLeft');
            break;
          case 'dpad_right':
            dispatchKey('ArrowRight');
            break;
          case 'dpad_ok':
            dispatchKey('Enter');
            break;
          case 'dpad_back':
            dispatchKey('Escape');
            break;
          case 'play_pause':
            dispatchKey(' ');
            break;
          case 'seek_rel': {
            const sec = Number(cmd.value || 0);
            dispatchKey(sec >= 0 ? 'ArrowRight' : 'ArrowLeft');
            break;
          }
          case 'volume_delta': {
            const d = Number(cmd.value || 0);
            dispatchKey(d >= 0 ? 'ArrowUp' : 'ArrowDown');
            break;
          }
          case 'mute':
            dispatchKey('m');
            break;
          case 'fullscreen':
            dispatchKey('F10');
            break;
          case 'sub_toggle':
            void tauriEmit('player-bar-action', { action: 'subtitle-toggle' }).catch(() => {});
            break;
          case 'play_item':
            if (cmd.value) {
              showLocalToast('📱 收到手机端投屏播放请求');
              const target =
                wallItems.value.find((it) => it.id === cmd.value) || {
                  id: cmd.value,
                  title: '',
                  durationMs: null,
                  positionMs: 0,
                  resumePercent: null,
                  watched: false,
                  missing: false,
                  hasPoster: false,
                  episodeNote: null,
                  downloadState: null,
                };
              handleCardClick(target);
            }
            break;
        }
      }),
    );
  }

  idleTimer = setInterval(async () => {
    const st = privacyStatus.value;
    if (!st.pinEnabled || st.locked || !st.idleLockMinutes) return;
    if (Date.now() - lastActivityAt >= st.idleLockMinutes * 60 * 1000) {
      try {
        privacyStatus.value = await cinemaApi.privacyLock();
      } catch {
        /* ignore */
      }
    }
  }, 15_000);
});

function onEcoLibraryChanged() {
  window.dispatchEvent(new CustomEvent('cinema-refresh'));
}

onBeforeUnmount(() => {
  stopGamepad?.();
  for (const ev of ['mousemove', 'keydown', 'mousedown', 'wheel'] as const) {
    window.removeEventListener(ev, touchActivity);
  }
  if (idleTimer) clearInterval(idleTimer);
  if (toastTimer) clearTimeout(toastTimer);
  for (const fn of unlisteners) fn();
});
</script>

<template>
  <!-- 虚拟滚动海报墙直接挂载到主页面 #vue-wall-mount 容器 -->
  <Teleport to="#vue-wall-mount">
    <VirtualPosterGrid
      :items="wallItems"
      :total="wallTotal"
      :size="wallSize"
      :cover-gen="coverGen"
      :retry-tick="retryTick"
      :select-mode="selectMode"
      :selected-set="selectedSet"
      scroll-container-id="wall"
      @card-click="handleCardClick"
      @card-hover-start="handleCardHoverStart"
      @card-hover-leave="handleCardHoverLeave"
      @toggle-select="handleToggleSelect"
      @poster-loaded="handlePosterLoaded"
    />
  </Teleport>

  <!-- 安全与硬件解码模态框（Vue 3 SFC + 过渡动效） -->
  <PrivacyShieldModal
    :visible="privacyModalOpen"
    :status="privacyStatus"
    @close="privacyModalOpen = false"
    @updated="(st) => (privacyStatus = st)"
    @toast="showLocalToast"
  />

  <!-- AI 影院大脑控制中心（GPU ASR 模型管理 / 自然语言搜片 / 标签归一 / 代理联网） -->
  <AiHubModal
    :visible="aiHubModalOpen"
    @close="aiHubModalOpen = false"
    @apply-search-results="onApplyAiSearch"
    @toast="showLocalToast"
  />

  <!-- 影院体检面板（Cinema Doctor） -->
  <CinemaDoctorModal
    :visible="doctorModalOpen"
    @close="doctorModalOpen = false"
    @open-ai="aiHubModalOpen = true"
    @open-privacy="privacyModalOpen = true"
    @toast="showLocalToast"
  />

  <!-- 生态与资产治理中心（WebDAV / NFO / 去重重命名 / 下载闭环 / 插件订阅） -->
  <EcosystemHubModal
    :visible="ecosystemModalOpen"
    @close="ecosystemModalOpen = false"
    @library-changed="onEcoLibraryChanged"
    @toast="showLocalToast"
  />

  <!-- 全屏 PIN 应用锁遮罩 -->
  <PinLockOverlay :visible="privacyStatus.locked" @unlocked="onUnlocked" />

  <!-- Vue 侧轻量 Toast -->
  <Transition name="cinema-fade">
    <div v-if="toastText" class="toast">{{ toastText }}</div>
  </Transition>
</template>
