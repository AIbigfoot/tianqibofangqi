/// <reference types="vite/client" />

declare module '*.vue' {
  import type { DefineComponent } from 'vue';
  const component: DefineComponent<Record<string, unknown>, Record<string, unknown>, unknown>;
  export default component;
}

interface TauriDialogFilter {
  name: string;
  extensions: string[];
}

interface TauriGlobal {
  core: {
    invoke: <T = unknown>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
  };
  event: {
    listen: <T = unknown>(
      event: string,
      handler: (ev: { payload: T }) => void,
    ) => Promise<() => void>;
    emit: (event: string, payload?: unknown) => Promise<void>;
  };
  dialog?: {
    open?: (opts: {
      title?: string;
      directory?: boolean;
      multiple?: boolean;
      filters?: TauriDialogFilter[];
    }) => Promise<string | string[] | null>;
    ask?: (opts: { title?: string; kind?: string; message: string }) => Promise<boolean>;
  };
}

interface CinemaVueBridge {
  handlesConsole: boolean;
  handlesDetail?: boolean;
  setConsoleMode: (active: boolean) => void;
  setPlayingState?: (active: boolean) => void;
  openDetailModal?: (item: import('./api/cinema').ItemView) => void;
  setWallItems: (items: import('./api/cinema').ItemView[], total: number) => void;
  setWallSize: (size: 'large' | 'mid' | 'small') => void;
  setSelectMode: (on: boolean, selectedIds: string[]) => void;
  bumpCoverGen: () => void;
  retryMissingCovers: () => void;
  openPrivacyModal: () => void;
  openAiHubModal: () => void;
  openDoctorModal: () => void;
  openEcosystemModal: () => void;
  syncPrivacyLock: () => Promise<void>;
}

declare global {
  interface Window {
    __TAURI__?: TauriGlobal;
    __CINEMA_VUE__?: CinemaVueBridge;
    __CINEMA_LEGACY_ACTIONS__?: {
      onCardClick: (item: import('./api/cinema').ItemView) => void;
      onPlayItemDirect: (itemId: string, startMs: number, item?: import('./api/cinema').ItemView) => void;
      onExitConsole: () => void;
      onCardHoverStart: (item: import('./api/cinema').ItemView, cardEl: HTMLElement) => void;
      onCardHoverLeave: () => void;
      onToggleSelect: (itemId: string) => void;
      onPosterLoaded: (itemId: string) => void;
      closeLegacyModals?: () => boolean;
      openTagBrowse?: (label: string, value: string) => void;
      addItemToMulti?: (itemId: string) => void;
    };
  }
}

export {};
