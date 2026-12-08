import { computed, ref } from 'vue';

export type ThemeMode = 'light' | 'dark' | 'auto';
export type ResolvedTheme = 'light' | 'dark';

const STORAGE_KEY = 'cinema_theme_mode_v1';

function readInitialMode(): ThemeMode {
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (saved === 'light' || saved === 'dark' || saved === 'auto') {
      return saved;
    }
  } catch {
    /* ignore */
  }
  // 默认首次打开为「经典极简白」
  return 'light';
}

const themeMode = ref<ThemeMode>(readInitialMode());
const systemDark = ref<boolean>(
  typeof window !== 'undefined' && window.matchMedia
    ? window.matchMedia('(prefers-color-scheme: dark)').matches
    : false,
);

let initialized = false;

export const resolvedTheme = computed<ResolvedTheme>(() => {
  if (themeMode.value === 'auto') {
    return systemDark.value ? 'dark' : 'light';
  }
  return themeMode.value;
});

function applyToDom(theme: ResolvedTheme) {
  if (typeof document === 'undefined') return;
  const root = document.documentElement;
  root.setAttribute('data-theme', theme);
  root.style.colorScheme = theme;
}

export function initThemeSystem() {
  applyToDom(resolvedTheme.value);
  if (initialized || typeof window === 'undefined') return;
  initialized = true;
  if (window.matchMedia) {
    const mq = window.matchMedia('(prefers-color-scheme: dark)');
    const onChange = (e: MediaQueryListEvent) => {
      systemDark.value = e.matches;
      if (themeMode.value === 'auto') {
        applyToDom(resolvedTheme.value);
      }
    };
    mq.addEventListener?.('change', onChange);
  }
}

/**
 * 切换皮肤（支持从点击坐标发起的 View Transitions 圆形水波纹扩散动效）。
 */
export function setThemeMode(
  next: ThemeMode,
  origin?: { clientX: number; clientY: number } | MouseEvent,
) {
  const prevResolved = resolvedTheme.value;
  themeMode.value = next;
  try {
    localStorage.setItem(STORAGE_KEY, next);
  } catch {
    /* ignore */
  }
  const nextResolved = resolvedTheme.value;

  const reduceMotion =
    typeof window !== 'undefined' &&
    window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
  const startVT = (
    document as Document & {
      startViewTransition?: (cb: () => void) => { ready: Promise<void> };
    }
  ).startViewTransition;

  if (!reduceMotion && prevResolved !== nextResolved && typeof startVT === 'function') {
    const x = origin ? origin.clientX : window.innerWidth - 48;
    const y = origin ? origin.clientY : 26;
    const maxRadius = Math.hypot(
      Math.max(x, window.innerWidth - x),
      Math.max(y, window.innerHeight - y),
    );
    const transition = startVT.call(document, () => {
      applyToDom(nextResolved);
    });
    transition.ready
      .then(() => {
        document.documentElement.animate(
          {
            clipPath: [
              `circle(0px at ${x}px ${y}px)`,
              `circle(${Math.ceil(maxRadius)}px at ${x}px ${y}px)`,
            ],
          },
          {
            duration: 380,
            easing: 'cubic-bezier(0.22, 1, 0.36, 1)',
            pseudoElement: '::view-transition-new(root)',
          },
        );
      })
      .catch(() => {});
  } else {
    applyToDom(nextResolved);
  }
}

export function toggleQuickTheme(ev?: MouseEvent) {
  setThemeMode(resolvedTheme.value === 'light' ? 'dark' : 'light', ev);
}

export function useTheme() {
  initThemeSystem();
  return {
    themeMode,
    resolvedTheme,
    setThemeMode,
    toggleQuickTheme,
  };
}
