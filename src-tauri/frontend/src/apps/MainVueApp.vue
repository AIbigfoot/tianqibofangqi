<script setup lang="ts">
import { computed, defineAsyncComponent, onBeforeUnmount, onMounted, reactive, ref, shallowRef, watch } from 'vue';
import {
  cinemaApi,
  dlApi,
  hasTauri,
  tauriEmit,
  tauriListen,
  v1Api,
  type ItemView,
  type PosterSize,
  type PrivacyStatusView,
} from '@/api/cinema';
import VirtualPosterGrid from '@/components/VirtualPosterGrid.vue';
import PinLockOverlay from '@/components/PinLockOverlay.vue';
import ContinueWatchingStrip from '@/components/ContinueWatchingStrip.vue';
import SlidingSegmented from '@/components/SlidingSegmented.vue';
import NiorLogo from '@/components/NiorLogo.vue';
import NiorSplashOverlay from '@/components/NiorSplashOverlay.vue';
import FloatingDock, { type DockAction } from '@/components/FloatingDock.vue';
import TactileIcon from '@/components/TactileIcon.vue';
import { startGamepadConsoleLoop } from '@/composables/useGamepadConsole';
import { toggleQuickTheme, useTheme } from '@/composables/useTheme';

// 重型弹窗与独立视图全部按需懒加载，显著缩减首屏 JS 体积与冷启动解析耗时
const PrivacyShieldModal = defineAsyncComponent(() => import('@/components/PrivacyShieldModal.vue'));
const AiHubModal = defineAsyncComponent(() => import('@/components/AiHubModal.vue'));
const CinemaDoctorModal = defineAsyncComponent(() => import('@/components/CinemaDoctorModal.vue'));
const EcosystemHubModal = defineAsyncComponent(() => import('@/components/EcosystemHubModal.vue'));
const SettingsCenterModal = defineAsyncComponent(() => import('@/components/SettingsCenterModal.vue'));
const CommandPaletteModal = defineAsyncComponent(() => import('@/components/CommandPaletteModal.vue'));
const DownloadHubModal = defineAsyncComponent(() => import('@/components/DownloadHubModal.vue'));
const FilmDetailModal = defineAsyncComponent(() => import('@/components/FilmDetailModal.vue'));
const LibraryManageModal = defineAsyncComponent(() => import('@/components/LibraryManageModal.vue'));
const FolderBrowserView = defineAsyncComponent(() => import('@/components/FolderBrowserView.vue'));
const ConsoleStageApp = defineAsyncComponent(() => import('@/components/ConsoleStageApp.vue'));

const { resolvedTheme } = useTheme();

const wallItems = shallowRef<ItemView[]>([]);
const wallTotal = ref(0);
const wallSize = ref<PosterSize>('mid');
const coverGen = ref(1);
const retryTick = ref(1);
const selectMode = ref(false);
const selectedSet = shallowRef<Set<string>>(new Set());

// 开屏门控状态：确保列表数据与首屏封面解码就绪后再谢幕
const initialWallLoaded = ref(false);
const loadedPosters = ref(0);
const splashContentReady = computed(() => {
  if (!initialWallLoaded.value) return false;
  const withPosterCount = wallItems.value.slice(0, 12).filter((i) => i.hasPoster).length;
  if (withPosterCount === 0) return true;
  return loadedPosters.value >= Math.min(6, withPosterCount);
});

const sourcePopoverOpen = ref(false);
const activeSourceLabel = ref('全部片库');
const previewEnabled = ref(true);
const addMenuOpen = ref(false);
const consoleModeActive = ref(false);
const playingActive = ref(false);
const filterOpen = ref(false);
const activeDownloadCount = ref(0);

const SPLASH_KEY = 'nior_splash_enabled_v1';
const splashEnabled = ref(
  typeof localStorage === 'undefined' ? true : localStorage.getItem(SPLASH_KEY) !== '0',
);
const splashVisible = ref(splashEnabled.value);

