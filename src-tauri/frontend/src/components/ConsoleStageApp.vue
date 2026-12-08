<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import NiorLogo from '@/components/NiorLogo.vue';
import {
  assetUrl,
  cinemaApi,
  consoleApi,
  formatDuration,
  hueOf,
  v1Api,
  type DimensionView,
  type EnergyCurveView,
  type ItemDetailView,
  type ItemView,
  type RecommendItemView,
  type SimilarItemView,
  type SourceView,
  type TagUsageView,
} from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  play: [itemId: string, startMs: number, item?: ItemView];
  exit: [];
  toast: [msg: string];
}>();

type ConsoleSection = 'home' | 'continue' | 'library' | 'explore' | 'ai';
type FocusZone = 'rail' | 'hero' | 'shelf' | 'grid' | 'detail';

interface ShelfItem {
  id: string;
  title: string;
  hasPoster: boolean;
  durationMs: number | null;
  positionMs: number;
  resumePercent: number | null;
  watched: boolean;
  highlight?: string;
  rating?: number | null;
  code?: string | null;
  raw?: ItemView;
}

interface ShelfRow {
  id: string;
  title: string;
  subtitle?: string;
  wide?: boolean;
  items: ShelfItem[];
}

const navItems: Array<{ id: ConsoleSection | 'exit'; icon: string; label: string }> = [
  { id: 'home', icon: '🏠', label: '影院首页' },
  { id: 'continue', icon: '▶️', label: '继续观看' },
  { id: 'library', icon: '📚', label: '全部片库' },
  { id: 'explore', icon: '🏷️', label: '分类探索' },
  { id: 'ai', icon: '✨', label: 'AI 精选' },
  { id: 'exit', icon: '🖥️', label: '返回桌面' },
];

const activeSection = ref<ConsoleSection>('home');
const railExpanded = ref(false);
const railIndex = ref(0);
const focusZone = ref<FocusZone>('shelf');
const heroBtnIndex = ref(0);
const shelfRowIdx = ref(0);
const shelfColIdx = ref(0);
const gridIndex = ref(0);
const detailBtnIndex = ref(0);

// 数据集合
const loading = ref(false);
const totalLibrary = ref(0);
const recentItems = ref<ItemView[]>([]);
const continueItems = ref<ItemView[]>([]);
const topRatedItems = ref<ItemView[]>([]);
const randomItems = ref<ItemView[]>([]);
const recItems = ref<RecommendItemView[]>([]);
const recLoading = ref(false);
const recIsLlm = ref(false);

// 片库与探索筛选
const sources = ref<SourceView[]>([]);
const activeSourceId = ref<string | null>(null);
const libQuery = ref('');
const libSort = ref('recent_added');
const libItems = ref<ItemView[]>([]);
const libTotal = ref(0);

const dimensions = ref<DimensionView[]>([]);
const activeDimId = ref<string>('category');
const dimTags = ref<TagUsageView[]>([]);
const activeTagName = ref<string | null>(null);
const exploreItems = ref<ItemView[]>([]);

// 当前聚焦影片 & Hero 双层交叉淡化背景 & 高能曲线
const heroItem = ref<ShelfItem | null>(null);
const heroCurve = ref<EnergyCurveView | null>(null);
const heroBgA = ref('');
const heroBgB = ref('');
const heroBgActive = ref<'a' | 'b'>('a');
let lastBgId = '';

// 10-Foot 沉浸详情与相似推荐浮层
const detailOpen = ref(false);
const detailLoading = ref(false);
const detailData = ref<ItemDetailView | null>(null);
const detailSimilar = ref<SimilarItemView[]>([]);
const detailFocusZone = ref<'actions' | 'similar'>('actions');
const detailSimIdx = ref(0);

// 时钟与智能隐藏 HUD
const clockText = ref('');
let clockTimer: ReturnType<typeof setInterval> | null = null;
let heroTimer: ReturnType<typeof setTimeout> | null = null;

// Kodi Arctic Zephyr / Titan Bingie 风格：可自定义大屏首页货架顺序/显隐 + 电影推进动态剧幕
type HomeShelfKey = 'continue' | 'ai-rec' | 'recent' | 'top-rated' | 'discover';
interface ShelfPref {
  id: HomeShelfKey;
  label: string;
  enabled: boolean;
}
const DEFAULT_SHELF_PREFS: ShelfPref[] = [
  { id: 'continue', label: '继续观看', enabled: true },
  { id: 'ai-rec', label: '✨ AI 影评精选', enabled: true },
  { id: 'recent', label: '最近入库', enabled: true },
  { id: 'top-rated', label: '高分佳作', enabled: true },
  { id: 'discover', label: '漫游探索', enabled: true },
];
const CONSOLE_PREFS_KEY = 'nior.consoleShelves.v1';
const shelfPrefs = ref<ShelfPref[]>(loadShelfPrefs());
const ambientMotion = ref(true);
const customizeOpen = ref(false);
const heroOverview = ref('');
const heroSpecRes = ref('');
const overviewCache = new Map<string, { overview: string; res: string }>();
let dwellTimer: ReturnType<typeof setTimeout> | null = null;

function loadShelfPrefs(): ShelfPref[] {
  try {
    const raw = localStorage.getItem(CONSOLE_PREFS_KEY);
    if (!raw) return DEFAULT_SHELF_PREFS.map((p) => ({ ...p }));
    const parsed = JSON.parse(raw) as ShelfPref[];
    if (Array.isArray(parsed) && parsed.length === DEFAULT_SHELF_PREFS.length) {
      return parsed;
    }
  } catch {
    /* ignore */
  }
  return DEFAULT_SHELF_PREFS.map((p) => ({ ...p }));
}

function saveShelfPrefs() {
  try {
    localStorage.setItem(CONSOLE_PREFS_KEY, JSON.stringify(shelfPrefs.value));
  } catch {
    /* ignore */
  }
}

function toggleShelfPref(idx: number) {
  const row = shelfPrefs.value[idx];
  if (!row) return;
  row.enabled = !row.enabled;
  saveShelfPrefs();
}

function moveShelfPref(idx: number, delta: number) {
  const nextIdx = idx + delta;
  if (nextIdx < 0 || nextIdx >= shelfPrefs.value.length) return;
  const copy = shelfPrefs.value.slice();
  const [moved] = copy.splice(idx, 1);
  if (!moved) return;
  copy.splice(nextIdx, 0, moved);
  shelfPrefs.value = copy;
  saveShelfPrefs();
}

function resetShelfPrefs() {
  shelfPrefs.value = DEFAULT_SHELF_PREFS.map((p) => ({ ...p }));
  saveShelfPrefs();
}

watch(
  () => heroItem.value?.id,
  (id) => {
    if (dwellTimer) clearTimeout(dwellTimer);
    heroOverview.value = '';
    heroSpecRes.value = '';
    if (!id) return;
    const cached = overviewCache.get(id);
    if (cached) {
      heroOverview.value = cached.overview;
      heroSpecRes.value = cached.res;
      return;
    }
    dwellTimer = setTimeout(async () => {
      try {
        const d = await cinemaApi.itemDetail(id);
        const entry = {
          overview: d.overview || '',
          res: d.resolution || '',
        };
        overviewCache.set(id, entry);
        if (heroItem.value?.id === id) {
          heroOverview.value = entry.overview;
          heroSpecRes.value = entry.res;
        }
      } catch {
        /* ignore */
      }
    }, 900);
  },
);

