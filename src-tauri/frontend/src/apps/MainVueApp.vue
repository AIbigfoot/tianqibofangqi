<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue';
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
import SettingsCenterModal from '@/components/SettingsCenterModal.vue';
import CommandPaletteModal from '@/components/CommandPaletteModal.vue';
import SlidingSegmented from '@/components/SlidingSegmented.vue';
import NiorSplashOverlay from '@/components/NiorSplashOverlay.vue';
import ConsoleStageApp from '@/components/ConsoleStageApp.vue';
import { startGamepadConsoleLoop } from '@/composables/useGamepadConsole';
import { toggleQuickTheme, useTheme } from '@/composables/useTheme';

const { resolvedTheme } = useTheme();

const wallItems = shallowRef<ItemView[]>([]);
const wallTotal = ref(0);
const wallSize = ref<PosterSize>('mid');
const coverGen = ref(1);
const retryTick = ref(1);
const selectMode = ref(false);
const selectedSet = shallowRef<Set<string>>(new Set());

const sidebarCollapsed = ref(false);
const previewEnabled = ref(true);
const addMenuOpen = ref(false);
const consoleModeActive = ref(false);

const SPLASH_KEY = 'nior_splash_enabled_v1';
const splashEnabled = ref(
  typeof localStorage === 'undefined' ? true : localStorage.getItem(SPLASH_KEY) !== '0',
);
const splashVisible = ref(splashEnabled.value);

function updateSplashEnabled(val: boolean) {
  splashEnabled.value = val;
  try {
    localStorage.setItem(SPLASH_KEY, val ? '1' : '0');
  } catch {
    /* ignore */
  }
}

function replaySplashNow() {
  settingsModalOpen.value = false;
  splashVisible.value = false;
  setTimeout(() => {
    splashVisible.value = true;
  }, 20);
}

function handleConsolePlay(itemId: string, startMs: number, item?: ItemView) {
  window.__CINEMA_LEGACY_ACTIONS__?.onPlayItemDirect(itemId, startMs, item);
}

function handleConsoleExit() {
  window.__CINEMA_LEGACY_ACTIONS__?.onExitConsole();
}

const privacyModalOpen = ref(false);
const aiHubModalOpen = ref(false);
const doctorModalOpen = ref(false);
const ecosystemModalOpen = ref(false);
const settingsModalOpen = ref(false);
const paletteModalOpen = ref(false);

const sizeOptions = [
  { value: 'large', label: '大', title: '大海报视图' },
  { value: 'mid', label: '中', title: '中海报视图' },
  { value: 'small', label: '小', title: '小海报视图' },
];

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
let stopGamepad: (() => void) | null = null;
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

function onSelectPosterSize(nextSize: string) {
  wallSize.value = nextSize as PosterSize;
  const legacyBtn = document.querySelector<HTMLButtonElement>(
    `#size-group .seg-btn[data-size="${nextSize}"]`,
  );
  legacyBtn?.click();
}

function syncPreviewToggle(val: boolean) {
  previewEnabled.value = val;
  const checkbox = document.getElementById('preview-toggle') as HTMLInputElement | null;
  if (checkbox && checkbox.checked !== val) {
    checkbox.checked = val;
    checkbox.dispatchEvent(new Event('change', { bubbles: true }));
  }
}

watch(sidebarCollapsed, (collapsed) => {
  const lib = document.getElementById('library');
  lib?.classList.toggle('sidebar-collapsed', collapsed);
});

function clickProxy(id: string) {
  document.getElementById(id)?.click();
}

function handleCommandAction(action: string, ev?: MouseEvent) {
  addMenuOpen.value = false;
  switch (action) {
    case 'toggle-theme':
      toggleQuickTheme(ev);
      break;
    case 'open-ai':
      aiHubModalOpen.value = true;
      break;
    case 'open-eco':
      ecosystemModalOpen.value = true;
      break;
    case 'open-settings':
      settingsModalOpen.value = true;
      break;
    case 'privacy':
      privacyModalOpen.value = true;
      break;
    case 'doctor':
      doctorModalOpen.value = true;
      break;
    case 'add-folder':
      clickProxy('add-btn');
      break;
    case 'add-online':
      clickProxy('online-btn');
      break;
    case 'manage-sources':
      clickProxy('manage-btn');
      break;
    case 'storage':
      clickProxy('storage-btn');
      break;
    case 'metadata':
      clickProxy('meta-btn');
      break;
    case 'data-migrate':
      clickProxy('data-btn');
      break;
    case 'console':
      clickProxy('console-btn');
      break;
    case 'toggle-sidebar':
      sidebarCollapsed.value = !sidebarCollapsed.value;
      break;
    case 'toggle-multi':
      clickProxy('multi-toggle');
      break;
  }
}