/**
 * 底部 FloatingDock 单一真相源（互斥视图切换状态机）：
 * 任意时刻只能处于 'library' | 'ai' | 'download' | 'eco' | 'settings' 之一，
 * 从根本上杜绝多弹窗叠加导致 A → B → A 切换失效的问题。
 */
const activeDockView = ref<DockAction>('library');

const aiHubModalOpen = computed(() => activeDockView.value === 'ai');
const downloadModalOpen = computed(() => activeDockView.value === 'download');
const ecosystemModalOpen = computed(() => activeDockView.value === 'eco');
const settingsModalOpen = computed(() => activeDockView.value === 'settings');

const privacyModalOpen = ref(false);
const doctorModalOpen = ref(false);
const paletteModalOpen = ref(false);
const manageModalOpen = ref(false);
const detailModalItem = ref<ItemView | null>(null);
const viewMode = ref<'wall' | 'folder'>('wall');

// 记录首次打开过的懒加载弹窗，既避免首屏挂载，又保留关闭时的离场过渡动效
const everMounted = reactive({
  download: false,
  settings: false,
  console: false,
  palette: false,
  privacy: false,
  ai: false,
  manage: false,
  doctor: false,
  eco: false,
});

watch(downloadModalOpen, (v) => { if (v) everMounted.download = true; });
watch(settingsModalOpen, (v) => { if (v) everMounted.settings = true; });
watch(consoleModeActive, (v) => { if (v) everMounted.console = true; });
watch(paletteModalOpen, (v) => { if (v) everMounted.palette = true; });
watch(privacyModalOpen, (v) => { if (v) everMounted.privacy = true; });
watch(aiHubModalOpen, (v) => { if (v) everMounted.ai = true; });
watch(manageModalOpen, (v) => { if (v) everMounted.manage = true; });
watch(doctorModalOpen, (v) => { if (v) everMounted.doctor = true; });
watch(ecosystemModalOpen, (v) => { if (v) everMounted.eco = true; });

const viewModeOptions = [
  { value: 'wall', label: '海报', title: '极简海报画廊视图' },
  { value: 'folder', label: '目录', title: '按真实文件夹目录浏览（SenPlayer 风格）' },
];

const sizeOptions = [
  { value: 'large', label: '大', title: '大海报视图' },
  { value: 'mid', label: '中', title: '中海报视图' },
  { value: 'small', label: '小', title: '小海报视图' },
];

const activeDockId = computed<DockAction>(() => {
  if (privacyModalOpen.value || doctorModalOpen.value) return 'settings';
  return activeDockView.value;
});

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
let sourceObserver: MutationObserver | null = null;
const unlisteners: Array<() => void> = [];

function showLocalToast(msg: string) {
  toastText.value = msg;
  if (toastTimer) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => {
    toastText.value = '';
  }, 2600);
}

function updateSplashEnabled(val: boolean) {
  splashEnabled.value = val;
  try {
    localStorage.setItem(SPLASH_KEY, val ? '1' : '0');
  } catch {
    /* ignore */
  }
}

function replaySplashNow() {
  activeDockView.value = 'library';
  splashVisible.value = false;
  setTimeout(() => {
    splashVisible.value = true;
  }, 20);
}

function setSourcePopover(open: boolean) {
  sourcePopoverOpen.value = open;
  document.getElementById('source-nav')?.classList.toggle('open', open);
}

function syncActiveSourceLabelFromDom() {
  const active = document.querySelector<HTMLElement>('#source-nav-list .source-item.on .source-item-name');
  if (active?.textContent?.trim()) {
    const raw = active.textContent.trim();
    activeSourceLabel.value = raw === '全部' ? '全部片库' : raw;
  }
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
  loadedPosters.value += 1;
  window.__CINEMA_LEGACY_ACTIONS__?.onPosterLoaded(itemId);
}

function handleConsolePlay(itemId: string, startMs: number, item?: ItemView) {
  window.__CINEMA_LEGACY_ACTIONS__?.onPlayItemDirect(itemId, startMs, item);
}

function handleConsoleExit() {
  window.__CINEMA_LEGACY_ACTIONS__?.onExitConsole();
}