function updateClock() {
  const d = new Date();
  clockText.value = `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

function toShelfItem(it: ItemView): ShelfItem {
  return {
    id: it.id,
    title: it.title,
    hasPoster: it.hasPoster,
    durationMs: it.durationMs,
    positionMs: it.positionMs,
    resumePercent: it.resumePercent,
    watched: it.watched,
    raw: it,
  };
}

function recToShelfItem(r: RecommendItemView): ShelfItem {
  return {
    id: r.itemId,
    title: r.title,
    hasPoster: r.hasPoster,
    durationMs: null,
    positionMs: 0,
    resumePercent: null,
    watched: false,
    highlight: r.highlight,
    rating: r.rating,
    code: r.code,
  };
}

const shelves = computed<ShelfRow[]>(() => {
  if (activeSection.value === 'home') {
    const builders: Record<HomeShelfKey, () => ShelfRow | null> = {
      continue: () =>
        continueItems.value.length
          ? {
              id: 'continue',
              title: '继续观看',
              subtitle: '上次看到一半的精彩片段',
              wide: true,
              items: continueItems.value.map(toShelfItem),
            }
          : null,
      'ai-rec': () =>
        recItems.value.length
          ? {
              id: 'ai-rec',
              title: '✨ AI 影评精选',
              subtitle: recIsLlm.value ? '大模型提炼高赞核心看点' : '智能热度与高赞精选',
              wide: true,
              items: recItems.value.map(recToShelfItem),
            }
          : null,
      recent: () =>
        recentItems.value.length
          ? {
              id: 'recent',
              title: '最近入库',
              subtitle: '最新加入 Nior 影院片库',
              items: recentItems.value.map(toShelfItem),
            }
          : null,
      'top-rated': () =>
        topRatedItems.value.length
          ? {
              id: 'top-rated',
              title: '高分佳作',
              subtitle: '口碑殿堂级珍藏',
              items: topRatedItems.value.map(toShelfItem),
            }
          : null,
      discover: () =>
        randomItems.value.length
          ? {
              id: 'discover',
              title: '漫游探索',
              subtitle: '随机发现被遗忘的好片',
              items: randomItems.value.map(toShelfItem),
            }
          : null,
    };

    const out: ShelfRow[] = [];
    for (const pref of shelfPrefs.value) {
      if (!pref.enabled) continue;
      const built = builders[pref.id]?.();
      if (built) out.push(built);
    }
    return out;
  }

  if (activeSection.value === 'continue') {
    return [
      {
        id: 'continue-all',
        title: '继续观看与最近观影',
        subtitle: '按最近观看时间排序',
        wide: true,
        items: continueItems.value.map(toShelfItem),
      },
    ];
  }

  if (activeSection.value === 'ai') {
    const out: ShelfRow[] = [];
    if (recItems.value.length) {
      out.push({
        id: 'ai-picks',
        title: '✨ AI 影评核心看点',
        subtitle: '点击或按回车立即进入剧幕详情',
        wide: true,
        items: recItems.value.map(recToShelfItem),
      });
    }
    if (detailSimilar.value.length) {
      out.push({
        id: 'ai-sim',
        title: '🔍 语义风格相似推荐',
        subtitle: '基于当前聚焦影片的 128 维向量匹配',
        items: detailSimilar.value.map((s) => toShelfItem(s.item)),
      });
    }
    return out;
  }

  return [];
});

const activeGridItems = computed<ShelfItem[]>(() => {
  if (activeSection.value === 'library') {
    return libItems.value.map(toShelfItem);
  }
  if (activeSection.value === 'explore') {
    return exploreItems.value.map(toShelfItem);
  }
  return [];
});

function setHeroFrom(item: ShelfItem | null) {
  if (!item) return;
  heroItem.value = item;
  if (heroTimer) clearTimeout(heroTimer);
  heroTimer = setTimeout(() => {
    updateBackdrop(item);
    void loadHeroEnergy(item.id);
  }, 60);
}

function updateBackdrop(item: ShelfItem) {
  if (item.id === lastBgId) return;
  lastBgId = item.id;
  const hue = hueOf(item.id);
  const bg = item.hasPoster
    ? `url("${assetUrl('poster', item.id)}")`
    : `radial-gradient(circle at 70% 30%, hsl(${hue}, 46%, 28%), hsl(${(hue + 38) % 360}, 42%, 10%))`;
  if (heroBgActive.value === 'a') {
    heroBgB.value = bg;
    heroBgActive.value = 'b';
  } else {
    heroBgA.value = bg;
    heroBgActive.value = 'a';
  }
}

async function loadHeroEnergy(itemId: string) {
  try {
    const c = await v1Api.getEnergyCurve(itemId, false);
    if (heroItem.value?.id === itemId) {
      heroCurve.value = c;
    }
  } catch {
    heroCurve.value = null;
  }
}

async function loadInitialData() {
  loading.value = true;
  try {
    const [recentRes, watchedRes, ratedRes, randRes, srcList, dimList] = await Promise.all([
      cinemaApi.searchItemsPaged({ text: '', filters: {}, sort: 'recent_added', sourceId: null }, 0, 28),
      cinemaApi.searchItemsPaged({ text: '', filters: {}, sort: 'last_watched', sourceId: null }, 0, 20),
      cinemaApi.searchItemsPaged({ text: '', filters: {}, sort: 'rating', sourceId: null }, 0, 24),
      cinemaApi.searchItemsPaged({ text: '', filters: {}, sort: 'random', sourceId: null }, 0, 20),
      consoleApi.listSources().catch(() => []),
      consoleApi.listDimensions().catch(() => []),
    ]);

    totalLibrary.value = recentRes.total;
    recentItems.value = recentRes.items;
    continueItems.value = watchedRes.items.filter((i) => i.positionMs > 5000 || i.watched);
    if (!continueItems.value.length) {
      continueItems.value = watchedRes.items.slice(0, 12);
    }
    topRatedItems.value = ratedRes.items;
    randomItems.value = randRes.items;
    sources.value = srcList;
    dimensions.value = dimList;
    libItems.value = recentRes.items;
    libTotal.value = recentRes.total;

    // 选定初始 Hero
    const firstShelf = shelves.value[0];
    if (firstShelf?.items[0]) {
      shelfRowIdx.value = 0;
      shelfColIdx.value = 0;
      setHeroFrom(firstShelf.items[0]);
    }

    // 异步拉取 AI 精选与分类标签，不阻塞首屏显现
    void loadRecommendations(false);
    if (dimList.length) {
      const preferred =
        dimList.find((d: DimensionView) => d.id === 'category' || d.id === 'actor') || dimList[0];
      activeDimId.value = preferred.id;
      void loadDimTags(preferred.id);
    }
  } catch (err) {
    emit('toast', `主机模式加载失败：${String(err)}`);
  } finally {
    loading.value = false;
  }
}

async function loadRecommendations(forceRefresh: boolean) {
  recLoading.value = true;
  try {
    const res = await consoleApi.recommendHighlights(12, forceRefresh);
    recItems.value = res.items || [];
    recIsLlm.value = !!res.llm;
    if (!heroItem.value && recItems.value[0]) {
      setHeroFrom(recToShelfItem(recItems.value[0]));
    }
  } catch {
    /* ignore */
  } finally {
    recLoading.value = false;
  }
}

async function refreshLibrary() {
  try {
    const res = await cinemaApi.searchItemsPaged(
      {
        text: libQuery.value.trim(),
        filters: {},
        sort: libSort.value,
        sourceId: activeSourceId.value,
      },
      0,
      90,
    );
    libItems.value = res.items;
    libTotal.value = res.total;
    gridIndex.value = 0;
    if (res.items[0]) setHeroFrom(toShelfItem(res.items[0]));
  } catch {
    /* ignore */
  }
}

async function loadDimTags(dimId: string) {
  activeDimId.value = dimId;
  activeTagName.value = null;
  try {
    const tags = await consoleApi.listDimensionTags(dimId);
    dimTags.value = tags.slice(0, 28);
    if (dimTags.value[0]) {
      await selectExploreTag(dimTags.value[0].name);
    } else {
      exploreItems.value = [];
    }
  } catch {
    dimTags.value = [];
  }
}

async function selectExploreTag(tagName: string) {
  activeTagName.value = tagName;
  try {
    const res = await cinemaApi.searchItemsPaged(
      {
        text: '',
        filters: { [activeDimId.value]: [tagName] },
        sort: 'rating',
        sourceId: null,
      },
      0,
      60,
    );
    exploreItems.value = res.items;
    gridIndex.value = 0;
    if (res.items[0]) setHeroFrom(toShelfItem(res.items[0]));
  } catch {
    exploreItems.value = [];
  }
}

function playItemNow(item: ShelfItem | null, jumpPeak = false) {
  if (!item) return;
  let startMs = 0;
  if (jumpPeak && heroCurve.value && heroCurve.value.itemId === item.id && heroCurve.value.peakMs > 0) {
    startMs = heroCurve.value.peakMs;
    emit('toast', `🔥 已空降高能峰值 ${formatDuration(startMs)}`);
  } else if (item.positionMs > 5000 && !item.watched) {
    startMs = item.positionMs;
  }
  detailOpen.value = false;
  emit('play', item.id, startMs, item.raw);
}

async function openDetail(item: ShelfItem | null) {
  if (!item) return;
  setHeroFrom(item);
  detailOpen.value = true;
  detailLoading.value = true;
  detailData.value = null;
  detailSimilar.value = [];
  detailFocusZone.value = 'actions';
  detailBtnIndex.value = 0;
  detailSimIdx.value = 0;
  focusZone.value = 'detail';
  try {
    const [det, sim] = await Promise.all([
      consoleApi.itemDetail(item.id).catch(() => null),
      v1Api.findSimilarItems(item.id, null, 12).catch(() => []),
    ]);
    detailData.value = det;
    detailSimilar.value = sim;
  } finally {
    detailLoading.value = false;
  }
}

function switchSection(sec: ConsoleSection | 'exit') {
  if (sec === 'exit') {
    emit('exit');
    return;
  }
  activeSection.value = sec;
  railExpanded.value = false;
  if (sec === 'library') {
    focusZone.value = 'grid';
    void refreshLibrary();
  } else if (sec === 'explore') {
    focusZone.value = 'grid';
    if (!exploreItems.value.length && dimTags.value[0]) {
      void selectExploreTag(dimTags.value[0].name);
    }
  } else {
    focusZone.value = 'shelf';
    shelfRowIdx.value = 0;
    shelfColIdx.value = 0;
    const first = shelves.value[0]?.items[0];
    if (first) setHeroFrom(first);
    if (sec === 'ai' && heroItem.value) {
      void v1Api
        .findSimilarItems(heroItem.value.id, null, 12)
        .then((s) => (detailSimilar.value = s))
        .catch(() => {});
    }
  }
}

function scrollFocusedCardIntoView() {
  void nextTick(() => {
    const el = document.querySelector<HTMLElement>('.c2-root .c2-card.focused');
    el?.scrollIntoView({ behavior: 'smooth', inline: 'center', block: 'nearest' });
  });
}

function onShelfHover(rIdx: number, cIdx: number, item: ShelfItem) {
  if (detailOpen.value) return;
  focusZone.value = 'shelf';
  shelfRowIdx.value = rIdx;
  shelfColIdx.value = cIdx;
  setHeroFrom(item);
}

function onGridHover(idx: number, item: ShelfItem) {
  if (detailOpen.value) return;
  focusZone.value = 'grid';
  gridIndex.value = idx;
  setHeroFrom(item);
}

// 统一 10-Foot 焦点键盘 / 手柄 / 手机遥控器引擎
function onKeyDown(ev: KeyboardEvent) {
  if (!props.visible) return;
  const target = ev.target as HTMLElement | null;
  if (target && (target.tagName === 'INPUT' || target.tagName === 'SELECT')) {
    if (ev.key === 'Escape') {
      target.blur();
      ev.preventDefault();
    }
    return;
  }

  const key = ev.key;
  const isUp = key === 'ArrowUp' || key === 'w' || key === 'W';
  const isDown = key === 'ArrowDown' || key === 's' || key === 'S';
  const isLeft = key === 'ArrowLeft' || key === 'a' || key === 'A';
  const isRight = key === 'ArrowRight' || key === 'd' || key === 'D';
  const isOk = key === 'Enter' || key === ' ';
  const isBack = key === 'Escape' || key === 'Backspace';

  if (!(isUp || isDown || isLeft || isRight || isOk || isBack)) return;
  ev.preventDefault();

  // 1. 详情浮层优先接管焦点
  if (detailOpen.value) {
    if (isBack) {
      detailOpen.value = false;
      focusZone.value = shelves.value.length ? 'shelf' : 'grid';
      return;
    }
    if (detailFocusZone.value === 'actions') {
      if (isLeft) detailBtnIndex.value = Math.max(0, detailBtnIndex.value - 1);
      else if (isRight) detailBtnIndex.value = Math.min(2, detailBtnIndex.value + 1);
      else if (isDown && detailSimilar.value.length) {
        detailFocusZone.value = 'similar';
        detailSimIdx.value = 0;
      } else if (isOk) {
        if (detailBtnIndex.value === 0) playItemNow(heroItem.value, false);
        else if (detailBtnIndex.value === 1) playItemNow(heroItem.value, true);
        else {
          detailOpen.value = false;
          focusZone.value = shelves.value.length ? 'shelf' : 'grid';
        }
      }
    } else {
      if (isUp) detailFocusZone.value = 'actions';
      else if (isLeft) detailSimIdx.value = Math.max(0, detailSimIdx.value - 1);
      else if (isRight) {
        detailSimIdx.value = Math.min(detailSimilar.value.length - 1, detailSimIdx.value + 1);
      } else if (isOk) {
        const picked = detailSimilar.value[detailSimIdx.value];
        if (picked) void openDetail(toShelfItem(picked.item));
      }
    }
    return;
  }

  // 2. 左侧自动展开光轨
  if (focusZone.value === 'rail') {
    if (isUp) railIndex.value = (railIndex.value - 1 + navItems.length) % navItems.length;
    else if (isDown) railIndex.value = (railIndex.value + 1) % navItems.length;
    else if (isRight || isBack) {
      railExpanded.value = false;
      focusZone.value = shelves.value.length ? 'shelf' : 'grid';
    } else if (isOk) {
      switchSection(navItems[railIndex.value].id);
    }
    return;
  }

  // 3. 顶部 Hero 行动胶囊区
  if (focusZone.value === 'hero') {
    if (isLeft) {
      if (heroBtnIndex.value === 0) {
        focusZone.value = 'rail';
        railExpanded.value = true;
      } else {
        heroBtnIndex.value -= 1;
      }
    } else if (isRight) {
      heroBtnIndex.value = Math.min(2, heroBtnIndex.value + 1);
    } else if (isDown) {
      focusZone.value = shelves.value.length ? 'shelf' : 'grid';
      scrollFocusedCardIntoView();
    } else if (isOk) {
      if (heroBtnIndex.value === 0) playItemNow(heroItem.value, false);
      else if (heroBtnIndex.value === 1) playItemNow(heroItem.value, true);
      else void openDetail(heroItem.value);
    } else if (isBack) {
      emit('exit');
    }
    return;
  }

  // 4. 水平聚焦横排 Shelves
  if (focusZone.value === 'shelf') {
    const rows = shelves.value;
    if (!rows.length) {
      focusZone.value = 'rail';
      railExpanded.value = true;
      return;
    }
    const row = rows[shelfRowIdx.value] || rows[0];
    if (isLeft) {
      if (shelfColIdx.value === 0) {
        focusZone.value = 'rail';
        railExpanded.value = true;
      } else {
        shelfColIdx.value -= 1;
        setHeroFrom(row.items[shelfColIdx.value]);
        scrollFocusedCardIntoView();
      }
    } else if (isRight) {
      if (shelfColIdx.value < row.items.length - 1) {
        shelfColIdx.value += 1;
        setHeroFrom(row.items[shelfColIdx.value]);
        scrollFocusedCardIntoView();
      }
    } else if (isUp) {
      if (shelfRowIdx.value === 0) {
        focusZone.value = 'hero';
        heroBtnIndex.value = 0;
      } else {
        shelfRowIdx.value -= 1;
        const prevRow = rows[shelfRowIdx.value];
        shelfColIdx.value = Math.min(shelfColIdx.value, Math.max(0, prevRow.items.length - 1));
        setHeroFrom(prevRow.items[shelfColIdx.value]);
        scrollFocusedCardIntoView();
      }
    } else if (isDown) {
      if (shelfRowIdx.value < rows.length - 1) {
        shelfRowIdx.value += 1;
        const nextRow = rows[shelfRowIdx.value];
        shelfColIdx.value = Math.min(shelfColIdx.value, Math.max(0, nextRow.items.length - 1));
        setHeroFrom(nextRow.items[shelfColIdx.value]);
        scrollFocusedCardIntoView();
      }
    } else if (isOk) {
      const focused = row.items[shelfColIdx.value];
      if (focused) void openDetail(focused);
    } else if (isBack) {
      emit('exit');
    }
    return;
  }

  // 5. 大屏网格（全部片库 / 分类探索）
  if (focusZone.value === 'grid') {
    const list = activeGridItems.value;
    const cols = 5;
    if (!list.length) {
      focusZone.value = 'rail';
      railExpanded.value = true;
      return;
    }
    if (isLeft) {
      if (gridIndex.value % cols === 0) {
        focusZone.value = 'rail';
        railExpanded.value = true;
      } else {
        gridIndex.value = Math.max(0, gridIndex.value - 1);
        setHeroFrom(list[gridIndex.value]);
        scrollFocusedCardIntoView();
      }
    } else if (isRight) {
      gridIndex.value = Math.min(list.length - 1, gridIndex.value + 1);
      setHeroFrom(list[gridIndex.value]);
      scrollFocusedCardIntoView();
    } else if (isUp) {
      if (gridIndex.value < cols) {
        focusZone.value = 'hero';
        heroBtnIndex.value = 0;
      } else {
        gridIndex.value -= cols;
        setHeroFrom(list[gridIndex.value]);
        scrollFocusedCardIntoView();
      }
    } else if (isDown) {
      gridIndex.value = Math.min(list.length - 1, gridIndex.value + cols);
      setHeroFrom(list[gridIndex.value]);
      scrollFocusedCardIntoView();
    } else if (isOk) {
      const focused = list[gridIndex.value];
      if (focused) void openDetail(focused);
    } else if (isBack) {
      switchSection('home');
    }
  }
}

watch(
  () => props.visible,
  (show) => {
    if (show) {
      updateClock();
      if (!clockTimer) clockTimer = setInterval(updateClock, 15_000);
      detailOpen.value = false;
      activeSection.value = 'home';
      focusZone.value = 'shelf';
      railExpanded.value = false;
      void loadInitialData();
    } else {
      if (clockTimer) {
        clearInterval(clockTimer);
        clockTimer = null;
      }
    }
  },
  { immediate: true },
);

onMounted(() => {
  window.addEventListener('keydown', onKeyDown);
});

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeyDown);
  if (clockTimer) clearInterval(clockTimer);
  if (heroTimer) clearTimeout(heroTimer);
  if (dwellTimer) clearTimeout(dwellTimer);
});
</script>

<template>
  <Transition name="cinema-fade">
    <div v-if="visible" class="c2-root" role="application" aria-label="Nior 主机模式 2.0">
      <!-- 全出血双层交叉淡化电影剧幕背景（支持 Ken-Burns 缓慢电影推进感） -->
      <div class="c2-backdrop" :class="{ kenburns: ambientMotion }" aria-hidden="true">
        <div
          class="c2-bg-layer"
          :class="{ on: heroBgActive === 'a' }"
          :style="{ backgroundImage: heroBgA }"
        />
        <div
          class="c2-bg-layer"
          :class="{ on: heroBgActive === 'b' }"
          :style="{ backgroundImage: heroBgB }"
        />
        <div class="c2-vignette" />
      </div>

      <!-- 左侧 64px 自动展开光轨（Netflix TV / PS5 / Kodi Arctic Fuse 2） -->
      <aside
        class="c2-rail"
        :class="{ expanded: railExpanded || focusZone === 'rail' }"
        @mouseenter="railExpanded = true"
        @mouseleave="if (focusZone !== 'rail') railExpanded = false;"
      >
        <div class="c2-rail-brand">
          <NiorLogo :size="30" :badge="true" />
          <div class="c2-rail-brand-txt">
            <div class="c2-brand-name">NIOR</div>
            <div class="c2-brand-sub">CONSOLE 2.0</div>
          </div>
        </div>

        <nav class="c2-rail-nav">
          <button
            v-for="(nav, idx) in navItems"
            :key="nav.id"
            type="button"
            class="c2-rail-btn"
            :class="{
              active: activeSection === nav.id,
              focused: focusZone === 'rail' && railIndex === idx,
            }"
            @click="switchSection(nav.id)"
            @mouseenter="railIndex = idx"
          >
            <span class="c2-rail-ico">{{ nav.icon }}</span>
            <span class="c2-rail-lbl">{{ nav.label }}</span>
          </button>
        </nav>

        <div class="c2-rail-foot">
          <span class="c2-rail-stat">{{ totalLibrary }} 部</span>
        </div>
      </aside>

      <!-- 右侧沉浸舞台 -->
      <div class="c2-stage">
        <!-- 右上角极简大屏状态浮标 -->
        <header class="c2-hud-top">
          <div class="c2-hud-pill">
            <span class="c2-rec-dot" />
            <span>NIOR CINEMA</span>
            <span class="c2-sep">·</span>
            <span>{{ totalLibrary }} 部影片</span>
          </div>
          <button
            type="button"
            class="c2-mini-btn"
            title="自定义大屏首页货架顺序与电影剧幕动效（Kodi Widgets 风格）"
            @click="customizeOpen = !customizeOpen"
          >
            🎛 自定义货架
          </button>
          <div class="c2-hud-clock">{{ clockText }}</div>
        </header>

        <!-- Kodi 风格大屏货架自定义浮层 -->
        <div v-if="customizeOpen" class="c2-custom-panel">
          <div style="display: flex; align-items: center; justify-content: space-between; margin-bottom: 10px">
            <strong style="font-size: 13.5px">🎛 自定义首页大屏货架</strong>
            <button type="button" class="c2-mini-btn" @click="customizeOpen = false">完成</button>
          </div>
          <div class="c2-custom-list">
            <div v-for="(p, idx) in shelfPrefs" :key="p.id" class="c2-custom-row">
              <label style="display: flex; align-items: center; gap: 8px; flex: 1; cursor: pointer">
                <input type="checkbox" :checked="p.enabled" @change="toggleShelfPref(idx)" />
                <span>{{ p.label }}</span>
              </label>
              <button type="button" class="c2-ord-btn" :disabled="idx === 0" @click="moveShelfPref(idx, -1)">↑</button>
              <button type="button" class="c2-ord-btn" :disabled="idx === shelfPrefs.length - 1" @click="moveShelfPref(idx, 1)">↓</button>
            </div>
          </div>
          <label style="display: flex; align-items: center; gap: 8px; margin-top: 10px; font-size: 12px; color: #b8c2d6; cursor: pointer">
            <input v-model="ambientMotion" type="checkbox" />
            <span>启用剧幕 Ken-Burns 电影推进动效</span>
          </label>
          <div style="margin-top: 10px; display: flex; justify-content: flex-end">
            <button type="button" class="c2-mini-btn" @click="resetShelfPrefs">恢复默认顺序</button>
          </div>
        </div>

        <!-- 顶部 52vh 电影巨幕 Hero Spotlight -->
        <section class="c2-hero">
          <Transition name="cinema-fade" mode="out-in">
            <div v-if="heroItem" :key="heroItem.id" class="c2-hero-content">
              <div class="c2-hero-badges">
                <span v-if="heroSpecRes" class="c2-chip blue">{{ heroSpecRes }}</span>
                <span v-if="heroItem.code" class="c2-chip accent">{{ heroItem.code }}</span>
                <span v-if="heroItem.rating" class="c2-chip gold">★ {{ heroItem.rating.toFixed(1) }}</span>
                <span v-if="heroItem.durationMs" class="c2-chip">{{ formatDuration(heroItem.durationMs) }}</span>
                <span v-if="heroItem.resumePercent" class="c2-chip blue">
                  已看 {{ heroItem.resumePercent }}%
                </span>
                <span
                  v-if="heroCurve && heroCurve.itemId === heroItem.id && heroCurve.peakMs > 0"
                  class="c2-chip fire"
                >
                  🔥 高能 {{ formatDuration(heroCurve.peakMs) }}
                </span>
              </div>

              <h1 class="c2-hero-title">{{ heroItem.title }}</h1>

              <p v-if="heroItem.highlight" class="c2-hero-highlight">
                ✨ {{ heroItem.highlight }}
              </p>
              <p v-else-if="heroOverview" class="c2-hero-overview">
                {{ heroOverview }}
              </p>

              <div class="c2-hero-actions">
                <button
                  type="button"
                  class="c2-cta primary"
                  :class="{ focused: focusZone === 'hero' && heroBtnIndex === 0 }"
                  @click="playItemNow(heroItem, false)"
                >
                  <span>▶</span>
                  <span>{{ heroItem.resumePercent ? `继续观看 (${heroItem.resumePercent}%)` : '立即播放' }}</span>
                </button>
                <button
                  type="button"
                  class="c2-cta fire"
                  :class="{ focused: focusZone === 'hero' && heroBtnIndex === 1 }"
                  :disabled="!heroCurve || heroCurve.itemId !== heroItem.id"
                  @click="playItemNow(heroItem, true)"
                >
                  <span>🔥</span>
                  <span>空降高能片段</span>
                </button>
                <button
                  type="button"
                  class="c2-cta"
                  :class="{ focused: focusZone === 'hero' && heroBtnIndex === 2 }"
                  @click="openDetail(heroItem)"
                >
                  <span>ℹ</span>
                  <span>详情与相似</span>
                </button>
              </div>
            </div>
          </Transition>
        </section>

        <!-- 下半区：水平聚焦横排 Shelves（首页 / 继续观看 / AI 精选） -->
        <section v-if="shelves.length" class="c2-shelves">
          <div v-for="(row, rIdx) in shelves" :key="row.id" class="c2-shelf">
            <div class="c2-shelf-head">
              <div>
                <h2 class="c2-shelf-title">{{ row.title }}</h2>
                <span v-if="row.subtitle" class="c2-shelf-sub">{{ row.subtitle }}</span>
              </div>
              <button
                v-if="row.id === 'ai-rec' || row.id === 'ai-picks'"
                type="button"
                class="c2-mini-btn"
                :disabled="recLoading"
                @click="loadRecommendations(true)"
              >
                {{ recLoading ? '提炼中...' : '↻ 换一批 AI 精选' }}
              </button>
            </div>

            <div class="c2-row">
              <button
                v-for="(item, cIdx) in row.items"
                :key="`${row.id}-${item.id}`"
                type="button"
                class="c2-card"
                :class="{
                  wide: row.wide,
                  focused: focusZone === 'shelf' && shelfRowIdx === rIdx && shelfColIdx === cIdx,
                }"
                @mouseenter="onShelfHover(rIdx, cIdx, item)"
                @click="openDetail(item)"
              >
                <div
                  class="c2-card-img"
                  :style="{
                    background: `linear-gradient(155deg, hsl(${hueOf(item.id)}, 44%, 26%), hsl(${(hueOf(item.id) + 40) % 360}, 38%, 12%))`,
                  }"
                >
                  <img
                    v-if="item.hasPoster"
                    :src="assetUrl('thumb', item.id)"
                    :alt="item.title"
                    loading="lazy"
                    decoding="async"
                  />
                  <span v-if="item.durationMs" class="c2-card-dur">
                    {{ formatDuration(item.durationMs) }}
                  </span>
                  <div v-if="item.resumePercent && item.resumePercent > 0" class="c2-card-prog">
                    <div :style="{ width: `${Math.min(100, item.resumePercent)}%` }" />
                  </div>
                </div>
                <div class="c2-card-meta">
                  <div class="c2-card-title">{{ item.title }}</div>
                  <div v-if="item.highlight" class="c2-card-hl">{{ item.highlight }}</div>
                </div>
              </button>
            </div>
          </div>
        </section>

        <!-- 下半区：全部片库 / 分类探索大屏网格 -->
        <section v-else class="c2-grid-wrap">
          <!-- 片库筛选条 -->
          <div v-if="activeSection === 'library'" class="c2-toolbar">
            <input
              v-model="libQuery"
              type="text"
              class="c2-search"
              placeholder="搜索片名、番号或标签..."
              @keydown.enter="refreshLibrary"
            />
            <select v-model="libSort" class="c2-select" @change="refreshLibrary">
              <option value="recent_added">最近添加</option>
              <option value="rating">评分最高</option>
              <option value="year">年份最新</option>
              <option value="last_watched">最近观看</option>
              <option value="random">随机探索</option>
            </select>
            <div class="c2-pills">
              <button
                type="button"
                class="c2-pill"
                :class="{ on: activeSourceId === null }"
                @click="activeSourceId = null; refreshLibrary();"
              >
                全部源 ({{ totalLibrary }})
              </button>
              <button
                v-for="s in sources"
                :key="s.id"
                type="button"
                class="c2-pill"
                :class="{ on: activeSourceId === s.id }"
                @click="activeSourceId = s.id; refreshLibrary();"
              >
                {{ s.name }} ({{ s.itemCount }})
              </button>
            </div>
          </div>

          <!-- 分类探索维度条 -->
          <div v-if="activeSection === 'explore'" class="c2-toolbar">
            <div class="c2-pills">
              <button
                v-for="d in dimensions"
                :key="d.id"
                type="button"
                class="c2-pill"
                :class="{ on: activeDimId === d.id }"
                @click="loadDimTags(d.id)"
              >
                {{ d.label }}
              </button>
            </div>
            <div class="c2-pills" style="margin-top: 8px">
              <button
                v-for="t in dimTags"
                :key="t.id"
                type="button"
                class="c2-pill sub"
                :class="{ on: activeTagName === t.name }"
                @click="selectExploreTag(t.name)"
              >
                {{ t.name }} · {{ t.count }}
              </button>
            </div>
          </div>

          <div class="c2-grid">
            <button
              v-for="(item, idx) in activeGridItems"
              :key="item.id"
              type="button"
              class="c2-card"
              :class="{ focused: focusZone === 'grid' && gridIndex === idx }"
              @mouseenter="onGridHover(idx, item)"
              @click="openDetail(item)"
            >
              <div
                class="c2-card-img"
                :style="{
                  background: `linear-gradient(155deg, hsl(${hueOf(item.id)}, 44%, 26%), hsl(${(hueOf(item.id) + 40) % 360}, 38%, 12%))`,
                }"
              >
                <img
                  v-if="item.hasPoster"
                  :src="assetUrl('thumb', item.id)"
                  :alt="item.title"
                  loading="lazy"
                />
                <span v-if="item.durationMs" class="c2-card-dur">
                  {{ formatDuration(item.durationMs) }}
                </span>
              </div>
              <div class="c2-card-meta">
                <div class="c2-card-title">{{ item.title }}</div>
              </div>
            </button>
          </div>
        </section>

        <!-- 底部极简大屏操作指引 -->
        <footer class="c2-footer">
          <span class="c2-foot-brand">
            <span class="c2-rec-dot" />
            <span>Nior · 主机模式 2.0</span>
          </span>
          <div class="c2-foot-keys">
            <span><kbd>↑↓←→</kbd> 移动焦点</span>
            <span><kbd>←</kbd> 展开导航轨</span>
            <span><kbd>Enter</kbd> 详情 / 播放</span>
            <span><kbd>Esc</kbd> 返回</span>
            <span><kbd>F10</kbd> 切回桌面</span>
          </div>
        </footer>
      </div>

      <!-- 10-Foot 沉浸剧幕详情与相似推荐浮层 -->
      <Transition name="cinema-modal">
        <div v-if="detailOpen && heroItem" class="c2-detail-mask" @click.self="detailOpen = false">
          <div class="c2-detail-sheet">
            <div class="c2-detail-top">
              <div class="c2-detail-poster">
                <img
                  v-if="heroItem.hasPoster"
                  :src="assetUrl('poster', heroItem.id)"
                  :alt="heroItem.title"
                />
              </div>
              <div class="c2-detail-info">
                <div class="c2-hero-badges">
                  <span v-if="detailData?.code" class="c2-chip accent">{{ detailData.code }}</span>
                  <span v-if="detailData?.releaseDate" class="c2-chip">{{ detailData.releaseDate }}</span>
                  <span v-if="detailData?.rating" class="c2-chip gold">★ {{ detailData.rating.toFixed(1) }}</span>
                  <span v-if="detailData?.durationMs" class="c2-chip">
                    {{ formatDuration(detailData.durationMs) }}
                  </span>
                </div>
                <h2>{{ detailData?.title || heroItem.title }}</h2>
                <div v-if="detailData?.actors?.length" class="c2-detail-tags">
                  <span class="c2-tag-lbl">演员</span>
                  <span v-for="a in detailData.actors.slice(0, 6)" :key="a" class="c2-chip">{{ a }}</span>
                </div>
                <div v-if="detailData?.categories?.length" class="c2-detail-tags">
                  <span class="c2-tag-lbl">分类</span>
                  <span v-for="c in detailData.categories.slice(0, 8)" :key="c" class="c2-chip">{{ c }}</span>
                </div>
                <p v-if="heroItem.highlight" class="c2-hero-highlight" style="margin: 8px 0">
                  ✨ {{ heroItem.highlight }}
                </p>

                <div class="c2-hero-actions" style="margin-top: 16px">
                  <button
                    type="button"
                    class="c2-cta primary"
                    :class="{ focused: detailFocusZone === 'actions' && detailBtnIndex === 0 }"
                    @click="playItemNow(heroItem, false)"
                  >
                    ▶ {{ heroItem.resumePercent ? `继续观看 (${heroItem.resumePercent}%)` : '立即播放' }}
                  </button>
                  <button
                    type="button"
                    class="c2-cta fire"
                    :class="{ focused: detailFocusZone === 'actions' && detailBtnIndex === 1 }"
                    :disabled="!heroCurve || heroCurve.itemId !== heroItem.id"
                    @click="playItemNow(heroItem, true)"
                  >
                    🔥 空降高能
                  </button>
                  <button
                    type="button"
                    class="c2-cta"
                    :class="{ focused: detailFocusZone === 'actions' && detailBtnIndex === 2 }"
                    @click="detailOpen = false"
                  >
                    ✕ 关闭
                  </button>
                </div>
              </div>
            </div>

            <div v-if="detailSimilar.length" class="c2-detail-sim">
              <div class="c2-shelf-title" style="font-size: 14px; margin-bottom: 10px">
                🔍 风格相似推荐（128 维语义匹配）
              </div>
              <div class="c2-row">
                <button
                  v-for="(sim, idx) in detailSimilar"
                  :key="sim.item.id"
                  type="button"
                  class="c2-card small"
                  :class="{ focused: detailFocusZone === 'similar' && detailSimIdx === idx }"
                  @click="openDetail(toShelfItem(sim.item))"
                >
                  <div class="c2-card-img">
                    <img
                      v-if="sim.item.hasPoster"
                      :src="assetUrl('thumb', sim.item.id)"
                      :alt="sim.item.title"
                      loading="lazy"
                    />
                    <span class="c2-card-dur">{{ Math.round(sim.score * 100) }}%</span>
                  </div>
                  <div class="c2-card-meta">
                    <div class="c2-card-title">{{ sim.item.title }}</div>
                  </div>
                </button>
              </div>
            </div>
          </div>
        </div>
      </Transition>
    </div>
  </Transition>
</template>

<style scoped>
.c2-root {
  position: fixed;
  inset: 0;
  z-index: 8500;
  background: #07080c;
  color: #f8fafc;
  display: flex;
  overflow: hidden;
  user-select: none;
  color-scheme: dark;
}

/* 双层交叉淡化全出血电影背景 */
.c2-backdrop {
  position: absolute;
  inset: 0;
  overflow: hidden;
  pointer-events: none;
}
.c2-bg-layer {
  position: absolute;
  inset: -4%;
  background-size: cover;
  background-position: center 22%;
  opacity: 0;
  transform: scale(1.06);
  filter: saturate(1.12);
  transition: opacity 0.65s cubic-bezier(0.22, 1, 0.36, 1), transform 8s ease-out;
}
.c2-bg-layer.on {
  opacity: 0.56;
  transform: scale(1.01);
}
.c2-vignette {
  position: absolute;
  inset: 0;
  background:
    linear-gradient(90deg, rgba(7, 8, 12, 0.94) 0%, rgba(7, 8, 12, 0.62) 44%, rgba(7, 8, 12, 0.25) 100%),
    linear-gradient(180deg, rgba(7, 8, 12, 0.32) 0%, rgba(7, 8, 12, 0.14) 36%, rgba(7, 8, 12, 0.96) 76%, #07080c 100%);
}

/* 左侧自动展开光轨 */
.c2-rail {
  position: relative;
  z-index: 20;
  width: 68px;
  flex: none;
  padding: 20px 10px 18px;
  background: rgba(10, 12, 18, 0.72);
  backdrop-filter: blur(28px) saturate(160%);
  border-right: 1px solid rgba(255, 255, 255, 0.08);
  display: flex;
  flex-direction: column;
  gap: 18px;
  transition: width 0.3s cubic-bezier(0.22, 1, 0.36, 1), background-color 0.24s ease;
  overflow: hidden;
}
.c2-rail.expanded {
  width: 218px;
  background: rgba(12, 14, 22, 0.92);
  box-shadow: 24px 0 60px rgba(0, 0, 0, 0.65);
}
.c2-rail-brand {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 0 8px;
  white-space: nowrap;
}
.c2-rail-brand-txt {
  opacity: 0;
  transition: opacity 0.2s ease;
}
.c2-rail.expanded .c2-rail-brand-txt {
  opacity: 1;
}
.c2-brand-name {
  font-size: 16px;
  font-weight: 800;
  letter-spacing: 0.2em;
}
.c2-brand-sub {
  font-size: 10px;
  letter-spacing: 0.16em;
  color: rgba(248, 250, 252, 0.5);
}
.c2-rail-nav {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.c2-rail-btn {
  height: 44px;
  padding: 0 13px;
  border: 1px solid transparent;
  border-radius: 12px;
  background: transparent;
  color: rgba(248, 250, 252, 0.68);
  display: flex;
  align-items: center;
  gap: 14px;
  white-space: nowrap;
  cursor: pointer;
  transition: all 0.2s cubic-bezier(0.32, 1.25, 0.48, 1);
}
.c2-rail-btn:hover,
.c2-rail-btn.active {
  background: rgba(255, 255, 255, 0.1);
  color: #ffffff;
}
.c2-rail-btn.focused {
  background: #ffffff;
  color: #0b0c10;
  font-weight: 700;
  transform: scale(1.03);
  box-shadow: 0 8px 24px rgba(255, 255, 255, 0.22);
}
.c2-rail-ico {
  font-size: 18px;
  width: 22px;
  text-align: center;
  flex: none;
}
.c2-rail-lbl {
  font-size: 14px;
  opacity: 0;
  transition: opacity 0.18s ease;
}
.c2-rail.expanded .c2-rail-lbl {
  opacity: 1;
}
.c2-rail-foot {
  margin-top: auto;
  padding: 8px 10px;
  font-size: 11px;
  color: rgba(248, 250, 252, 0.42);
  white-space: nowrap;
}

/* 右侧主舞台 */
.c2-stage {
  position: relative;
  z-index: 10;
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.c2-hud-top {
  position: absolute;
  top: 20px;
  right: 32px;
  z-index: 15;
  display: flex;
  align-items: center;
  gap: 14px;
}
.c2-hud-pill {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 6px 14px;
  border-radius: 999px;
  background: rgba(15, 18, 28, 0.55);
  backdrop-filter: blur(18px);
  border: 1px solid rgba(255, 255, 255, 0.12);
  font-size: 12px;
  letter-spacing: 0.08em;
  color: rgba(248, 250, 252, 0.85);
}
.c2-rec-dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: #ef4444;
  box-shadow: 0 0 10px rgba(239, 68, 68, 0.9);
  display: inline-block;
}
.c2-hud-clock {
  font-family: ui-monospace, Consolas, monospace;
  font-size: 18px;
  font-weight: 600;
  letter-spacing: 0.06em;
  color: rgba(248, 250, 252, 0.92);
}

/* 顶部电影巨幕 Hero */
.c2-hero {
  flex: none;
  min-height: 44vh;
  max-height: 48vh;
  padding: 44px 48px 18px;
  display: flex;
  align-items: flex-end;
}
.c2-hero-content {
  max-width: 780px;
}
.c2-hero-badges {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-bottom: 12px;
}
.c2-chip {
  padding: 4px 11px;
  border-radius: 999px;
  font-size: 12px;
  font-weight: 600;
  background: rgba(255, 255, 255, 0.12);
  backdrop-filter: blur(10px);
  border: 1px solid rgba(255, 255, 255, 0.12);
  color: #f1f5f9;
}
.c2-chip.accent {
  background: rgba(239, 68, 68, 0.22);
  border-color: rgba(239, 68, 68, 0.45);
  color: #fecaca;
}
.c2-chip.gold {
  background: rgba(245, 185, 66, 0.2);
  border-color: rgba(245, 185, 66, 0.42);
  color: #fde68a;
}
.c2-chip.blue {
  background: rgba(94, 155, 255, 0.22);
  border-color: rgba(94, 155, 255, 0.45);
  color: #bfdbfe;
}
.c2-chip.fire {
  background: rgba(249, 115, 22, 0.24);
  border-color: rgba(249, 115, 22, 0.5);
  color: #fed7aa;
}
.c2-hero-title {
  margin: 0;
  font-size: clamp(24px, 3vw, 40px);
  font-weight: 800;
  line-height: 1.18;
  letter-spacing: -0.01em;
  text-shadow: 0 6px 28px rgba(0, 0, 0, 0.65);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.c2-hero-highlight {
  margin: 12px 0 0;
  padding: 9px 14px;
  border-radius: 12px;
  background: rgba(255, 255, 255, 0.08);
  backdrop-filter: blur(16px);
  border: 1px solid rgba(255, 255, 255, 0.12);
  font-size: 13.5px;
  line-height: 1.5;
  color: rgba(248, 250, 252, 0.92);
}
.c2-hero-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  margin-top: 18px;
}
.c2-cta {
  height: 44px;
  padding: 0 22px;
  border-radius: 999px;
  border: 1px solid rgba(255, 255, 255, 0.18);
  background: rgba(255, 255, 255, 0.12);
  backdrop-filter: blur(18px);
  color: #ffffff;
  font-size: 14px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
  transition: transform 0.22s cubic-bezier(0.32, 1.28, 0.48, 1), background-color 0.18s ease, box-shadow 0.22s ease;
}
.c2-cta:disabled {
  opacity: 0.36;
  cursor: default;
}
.c2-cta.primary {
  background: #ffffff;
  color: #0b0c10;
  border-color: #ffffff;
}
.c2-cta.fire:not(:disabled) {
  background: rgba(249, 115, 22, 0.22);
  border-color: rgba(249, 115, 22, 0.55);
  color: #ffedd5;
}
.c2-cta:hover:not(:disabled),
.c2-cta.focused:not(:disabled) {
  transform: scale(1.06) translateY(-2px);
  box-shadow: 0 0 0 3px rgba(255, 255, 255, 0.45), 0 14px 36px rgba(0, 0, 0, 0.55);
}

/* 底部水平聚焦横排 Shelves */
.c2-shelves,
.c2-grid-wrap {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 12px 48px 34px;
  display: flex;
  flex-direction: column;
  gap: 24px;
}
.c2-shelf-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  margin-bottom: 12px;
}
.c2-shelf-title {
  margin: 0;
  font-size: 17px;
  font-weight: 700;
  display: inline-block;
  margin-right: 10px;
}
.c2-shelf-sub {
  font-size: 12px;
  color: rgba(248, 250, 252, 0.48);
}
.c2-mini-btn {
  height: 30px;
  padding: 0 12px;
  border-radius: 999px;
  border: 1px solid rgba(255, 255, 255, 0.16);
  background: rgba(255, 255, 255, 0.08);
  color: #e2e8f0;
  font-size: 12px;
  cursor: pointer;
}
.c2-row {
  display: flex;
  gap: 18px;
  overflow-x: auto;
  padding: 12px 6px 18px;
  scrollbar-width: none;
}
.c2-row::-webkit-scrollbar {
  display: none;
}

/* 3D 发光聚焦海报卡 */
.c2-card {
  flex: none;
  width: 224px;
  padding: 0;
  border: 1px solid rgba(255, 255, 255, 0.1);
  border-radius: 16px;
  background: rgba(20, 23, 34, 0.82);
  overflow: hidden;
  text-align: left;
  cursor: pointer;
  transition:
    transform 0.28s cubic-bezier(0.32, 1.28, 0.48, 1),
    box-shadow 0.28s ease,
    border-color 0.2s ease;
}
.c2-card.wide {
  width: 288px;
}
.c2-card.small {
  width: 178px;
}
.c2-card.focused,
.c2-card:hover {
  transform: scale(1.075) translateY(-6px);
  border-color: rgba(255, 255, 255, 0.92);
  box-shadow:
    0 0 0 2.5px rgba(255, 255, 255, 0.85),
    0 24px 48px rgba(0, 0, 0, 0.8),
    0 0 32px rgba(239, 68, 68, 0.18);
  z-index: 4;
}
.c2-card-img {
  position: relative;
  width: 100%;
  aspect-ratio: 16 / 10;
  overflow: hidden;
}
.c2-card-img img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.c2-card-dur {
  position: absolute;
  right: 8px;
  bottom: 8px;
  padding: 2px 7px;
  border-radius: 6px;
  background: rgba(0, 0, 0, 0.72);
  font-size: 11px;
  font-family: ui-monospace, Consolas, monospace;
  color: #f8fafc;
}
.c2-card-prog {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  height: 3.5px;
  background: rgba(0, 0, 0, 0.45);
}
.c2-card-prog > div {
  height: 100%;
  background: linear-gradient(90deg, #ef4444, #f59e0b);
}
.c2-card-meta {
  padding: 10px 12px 12px;
}
.c2-card-title {
  font-size: 13.5px;
  font-weight: 600;
  color: #f8fafc;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.c2-card-hl {
  margin-top: 4px;
  font-size: 11.5px;
  color: rgba(248, 250, 252, 0.6);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

/* 全部片库 / 探索网格 */
.c2-toolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
}
.c2-search {
  width: 300px;
  height: 38px;
  padding: 0 16px;
  border-radius: 999px;
  border: 1px solid rgba(255, 255, 255, 0.16);
  background: rgba(255, 255, 255, 0.08);
  color: #ffffff;
  font-size: 13.5px;
  outline: none;
}
.c2-select {
  height: 38px;
  padding: 0 12px;
  border-radius: 999px;
  border: 1px solid rgba(255, 255, 255, 0.16);
  background: rgba(20, 23, 34, 0.9);
  color: #ffffff;
  font-size: 13px;
}
.c2-pills {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.c2-pill {
  height: 32px;
  padding: 0 14px;
  border-radius: 999px;
  border: 1px solid rgba(255, 255, 255, 0.14);
  background: rgba(255, 255, 255, 0.07);
  color: rgba(248, 250, 252, 0.8);
  font-size: 12.5px;
  cursor: pointer;
}
.c2-pill.on {
  background: #ffffff;
  color: #0b0c10;
  font-weight: 700;
}
.c2-grid {
  display: grid;
  grid-template-columns: repeat(5, minmax(0, 1fr));
  gap: 18px;
  padding: 8px 4px 24px;
}
.c2-grid .c2-card {
  width: 100%;
}

/* 底部极简提示条 */
.c2-footer {
  flex: none;
  height: 40px;
  padding: 0 48px;
  background: rgba(7, 8, 12, 0.82);
  border-top: 1px solid rgba(255, 255, 255, 0.07);
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12px;
  color: rgba(248, 250, 252, 0.56);
}
.c2-foot-brand {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-weight: 600;
  color: rgba(248, 250, 252, 0.82);
}
.c2-foot-keys {
  display: flex;
  gap: 16px;
}
.c2-foot-keys kbd {
  padding: 1px 6px;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.1);
  border: 1px solid rgba(255, 255, 255, 0.14);
  font-family: ui-monospace, Consolas, monospace;
  font-size: 11px;
  color: #ffffff;
}

/* 10-Foot 沉浸详情浮层 */
.c2-detail-mask {
  position: fixed;
  inset: 0;
  z-index: 9000;
  background: rgba(5, 6, 10, 0.82);
  backdrop-filter: blur(24px);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 28px;
}
.c2-detail-sheet {
  width: min(980px, 92vw);
  max-height: 88vh;
  overflow-y: auto;
  padding: 28px;
  border-radius: 24px;
  background: rgba(16, 19, 28, 0.94);
  border: 1px solid rgba(255, 255, 255, 0.14);
  box-shadow: 0 32px 80px rgba(0, 0, 0, 0.8);
  display: flex;
  flex-direction: column;
  gap: 22px;
}
.c2-detail-top {
  display: flex;
  gap: 24px;
}
.c2-detail-poster {
  width: 300px;
  flex: none;
  aspect-ratio: 16 / 10;
  border-radius: 16px;
  overflow: hidden;
  background: #11131a;
}
.c2-detail-poster img {
  width: 100%;
  height: 100%;
  object-fit: cover;
}
.c2-detail-info {
  flex: 1;
  min-width: 0;
}
.c2-detail-info h2 {
  margin: 0 0 10px;
  font-size: 24px;
  line-height: 1.25;
}
.c2-detail-tags {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  margin-bottom: 8px;
}
.c2-tag-lbl {
  font-size: 12px;
  color: rgba(248, 250, 252, 0.45);
  margin-right: 4px;
}

.c2-backdrop.kenburns .c2-bg-layer.on {
  animation: c2KenBurns 20s ease-in-out infinite alternate;
}
@keyframes c2KenBurns {
  0% {
    transform: scale(1.03) translate3d(0, 0, 0);
  }
  100% {
    transform: scale(1.11) translate3d(-1.4%, -0.8%, 0);
  }
}

.c2-hero-overview {
  margin: 0;
  max-width: 640px;
  font-size: 14px;
  line-height: 1.65;
  color: rgba(241, 245, 249, 0.78);
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

.c2-custom-panel {
  position: fixed;
  top: 66px;
  right: 32px;
  z-index: 40;
  width: 300px;
  padding: 14px 16px;
  border-radius: 16px;
  background: rgba(14, 18, 28, 0.92);
  border: 1px solid rgba(255, 255, 255, 0.14);
  box-shadow: 0 22px 54px rgba(0, 0, 0, 0.65);
  backdrop-filter: blur(24px);
  color: #f1f5f9;
}
.c2-custom-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.c2-custom-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  border-radius: 9px;
  background: rgba(255, 255, 255, 0.05);
  font-size: 12.5px;
}
.c2-ord-btn {
  width: 24px;
  height: 24px;
  border-radius: 6px;
  border: 1px solid rgba(255, 255, 255, 0.14);
  background: rgba(255, 255, 255, 0.06);
  color: #e2e8f0;
  cursor: pointer;
}
.c2-ord-btn:disabled {
  opacity: 0.35;
  cursor: default;
}
</style>