function onGlobalKeyDown(ev: KeyboardEvent) {
  if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === 'k') {
    ev.preventDefault();
    paletteModalOpen.value = !paletteModalOpen.value;
    return;
  }
  if ((ev.ctrlKey || ev.metaKey) && ev.key === ',') {
    ev.preventDefault();
    settingsModalOpen.value = !settingsModalOpen.value;
    return;
  }
  if (ev.key === 'Escape' && addMenuOpen.value) {
    addMenuOpen.value = false;
  }
}

function onGlobalClickCloseMenu(ev: MouseEvent) {
  if (!addMenuOpen.value) return;
  const target = ev.target as HTMLElement | null;
  if (!target?.closest('.rail-add-wrap')) {
    addMenuOpen.value = false;
  }
}

// 同步暴露桥接接口，确保随后的 app.js 初始化 100% 命中 Vue 3 虚拟海报墙与主机模式 2.0
window.__CINEMA_VUE__ = {
  handlesConsole: true,
  setConsoleMode(active) {
    consoleModeActive.value = active;
  },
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

function onEcoLibraryChanged() {
  window.dispatchEvent(new CustomEvent('cinema-refresh'));
}

onMounted(async () => {
  stopGamepad = startGamepadConsoleLoop();
  window.addEventListener('keydown', onGlobalKeyDown);
  window.addEventListener('click', onGlobalClickCloseMenu);

  const previewEl = document.getElementById('preview-toggle') as HTMLInputElement | null;
  if (previewEl) {
    previewEnabled.value = previewEl.checked;
  }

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
      await tauriListen<{ action: string; value?: string | null }>(
        'cinema://remote-control',
        (cmd) => {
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
        },
      ),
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

onBeforeUnmount(() => {
  stopGamepad?.();
  window.removeEventListener('keydown', onGlobalKeyDown);
  window.removeEventListener('click', onGlobalClickCloseMenu);
  for (const ev of ['mousemove', 'keydown', 'mousedown', 'wheel'] as const) {
    window.removeEventListener(ev, touchActivity);
  }
  if (idleTimer) clearInterval(idleTimer);
  if (toastTimer) clearTimeout(toastTimer);
  for (const fn of unlisteners) fn();
});
</script>

<template>
  <!-- 顶栏左侧：折叠/展开极简毛玻璃边栏 -->
  <Teleport to="#vue-topbar-left-mount">
    <button
      type="button"
      class="icon-pill-btn"
      :class="{ active: sidebarCollapsed }"
      :title="sidebarCollapsed ? '展开左侧片库边栏' : '折叠左侧片库边栏'"
      @click="sidebarCollapsed = !sidebarCollapsed"
    >
      <svg viewBox="0 0 20 20" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.6">
        <rect x="2.5" y="3.5" width="15" height="13" rx="2.5" />
        <path d="M7.5 3.5v13" />
      </svg>
    </button>
  </Teleport>

  <!-- 搜索框内嵌：Ctrl+K 命令面板快捷按钮 -->
  <Teleport to="#vue-search-kbd-mount">
    <button
      type="button"
      class="search-kbd-btn"
      title="打开极简命令面板 (Ctrl+K)"
      @click="paletteModalOpen = true"
    >
      Ctrl K
    </button>
  </Teleport>

  <!-- 顶栏右侧：弹簧滑动尺寸切换（大/中/小） + 太阳/月亮水波纹换肤 -->
  <Teleport to="#vue-topbar-right-mount">
    <SlidingSegmented
      :model-value="wallSize"
      :options="sizeOptions"
      size="sm"
      @select="onSelectPosterSize"
    />
    <button
      type="button"
      class="icon-pill-btn theme-toggle-btn"
      :title="resolvedTheme === 'light' ? '切换到影院暗夜主题' : '切换到经典极简白主题'"
      @click="toggleQuickTheme($event)"
    >
      <Transition name="theme-icon-swap" mode="out-in">
        <span v-if="resolvedTheme === 'light'" key="sun" aria-hidden="true">☀️</span>
        <span v-else key="moon" aria-hidden="true">🌙</span>
      </Transition>
    </button>
  </Teleport>

  <!-- 左侧栏来源区右上角：「+」添加源弹簧弹出菜单 -->
  <Teleport to="#vue-rail-add-mount">
    <div class="rail-add-wrap">
      <button
        type="button"
        class="rail-add-btn"
        title="添加片库来源"
        @click.stop="addMenuOpen = !addMenuOpen"
      >
        +
      </button>
      <Transition name="cinema-pop">
        <div v-if="addMenuOpen" class="rail-add-popover">
          <button type="button" class="rap-item" @click="handleCommandAction('add-folder')">
            <span>📂</span><span>添加本机目录</span>
          </button>
          <button type="button" class="rap-item" @click="handleCommandAction('open-eco')">
            <span>☁️</span><span>挂载 WebDAV / NAS</span>
          </button>
          <button type="button" class="rap-item" @click="handleCommandAction('add-online')">
            <span>🌍</span><span>添加在线站点源</span>
          </button>
        </div>
      </Transition>
    </div>
  </Teleport>

  <!-- 左侧栏底部：统一「⚙️ 偏好设置」入口 -->
  <Teleport to="#vue-rail-settings-mount">
    <button
      type="button"
      class="rail-nav-btn"
      title="偏好设置、片库管理、存储、迁移、安全与体检 (Ctrl+,)"
      @click="settingsModalOpen = true"
    >
      <span class="rail-icon">⚙️</span>
      <span>偏好设置</span>
    </button>
  </Teleport>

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

  <!-- 统一偏好设置与治理中心（收口原顶栏 7 项低频管理入口） -->
  <SettingsCenterModal
    :visible="settingsModalOpen"
    :preview-enabled="previewEnabled"
    :sidebar-collapsed="sidebarCollapsed"
    :splash-enabled="splashEnabled"
    @close="settingsModalOpen = false"
    @update:preview-enabled="syncPreviewToggle"
    @update:sidebar-collapsed="(v) => (sidebarCollapsed = v)"
    @update:splash-enabled="updateSplashEnabled"
    @replay-splash="replaySplashNow"
    @trigger-action="handleCommandAction"
    @toast="showLocalToast"
  />

  <!-- Nior 主机模式 2.0（F10 10-Foot 电影巨幕大屏） -->
  <ConsoleStageApp
    :visible="consoleModeActive"
    @play="handleConsolePlay"
    @exit="handleConsoleExit"
    @toast="showLocalToast"
  />

  <!-- Nior 方案 A「光束启幕」程序启动视觉动画 -->
  <NiorSplashOverlay :visible="splashVisible" @done="splashVisible = false" />

  <!-- 全局 Ctrl+K 极简命令面板 -->
  <CommandPaletteModal
    :visible="paletteModalOpen"
    @close="paletteModalOpen = false"
    @execute="handleCommandAction"
  />

  <!-- 安全与硬件解码模态框 -->
  <PrivacyShieldModal
    :visible="privacyModalOpen"
    :status="privacyStatus"
    @close="privacyModalOpen = false"
    @updated="(st) => (privacyStatus = st)"
    @toast="showLocalToast"
  />

  <!-- AI 影院大脑控制中心 -->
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

  <!-- 生态与资产治理中心 -->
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

<style scoped>
.rail-add-wrap {
  position: relative;
}
.rail-add-popover {
  position: fixed;
  margin-top: 6px;
  left: 16px;
  width: 192px;
  padding: 6px;
  border-radius: 13px;
  background: var(--cinema-glass-bg);
  border: 1px solid var(--cinema-glass-border);
  box-shadow: var(--cinema-shadow-modal);
  backdrop-filter: blur(22px) saturate(160%);
  z-index: 60;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.rap-item {
  width: 100%;
  height: 34px;
  padding: 0 10px;
  border: none;
  border-radius: 8px;
  background: transparent;
  color: var(--txt);
  font-size: 13px;
  font-weight: 500;
  display: flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  transition: background-color 0.14s ease, transform 0.14s var(--cinema-spring);
}
.rap-item:hover {
  background: var(--blue-soft);
  color: var(--blue-ink);
}
.rap-item:active {
  transform: scale(0.97);
}
</style>