function handleBtStreamPlay(itemId: string, title: string) {
  window.__CINEMA_LEGACY_ACTIONS__?.onPlayItemDirect(itemId, 0, {
    id: itemId,
    title,
    durationMs: null,
    positionMs: 0,
    resumePercent: null,
    watched: false,
    missing: false,
    hasPoster: false,
    episodeNote: null,
    downloadState: null,
  });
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

function clickProxy(id: string) {
  document.getElementById(id)?.click();
}

function toggleFilterPanel() {
  clickProxy('filter-toggle');
  setTimeout(() => {
    filterOpen.value = !document.getElementById('dims')?.classList.contains('hidden');
  }, 20);
}

function switchDockView(action: DockAction) {
  setSourcePopover(false);
  addMenuOpen.value = false;
  paletteModalOpen.value = false;
  privacyModalOpen.value = false;
  doctorModalOpen.value = false;
  manageModalOpen.value = false;
  detailModalItem.value = null;
  const closedLegacy = window.__CINEMA_LEGACY_ACTIONS__?.closeLegacyModals?.() ?? false;

  if (action === 'library') {
    if (activeDockView.value === 'library' && !closedLegacy) {
      document.getElementById('wall')?.scrollTo({ top: 0, behavior: 'smooth' });
    } else {
      activeDockView.value = 'library';
    }
    return;
  }

  activeDockView.value = action;
}

function onDockSelect(action: DockAction) {
  switchDockView(action);
}

function handleCommandAction(action: string, ev?: MouseEvent) {
  addMenuOpen.value = false;
  setSourcePopover(false);
  paletteModalOpen.value = false;
  switch (action) {
    case 'toggle-theme':
      toggleQuickTheme(ev);
      break;
    case 'open-ai':
      switchDockView('ai');
      break;
    case 'open-download':
      switchDockView('download');
      break;
    case 'open-eco':
      switchDockView('eco');
      break;
    case 'open-settings':
      switchDockView('settings');
      break;
    case 'privacy':
      privacyModalOpen.value = true;
      break;
    case 'doctor':
      doctorModalOpen.value = true;
      break;
    case 'add-folder':
      switchDockView('library');
      clickProxy('add-btn');
      break;
    case 'add-online':
      switchDockView('library');
      clickProxy('online-btn');
      break;
    case 'manage-sources':
      activeDockView.value = 'library';
      manageModalOpen.value = true;
      break;
    case 'storage':
      switchDockView('library');
      clickProxy('storage-btn');
      break;
    case 'metadata':
      switchDockView('library');
      clickProxy('meta-btn');
      break;
    case 'data-migrate':
      switchDockView('library');
      clickProxy('data-btn');
      break;
    case 'console':
      switchDockView('library');
      clickProxy('console-btn');
      break;
    case 'toggle-sidebar':
      if (activeDockView.value !== 'library') switchDockView('library');
      setSourcePopover(!sourcePopoverOpen.value);
      break;
    case 'toggle-multi':
      switchDockView('library');
      clickProxy('multi-toggle');
      break;
  }
}

function onGlobalKeyDown(ev: KeyboardEvent) {
  if (playingActive.value) return;
  const mod = ev.ctrlKey || ev.metaKey;
  if (mod && ev.key.toLowerCase() === 'k') {
    ev.preventDefault();
    paletteModalOpen.value = !paletteModalOpen.value;
    return;
  }
  if (mod && ev.key === ',') {
    ev.preventDefault();
    switchDockView(activeDockView.value === 'settings' ? 'library' : 'settings');
    return;
  }
  if (mod && !ev.altKey && !ev.shiftKey) {
    const map: Record<string, DockAction> = {
      '1': 'library',
      '2': 'ai',
      '3': 'download',
      '4': 'eco',
      '5': 'settings',
    };
    const hit = map[ev.key];
    if (hit) {
      ev.preventDefault();
      switchDockView(hit);
      return;
    }
  }
  if (ev.key === 'Escape') {
    if (paletteModalOpen.value) {
      paletteModalOpen.value = false;
      return;
    }
    if (detailModalItem.value) {
      detailModalItem.value = null;
      return;
    }
    if (manageModalOpen.value) {
      manageModalOpen.value = false;
      return;
    }
    if (window.__CINEMA_LEGACY_ACTIONS__?.closeLegacyModals?.()) {
      return;
    }
    if (privacyModalOpen.value) {
      privacyModalOpen.value = false;
      return;
    }
    if (doctorModalOpen.value) {
      doctorModalOpen.value = false;
      return;
    }
    if (activeDockView.value !== 'library') {
      activeDockView.value = 'library';
      return;
    }
    if (addMenuOpen.value) addMenuOpen.value = false;
    if (sourcePopoverOpen.value) setSourcePopover(false);
  }
}

function onGlobalClickOutside(ev: MouseEvent) {
  const target = ev.target as HTMLElement | null;
  if (addMenuOpen.value && !target?.closest('.quick-add-wrap')) {
    addMenuOpen.value = false;
  }
  if (
    sourcePopoverOpen.value &&
    !target?.closest('#source-nav') &&
    !target?.closest('.source-pill-btn')
  ) {
    setSourcePopover(false);
  }
}

// 同步暴露桥接接口，确保 app.js 100% 命中 Vue 3 虚拟海报墙与主机模式 2.0
window.__CINEMA_VUE__ = {
  handlesConsole: true,
  handlesDetail: true,
  setConsoleMode(active) {
    consoleModeActive.value = active;
  },
  setPlayingState(active) {
    playingActive.value = active;
    if (active) {
      activeDockView.value = 'library';
      detailModalItem.value = null;
      sourcePopoverOpen.value = false;
      addMenuOpen.value = false;
    }
  },
  openDetailModal(item) {
    detailModalItem.value = item;
  },
  setWallItems(items, total) {
    wallItems.value = items;
    wallTotal.value = total;
    initialWallLoaded.value = true;
    const emptyEl = document.getElementById('empty');
    if (emptyEl) {
      emptyEl.classList.toggle('hidden', total > 0 || items.length > 0);
    }
    syncActiveSourceLabelFromDom();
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
    switchDockView('ai');
  },
  openDoctorModal() {
    doctorModalOpen.value = true;
  },
  openEcosystemModal() {
    switchDockView('eco');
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

function handleDetailJump(itemId: string, title?: string) {
  const existing = wallItems.value.find((i) => i.id === itemId);
  if (existing) {
    detailModalItem.value = existing;
  } else {
    detailModalItem.value = {
      id: itemId,
      title: title || '正在加载...',
      durationMs: null,
      positionMs: 0,
      resumePercent: null,
      watched: false,
      missing: false,
      hasPoster: true,
      episodeNote: null,
      downloadState: null,
    };
  }
}

function handleDetailFilterTag(label: string, value: string) {
  detailModalItem.value = null;
  viewMode.value = 'wall';
  window.__CINEMA_LEGACY_ACTIONS__?.openTagBrowse?.(label, value);
}

function handleDetailAddMulti(itemId: string) {
  window.__CINEMA_LEGACY_ACTIONS__?.addItemToMulti?.(itemId);
}

function handleFolderOpenDetail(entry: {
  id: string;
  title: string;
  durationMs: number | null;
  positionMs: number;
  hasPoster: boolean;
  watched: boolean;
}) {
  handleDetailJump(entry.id, entry.title);
}

function handleContinueResume(item: ItemView) {
  window.__CINEMA_LEGACY_ACTIONS__?.onPlayItemDirect(item.id, item.positionMs || 0, item);
}

onMounted(async () => {
  stopGamepad = startGamepadConsoleLoop();
  window.addEventListener('keydown', onGlobalKeyDown);
  window.addEventListener('click', onGlobalClickOutside);

  // 点击片源弹出卡片内的任意来源后自动收起并更新顶部药丸名称
  const sourceList = document.getElementById('source-nav-list');
  if (sourceList) {
    sourceList.addEventListener('click', () => {
      setTimeout(() => {
        syncActiveSourceLabelFromDom();
        setSourcePopover(false);
      }, 40);
    });
    sourceObserver = new MutationObserver(() => syncActiveSourceLabelFromDom());
    sourceObserver.observe(sourceList, { childList: true, subtree: true, attributes: true });
  }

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
      await tauriListen<{ name?: string; stored?: number }>('cinema://auto-imported', (ev) => {
        showLocalToast(`🎬 下载完成并已自动入库：${ev?.name || '新影片'}`);
        onEcoLibraryChanged();
      }),
    );

    // 接管 Windows 双击关联文件或命令行传入的视频 / .torrent / magnet: 链接
    void v1Api
      .consumeStartupLaunchArgs()
      .then(async (args) => {
        if (!args || args.length === 0) return;
        const first = args[0].trim();
        if (!first) return;
        const lower = first.toLowerCase();
        if (
          lower.startsWith('magnet:') ||
          lower.startsWith('ed2k:') ||
          lower.endsWith('.torrent')
        ) {
          switchDockView('download');
          try {
            await dlApi.submitLinks(args.join('\n'));
            showLocalToast('🧲 已接管外部磁链/种子并加入下载中心');
          } catch (err) {
            showLocalToast(`接管外部链接失败：${String(err)}`);
          }
        } else {
          try {
            const itemId = await v1Api.openExternalVideoFile(first);
            splashVisible.value = false;
            handleConsolePlay(itemId, 0);
            showLocalToast('🎬 正在直开外部视频文件');
          } catch (err) {
            showLocalToast(`无法打开外部视频：${String(err)}`);
          }
        }
      })
      .catch(() => {});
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
  sourceObserver?.disconnect();
  window.removeEventListener('keydown', onGlobalKeyDown);
  window.removeEventListener('click', onGlobalClickOutside);
  for (const ev of ['mousemove', 'keydown', 'mousedown', 'wheel'] as const) {
    window.removeEventListener(ev, touchActivity);
  }
  if (idleTimer) clearInterval(idleTimer);
  if (toastTimer) clearTimeout(toastTimer);
  for (const fn of unlisteners) fn();
});
</script>

<template>
  <!-- 顶栏左侧：精致片源切换药丸 + 旋转「+」快速添加 -->
  <Teleport to="#vue-topbar-left-mount">
    <button
      type="button"
      class="source-pill-btn"
      :class="{ open: sourcePopoverOpen }"
      title="点击切换本地 / 云盘 / 在线片库来源"
      @click.stop="setSourcePopover(!sourcePopoverOpen)"
    >
      <NiorLogo :size="22" :badge="true" />
      <span>{{ activeSourceLabel }}</span>
      <span v-if="wallTotal > 0" class="source-pill-count">{{ wallTotal }}</span>
      <TactileIcon name="chevron" :size="14" :active="sourcePopoverOpen" />
    </button>

    <div class="quick-add-wrap">
      <button
        type="button"
        class="icon-pill-btn"
        title="添加目录 / 云盘 / 磁链下载"
        @click.stop="addMenuOpen = !addMenuOpen"
      >
        <TactileIcon name="plus" :size="16" />
      </button>
      <Transition name="cinema-pop">
        <div v-if="addMenuOpen" class="quick-add-popover">
          <button type="button" class="rap-item" @click="handleCommandAction('add-folder')">
            <TactileIcon name="folder" :size="15" /><span>添加本机影片目录</span>
          </button>
          <button type="button" class="rap-item" @click="handleCommandAction('open-download')">
            <TactileIcon name="magnet" :size="15" /><span>磁链 / 种子 / ED2K 下载</span>
          </button>
          <button type="button" class="rap-item" @click="handleCommandAction('open-eco')">
            <TactileIcon name="globe" :size="15" /><span>挂载 WebDAV / NAS</span>
          </button>
          <button type="button" class="rap-item" @click="handleCommandAction('add-online')">
            <TactileIcon name="sparkles" :size="15" /><span>添加在线站点源</span>
          </button>
        </div>
      </Transition>
    </div>
  </Teleport>

  <!-- 片源弹出卡片内右上角快捷添加按钮 -->
  <Teleport to="#vue-rail-add-mount">
    <button
      type="button"
      class="rail-add-btn"
      title="添加本机目录"
      @click.stop="handleCommandAction('add-folder')"
    >
      <TactileIcon name="plus" :size="15" />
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

  <!-- 顶栏右侧：友好线性微动效图标按钮组 + 弹簧滑动尺寸胶囊 + 轨道换肤 + 主机模式 -->
  <Teleport to="#vue-topbar-right-mount">
    <button
      type="button"
      class="icon-pill-btn"
      :class="{ active: filterOpen }"
      title="展开 / 收起维度标签筛选"
      @click="toggleFilterPanel"
    >
      <TactileIcon name="filter" :size="15" :active="filterOpen" />
      <span>筛选</span>
    </button>

    <button
      type="button"
      class="icon-pill-btn"
      :class="{ active: selectMode }"
      title="多选影片（进入多屏同播或批量管理）"
      @click="clickProxy('multi-toggle')"
    >
      <TactileIcon name="multi" :size="15" :active="selectMode" />
      <span>多选</span>
    </button>

    <SlidingSegmented
      :model-value="viewMode"
      :options="viewModeOptions"
      size="sm"
      @update:model-value="(v) => (viewMode = v as 'wall' | 'folder')"
    />

    <SlidingSegmented
      v-if="viewMode === 'wall'"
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
        <TactileIcon v-if="resolvedTheme === 'light'" key="sun" name="sun" :size="16" />
        <TactileIcon v-else key="moon" name="moon" :size="16" />
      </Transition>
    </button>

    <button
      type="button"
      class="icon-pill-btn"
      title="进入 Nior 主机模式 2.0（F10 切换）"
      @click="clickProxy('console-btn')"
    >
      <TactileIcon name="tv" :size="17" />
    </button>
  </Teleport>

  <!-- 虚拟滚动 100% 全宽无限海报画廊 + 继续观看横排 / SenPlayer 目录直达双轨视图 -->
  <Teleport to="#vue-wall-mount">
    <template v-if="viewMode === 'wall'">
      <ContinueWatchingStrip
        :items="wallItems"
        :cover-gen="coverGen"
        @resume="handleContinueResume"
        @detail="(it) => (detailModalItem = it)"
        @cleared="onEcoLibraryChanged"
        @toast="showLocalToast"
      />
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
    </template>
    <FolderBrowserView
      v-else
      :cover-gen="coverGen"
      @play="(id, start) => handleConsolePlay(id, start)"
      @detail="handleFolderOpenDetail"
      @toast="showLocalToast"
    />
  </Teleport>

  <!-- Infuse 8 / VidHub 风格电影院级 Vue 3 详情页 -->
  <FilmDetailModal
    :item="detailModalItem"
    :cover-gen="coverGen"
    @close="detailModalItem = null"
    @play="(id, start, it) => handleConsolePlay(id, start, it)"
    @add-multi="handleDetailAddMulti"
    @jump-item="handleDetailJump"
    @filter-tag="handleDetailFilterTag"
    @library-changed="onEcoLibraryChanged"
    @toast="showLocalToast"
  />

  <!-- 底部悬浮毛玻璃 Dock 岛（互斥视图切换控制器；播放或主机模式时自动隐藏） -->
  <FloatingDock
    v-if="!consoleModeActive && !playingActive"
    :active-id="activeDockId"
    :download-count="activeDownloadCount"
    @select="onDockSelect"
  />

  <!-- Nior 全协议下载中心（原生 librqbit BT/磁链/种子边下边播 + HTTP + ED2K/Alist） -->
  <DownloadHubModal
    v-if="everMounted.download || downloadModalOpen"
    :visible="downloadModalOpen"
    @close="switchDockView('library')"
    @play-stream="handleBtStreamPlay"
    @active-count-change="(n) => (activeDownloadCount = n)"
    @library-changed="onEcoLibraryChanged"
    @toast="showLocalToast"
  />

  <!-- 统一偏好设置与治理中心 -->
  <SettingsCenterModal
    v-if="everMounted.settings || settingsModalOpen"
    :visible="settingsModalOpen"
    :preview-enabled="previewEnabled"
    :sidebar-collapsed="!sourcePopoverOpen"
    :splash-enabled="splashEnabled"
    @close="switchDockView('library')"
    @update:preview-enabled="syncPreviewToggle"
    @update:sidebar-collapsed="(v) => setSourcePopover(!v)"
    @update:splash-enabled="updateSplashEnabled"
    @replay-splash="replaySplashNow"
    @trigger-action="handleCommandAction"
    @toast="showLocalToast"
  />

  <!-- Nior 主机模式 2.0（F10 10-Foot 电影巨幕大屏） -->
  <ConsoleStageApp
    v-if="everMounted.console || consoleModeActive"
    :visible="consoleModeActive"
    @play="handleConsolePlay"
    @exit="handleConsoleExit"
    @toast="showLocalToast"
  />

  <!-- Nior 方案 A「光束启幕」门控开屏动画（最短 2.05s 且等待首屏封面就绪后谢幕） -->
  <NiorSplashOverlay
    :visible="splashVisible"
    :content-ready="splashContentReady"
    @done="splashVisible = false"
  />

  <!-- 全局 Ctrl+K 极简命令面板 -->
  <CommandPaletteModal
    v-if="everMounted.palette || paletteModalOpen"
    :visible="paletteModalOpen"
    @close="paletteModalOpen = false"
    @execute="handleCommandAction"
  />

  <!-- 安全与硬件解码模态框 -->
  <PrivacyShieldModal
    v-if="everMounted.privacy || privacyModalOpen"
    :visible="privacyModalOpen"
    :status="privacyStatus"
    @close="privacyModalOpen = false"
    @updated="(st) => (privacyStatus = st)"
    @toast="showLocalToast"
  />

  <!-- AI 影院大脑控制中心 -->
  <AiHubModal
    v-if="everMounted.ai || aiHubModalOpen"
    :visible="aiHubModalOpen"
    @close="switchDockView('library')"
    @apply-search-results="onApplyAiSearch"
    @play-at="(id, startMs) => handleConsolePlay(id, startMs)"
    @toast="showLocalToast"
  />

  <!-- Vue 3 统一片库管理模态框（彻底取代遗留 DOM #manage-modal） -->
  <LibraryManageModal
    v-if="everMounted.manage || manageModalOpen"
    :visible="manageModalOpen"
    @close="manageModalOpen = false"
    @add-folder="handleCommandAction('add-folder')"
    @open-eco="switchDockView('eco')"
    @library-changed="onEcoLibraryChanged"
    @toast="showLocalToast"
  />

  <!-- 影院体检面板（Cinema Doctor） -->
  <CinemaDoctorModal
    v-if="everMounted.doctor || doctorModalOpen"
    :visible="doctorModalOpen"
    @close="doctorModalOpen = false"
    @open-ai="switchDockView('ai')"
    @open-privacy="privacyModalOpen = true"
    @toast="showLocalToast"
  />

  <!-- 生态与资产治理中心 -->
  <EcosystemHubModal
    v-if="everMounted.eco || ecosystemModalOpen"
    :visible="ecosystemModalOpen"
    @close="switchDockView('library')"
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
.quick-add-wrap {
  position: relative;
}
.quick-add-popover {
  position: fixed;
  top: 58px;
  left: 168px;
  width: 214px;
  padding: 6px;
  border-radius: 14px;
  background: var(--cinema-glass-bg);
  border: 1px solid var(--cinema-glass-border);
  box-shadow: var(--cinema-shadow-modal);
  backdrop-filter: blur(24px) saturate(170%);
  z-index: 65;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.rap-item {
  width: 100%;
  height: 36px;
  padding: 0 10px;
  border: none;
  border-radius: 9px;
  background: transparent;
  color: var(--txt);
  font-size: 13px;
  font-weight: 500;
  display: flex;
  align-items: center;
  gap: 9px;
  cursor: pointer;
  transition:
    background-color 0.14s ease,
    color 0.14s ease,
    transform 0.14s var(--cinema-spring);
}
.rap-item:hover {
  background: var(--blue-soft);
  color: var(--blue-ink);
}
.rap-item:active {
  transform: scale(0.96);
}
</style>
