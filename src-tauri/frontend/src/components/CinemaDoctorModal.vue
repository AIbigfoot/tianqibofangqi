<script setup lang="ts">
import { ref, watch } from 'vue';
import { proApi, type CinemaDoctorReportView } from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  close: [];
  openAi: [];
  openPrivacy: [];
  toast: [message: string];
}>();

const loading = ref(false);
const report = ref<CinemaDoctorReportView | null>(null);
const clearing = ref(false);

async function runDoctor() {
  loading.value = true;
  try {
    report.value = await proApi.doctorReport();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    loading.value = false;
  }
}

watch(
  () => props.visible,
  (open) => {
    if (open) void runDoctor();
  },
);

async function clearThumbs() {
  if (clearing.value) return;
  clearing.value = true;
  try {
    const n = await proApi.doctorClearThumbs();
    emit('toast', `已清理 ${n} 张 WebP 缩略图缓存（浏览时将自动按需重建）`);
    await runDoctor();
  } catch (err) {
    emit('toast', String(err));
  } finally {
    clearing.value = false;
  }
}

function handleAction(action: string | null) {
  if (action === 'ai') {
    emit('close');
    emit('openAi');
  } else if (action === 'privacy') {
    emit('close');
    emit('openPrivacy');
  }
}
</script>

<template>
  <Transition name="cinema-modal">
    <div v-if="visible" class="modal" @click.self="emit('close')">
      <div class="modal-card doc-card">
        <div class="doc-head">
          <div>
            <h3>🩺 影院体检面板（Cinema Doctor）</h3>
            <p class="muted" style="margin: 2px 0 0; font-size: 12px">
              一键自检 libmpv 硬解、数据库完整性、代理网络、AI 引擎与隐私安全态势
            </p>
          </div>
          <div style="display: flex; gap: 6px">
            <button class="btn" type="button" :disabled="loading" @click="runDoctor">
              {{ loading ? '检测中…' : '重新体检' }}
            </button>
            <button class="btn ghost" type="button" @click="emit('close')">关闭</button>
          </div>
        </div>

        <div v-if="report" class="doc-list">
          <div v-for="chk in report.checks" :key="chk.id" class="doc-row" :class="chk.status">
            <span class="doc-dot">
              {{ chk.status === 'ok' ? '✓' : chk.status === 'warn' ? '!' : '×' }}
            </span>
            <div class="doc-info">
              <div class="doc-title">{{ chk.title }}</div>
              <div class="doc-detail">{{ chk.detail }}</div>
            </div>
            <button
              v-if="chk.action"
              class="btn"
              type="button"
              @click="handleAction(chk.action)"
            >
              前往配置
            </button>
          </div>
        </div>

        <div v-if="report" class="doc-foot">
          <span class="muted" style="font-size: 11px">
            数据目录：{{ report.dataDir }} · 缩略图缓存：{{ report.thumbsCount }} 张 · 进度雪碧图：{{ report.spritesCount }} 份
          </span>
          <button
            class="btn ghost"
            type="button"
            :disabled="clearing || !report.thumbsCount"
            @click="clearThumbs"
          >
            {{ clearing ? '清理中…' : '清理缩略图缓存' }}
          </button>
        </div>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.doc-card {
  width: min(720px, 92vw);
  max-height: 85vh;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.doc-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.doc-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  overflow-y: auto;
}
.doc-row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 10px 12px;
  border-radius: 10px;
  background: rgba(255, 255, 255, 0.04);
  border: 1px solid rgba(255, 255, 255, 0.08);
}
.doc-row.ok {
  border-color: rgba(34, 197, 94, 0.28);
}
.doc-row.warn {
  border-color: rgba(245, 158, 11, 0.35);
}
.doc-row.error {
  border-color: rgba(239, 68, 68, 0.45);
}
.doc-dot {
  width: 24px;
  height: 24px;
  border-radius: 999px;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 13px;
  font-weight: 700;
  flex: none;
}
.doc-row.ok .doc-dot {
  background: rgba(34, 197, 94, 0.22);
  color: #86efac;
}
.doc-row.warn .doc-dot {
  background: rgba(245, 158, 11, 0.22);
  color: #fcd34d;
}
.doc-row.error .doc-dot {
  background: rgba(239, 68, 68, 0.24);
  color: #fca5a5;
}
.doc-info {
  flex: 1;
  min-width: 0;
}
.doc-title {
  font-size: 13px;
  font-weight: 600;
  color: #eef2ff;
}
.doc-detail {
  margin-top: 2px;
  font-size: 11px;
  color: rgba(205, 216, 236, 0.68);
}
.doc-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding-top: 8px;
  border-top: 1px solid rgba(255, 255, 255, 0.08);
}
</style>
