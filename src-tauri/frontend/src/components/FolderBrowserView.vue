<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import {
  assetUrl,
  cinemaApi,
  formatDuration,
  hueOf,
  type FolderGroupView,
  type FolderItemEntryView,
} from '@/api/cinema';

const props = defineProps<{
  coverGen: number;
}>();

const emit = defineEmits<{
  play: [itemId: string, startMs: number, title: string];
  detail: [entry: FolderItemEntryView];
  toast: [msg: string];
}>();

const loading = ref(false);
const groups = ref<FolderGroupView[]>([]);
const filterText = ref('');
const activeFolder = ref<FolderGroupView | null>(null);

function formatBytes(n: number | null | undefined): string {
  if (!n || n <= 0) return '—';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v.toFixed(i <= 1 ? 0 : 1)} ${units[i]}`;
}

const filteredGroups = computed(() => {
  const q = filterText.value.trim().toLowerCase();
  if (!q) return groups.value;
  return groups.value.filter(
    (g) =>
      g.displayName.toLowerCase().includes(q) ||
      g.sourceName.toLowerCase().includes(q) ||
      g.items.some((i) => i.title.toLowerCase().includes(q) || i.fileName.toLowerCase().includes(q)),
  );
});

const visibleFiles = computed(() => {
  if (!activeFolder.value) return [];
  const q = filterText.value.trim().toLowerCase();
  if (!q) return activeFolder.value.items;
  return activeFolder.value.items.filter(
    (i) => i.title.toLowerCase().includes(q) || i.fileName.toLowerCase().includes(q),
  );
});

async function loadFolders() {
  loading.value = true;
  try {
    groups.value = await cinemaApi.listFolderEntries(null);
  } catch (err) {
    emit('toast', String(err));
  } finally {
    loading.value = false;
  }
}

onMounted(() => {
  void loadFolders();
});
</script>

<template>
  <div class="fb-root">
    <!-- 顶部面包屑与过滤栏（SenPlayer 目录直达模式） -->
    <div class="fb-bar">
      <div class="fb-crumb">
        <button
          class="fb-crumb-btn"
          :class="{ on: !activeFolder }"
          type="button"
          @click="activeFolder = null"
        >
          📂 全部目录（{{ groups.length }}）
        </button>
        <template v-if="activeFolder">
          <span class="fb-sep">/</span>
          <span class="fb-crumb-cur">{{ activeFolder.displayName }}（{{ activeFolder.itemCount }}）</span>
        </template>
      </div>
      <div class="grow" />
      <input
        v-model="filterText"
        class="dir-input fb-search"
        type="search"
        placeholder="筛选目录名或文件名…"
      />
      <button class="btn" type="button" :disabled="loading" @click="loadFolders">
        {{ loading ? '刷新中...' : '刷新' }}
      </button>
    </div>

    <div v-if="loading && !groups.length" class="muted" style="padding: 40px; text-align: center">
      正在索引媒体目录结构…
    </div>

    <!-- 一级目录卡片网格 -->
    <div v-else-if="!activeFolder" class="fb-grid">
      <button
        v-for="g in filteredGroups"
        :key="g.folderPath"
        type="button"
        class="fb-folder-card"
        @click="activeFolder = g"
      >
        <div class="fb-folder-cover" :style="{ '--hue': hueOf(g.folderPath) }">
          <img
            v-if="g.sampleItemId"
            :src="assetUrl('thumb', g.sampleItemId, props.coverGen)"
            :alt="g.displayName"
          />
          <span v-else class="fb-folder-ico">📁</span>
          <span class="fb-folder-cnt">{{ g.itemCount }} 部</span>
        </div>
        <div class="fb-folder-info">
          <div class="fb-folder-name" :title="g.displayName">{{ g.displayName }}</div>
          <div class="fb-folder-src">{{ g.sourceName }}</div>
        </div>
      </button>
    </div>

    <!-- 二级文件清单（直达播放 / 查看详情） -->
    <div v-else class="fb-file-list">
      <div v-for="f in visibleFiles" :key="f.id" class="fb-file-row">
        <div
          class="fb-file-thumb"
          :style="{ '--hue': hueOf(f.id) }"
          @click="emit('play', f.id, f.positionMs, f.title)"
        >
          <img v-if="f.hasPoster" :src="assetUrl('thumb', f.id, props.coverGen)" :alt="f.title" />
        </div>
        <div class="fb-file-main" @click="emit('detail', f)">
          <div class="fb-file-title" :title="f.title">{{ f.title }}</div>
          <div class="fb-file-sub" :title="f.fileName">
            <span>{{ f.fileName }}</span>
            <span v-if="f.durationMs">· {{ formatDuration(f.durationMs) }}</span>
            <span v-if="f.sizeBytes">· {{ formatBytes(f.sizeBytes) }}</span>
            <span v-if="f.watched" class="fb-badge done">已看</span>
            <span v-else-if="f.positionMs > 0" class="fb-badge prog">在看</span>
          </div>
        </div>
        <button class="btn" type="button" @click="emit('detail', f)">详情</button>
        <button class="btn primary" type="button" @click="emit('play', f.id, f.positionMs, f.title)">
          ▶ 播放
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.fb-root {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding-bottom: 36px;
}

.fb-bar {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}
.fb-crumb {
  display: flex;
  align-items: center;
  gap: 6px;
}
.fb-crumb-btn {
  border: 1px solid var(--line-soft);
  border-radius: 9px;
  background: var(--bg-surface);
  color: var(--txt-dim);
  height: 32px;
  padding: 0 12px;
  font-size: 13px;
  font-weight: 600;
  cursor: pointer;
}
.fb-crumb-btn.on,
.fb-crumb-btn:hover {
  color: var(--blue-ink);
  border-color: var(--blue-border);
  background: var(--blue-soft);
}
.fb-sep {
  color: var(--txt-faint);
}
.fb-crumb-cur {
  font-size: 13.5px;
  font-weight: 700;
  color: var(--txt);
}
.fb-search {
  width: 240px;
  flex: none !important;
  height: 32px;
}

.fb-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
  gap: 16px;
}

.fb-folder-card {
  padding: 0;
  border-radius: 14px;
  border: 1px solid var(--line-soft);
  background: var(--bg-card);
  color: var(--txt);
  text-align: left;
  overflow: hidden;
  cursor: pointer;
  box-shadow: var(--cinema-shadow-card);
  transition: transform 0.22s var(--cinema-spring), border-color 0.16s ease, box-shadow 0.22s ease;
}
.fb-folder-card:hover {
  transform: translateY(-4px);
  border-color: var(--blue-border);
  box-shadow: var(--cinema-shadow-card-hover);
}

.fb-folder-cover {
  position: relative;
  width: 100%;
  aspect-ratio: 16 / 9;
  background: linear-gradient(
    145deg,
    hsl(var(--hue, 215), 34%, 32%),
    hsl(calc(var(--hue, 215) + 25), 28%, 22%)
  );
  display: grid;
  place-items: center;
  overflow: hidden;
}
.fb-folder-cover img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.fb-folder-ico {
  font-size: 36px;
}
.fb-folder-cnt {
  position: absolute;
  right: 8px;
  bottom: 8px;
  padding: 2px 8px;
  border-radius: 999px;
  background: rgba(10, 12, 18, 0.78);
  color: #ffffff;
  font-size: 11px;
  font-weight: 700;
  font-family: ui-monospace, Consolas, monospace;
}
.fb-folder-info {
  padding: 10px 12px 12px;
}
.fb-folder-name {
  font-size: 13.5px;
  font-weight: 700;
  color: var(--txt);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.fb-folder-src {
  margin-top: 3px;
  font-size: 11.5px;
  color: var(--txt-faint);
}

.fb-file-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.fb-file-row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 9px 12px;
  border-radius: 12px;
  border: 1px solid var(--line-soft);
  background: var(--bg-card);
  transition: border-color 0.15s ease, background-color 0.15s ease;
}
.fb-file-row:hover {
  border-color: var(--blue-border);
  background: var(--bg-elevated);
}
.fb-file-thumb {
  flex: none;
  width: 84px;
  aspect-ratio: 16 / 9;
  border-radius: 8px;
  overflow: hidden;
  cursor: pointer;
  background: linear-gradient(
    145deg,
    hsl(var(--hue, 215), 34%, 30%),
    hsl(calc(var(--hue, 215) + 25), 28%, 20%)
  );
}
.fb-file-thumb img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.fb-file-main {
  flex: 1;
  min-width: 0;
  cursor: pointer;
}
.fb-file-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--txt);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.fb-file-sub {
  margin-top: 3px;
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  font-size: 11.5px;
  color: var(--txt-faint);
  font-family: ui-monospace, Consolas, monospace;
}
.fb-badge {
  padding: 1px 6px;
  border-radius: 6px;
  font-size: 10.5px;
  font-weight: 700;
}
.fb-badge.done {
  background: color-mix(in srgb, var(--green) 14%, transparent);
  color: var(--green);
}
.fb-badge.prog {
  background: var(--blue-soft);
  color: var(--blue-ink);
}
</style>
