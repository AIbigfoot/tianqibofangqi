<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import { resolvedTheme } from '@/composables/useTheme';

export interface PaletteCommand {
  id: string;
  icon: string;
  label: string;
  hint: string;
  keywords: string;
  shortcut?: string;
}

const props = defineProps<{
  visible: boolean;
}>();

const emit = defineEmits<{
  close: [];
  execute: [commandId: string];
}>();

const query = ref('');
const activeIndex = ref(0);
const inputRef = ref<HTMLInputElement | null>(null);

const commands = computed<PaletteCommand[]>(() => [
  {
    id: 'toggle-theme',
    icon: resolvedTheme.value === 'light' ? '🌙' : '☀️',
    label: resolvedTheme.value === 'light' ? '切换到影院暗夜主题' : '切换到经典极简白主题',
    hint: '丝滑切换浅色/深色外观皮肤',
    keywords: 'theme light dark white 主题 皮肤 白色 暗色 黑色',
  },
  {
    id: 'open-ai',
    icon: '✨',
    label: '打开 AI 影院大脑',
    hint: 'GPU 实时字幕 · 自然语言搜片 · 以图搜片 · 手机遥控',
    keywords: 'ai whisper subtitle search image lan 字幕 搜片 遥控',
  },
  {
    id: 'open-download',
    icon: '⬇️',
    label: '打开 Nior 全协议下载中心',
    hint: '原生磁链 / .torrent 种子边下边播 · HTTP · ED2K 与 Alist 离线',
    keywords: 'download magnet torrent bt ed2k aria2 alist 下载 磁链 种子 电驴',
  },
  {
    id: 'open-eco',
    icon: '🌐',
    label: '打开生态与资产治理中心',
    hint: 'WebDAV 云盘 · NFO 互通 · 去重重命名 · 下载与插件',
    keywords: 'eco webdav nfo plugin aria2 qbittorrent 生态 云盘 去重',
  },
  {
    id: 'open-settings',
    icon: '⚙️',
    label: '打开偏好设置中心',
    hint: '外观、片库管理、存储路径、安全与体检',
    keywords: 'settings pref config 设置 偏好',
    shortcut: 'Ctrl+,',
  },
  {
    id: 'add-folder',
    icon: '📂',
    label: '添加本机影片目录',
    hint: '选择本机文件夹自动扫描入库',
    keywords: 'add folder local import 添加 目录 文件夹',
  },
  {
    id: 'add-online',
    icon: '🌍',
    label: '添加在线站点源',
    hint: '粘贴网址自动解析目录与封面',
    keywords: 'online source url 在线 站点 添加源',
  },
  {
    id: 'manage-sources',
    icon: '🗂️',
    label: '管理媒体源与库清理',
    hint: '重扫目录、合并附加目录、清理记录',
    keywords: 'manage source library 库管理 扫描',
  },
  {
    id: 'metadata',
    icon: '🏷️',
    label: '元数据刮削与资料补齐',
    hint: '配置站点源并补全海报、演员与简介',
    keywords: 'meta scrape javdb 元数据 刮削',
  },
  {
    id: 'storage',
    icon: '💽',
    label: '存储位置设置',
    hint: '切换元数据目录或视频下载目录',
    keywords: 'storage path disk 存储 路径',
  },
  {
    id: 'data-migrate',
    icon: '📦',
    label: '数据迁移（导出 / 导入）',
    hint: '跨设备迁移进度、标签与自制字幕',
    keywords: 'export import backup migrate 迁移 导出 备份',
  },
  {
    id: 'privacy',
    icon: '🔐',
    label: '隐私护盾与 GPU 硬件解码',
    hint: '全局老板键、PIN 应用锁与 hwdec 策略',
    keywords: 'privacy pin boss hwdec 安全 隐私 老板键 解码',
  },
  {
    id: 'doctor',
    icon: '🩺',
    label: '一键影院体检（Cinema Doctor）',
    hint: '自检 libmpv、GPU、数据库与缓存',
    keywords: 'doctor health check 体检 诊断',
  },
  {
    id: 'console',
    icon: '📺',
    label: '切换 F10 客厅主机大屏模式',
    hint: '大屏沉浸视图，支持手柄与手机遥控',
    keywords: 'console htpc tv fullscreen 主机 大屏 全屏',
    shortcut: 'F10',
  },
  {
    id: 'toggle-sidebar',
    icon: '◧',
    label: '折叠 / 展开左侧片库边栏',
    hint: '释放更多横向空间欣赏海报墙',
    keywords: 'sidebar rail collapse 侧栏 折叠',
  },
  {
    id: 'toggle-multi',
    icon: '☑️',
    label: '开启 / 退出多选模式（多屏同播）',
    hint: '勾选 2 部以上进入多屏同播或批量管理',
    keywords: 'multi select screen 多选 多屏',
  },
]);

const filtered = computed(() => {
  const q = query.value.trim().toLowerCase();
  if (!q) return commands.value;
  return commands.value.filter(
    (c) =>
      c.label.toLowerCase().includes(q) ||
      c.hint.toLowerCase().includes(q) ||
      c.keywords.toLowerCase().includes(q),
  );
});

watch(filtered, () => {
  activeIndex.value = 0;
});

watch(
  () => props.visible,
  (open) => {
    if (open) {
      query.value = '';
      activeIndex.value = 0;
      void nextTick(() => inputRef.value?.focus());
    }
  },
  { immediate: true },
);

function onKeyDown(ev: KeyboardEvent) {
  if (ev.key === 'ArrowDown') {
    ev.preventDefault();
    if (filtered.value.length) {
      activeIndex.value = (activeIndex.value + 1) % filtered.value.length;
    }
  } else if (ev.key === 'ArrowUp') {
    ev.preventDefault();
    if (filtered.value.length) {
      activeIndex.value =
        (activeIndex.value - 1 + filtered.value.length) % filtered.value.length;
    }
  } else if (ev.key === 'Enter') {
    ev.preventDefault();
    const target = filtered.value[activeIndex.value];
    if (target) run(target.id);
  } else if (ev.key === 'Escape') {
    ev.preventDefault();
    emit('close');
  }
}

function run(id: string) {
  emit('close');
  emit('execute', id);
}
</script>

<template>
  <Transition name="cinema-modal">
    <div v-if="visible" class="modal modal-top palette-overlay" @click.self="emit('close')">
      <div class="modal-card palette-card" @keydown="onKeyDown">
        <div class="palette-head">
          <span class="palette-ico">⌘</span>
          <input
            ref="inputRef"
            v-model="query"
            class="palette-input"
            type="text"
            placeholder="输入命令或功能名称（例如：白色主题、添加目录、以图搜片、体检...）"
            spellcheck="false"
          />
          <kbd class="palette-esc">ESC</kbd>
        </div>

        <div class="palette-list">
          <button
            v-for="(cmd, idx) in filtered"
            :key="cmd.id"
            type="button"
            class="palette-item"
            :class="{ active: idx === activeIndex }"
            @mouseenter="activeIndex = idx"
            @click="run(cmd.id)"
          >
            <span class="pi-ico">{{ cmd.icon }}</span>
            <div class="pi-body">
              <div class="pi-label">{{ cmd.label }}</div>
              <div class="pi-hint">{{ cmd.hint }}</div>
            </div>
            <kbd v-if="cmd.shortcut" class="pi-kbd">{{ cmd.shortcut }}</kbd>
          </button>

          <div v-if="!filtered.length" class="palette-empty">
            没有匹配的快捷指令
          </div>
        </div>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.palette-overlay {
  align-items: flex-start !important;
  padding-top: 12vh;
}
.palette-card {
  width: min(580px, 92vw);
  padding: 0 !important;
  overflow: hidden;
}
.palette-head {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 14px 16px;
  border-bottom: 1px solid var(--line-soft);
}
.palette-ico {
  font-size: 16px;
  color: var(--blue);
  font-weight: 700;
}
.palette-input {
  flex: 1;
  border: none;
  background: transparent;
  color: var(--txt);
  font-size: 14.5px;
  outline: none;
}
.palette-input::placeholder {
  color: var(--txt-faint);
}
.palette-esc,
.pi-kbd {
  padding: 2px 7px;
  border-radius: 6px;
  font-size: 11px;
  font-family: ui-monospace, Consolas, monospace;
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
  color: var(--txt-faint);
}
.palette-list {
  max-height: 380px;
  overflow-y: auto;
  padding: 8px;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.palette-item {
  width: 100%;
  padding: 9px 12px;
  border: none;
  border-radius: 10px;
  background: transparent;
  text-align: left;
  cursor: pointer;
  display: flex;
  align-items: center;
  gap: 11px;
  transition: background-color 0.14s ease, transform 0.14s var(--cinema-spring);
}
.palette-item.active {
  background: var(--blue-soft);
}
.palette-item:active {
  transform: scale(0.99);
}
.pi-ico {
  font-size: 17px;
  width: 24px;
  text-align: center;
  flex: none;
}
.pi-body {
  flex: 1;
  min-width: 0;
}
.pi-label {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--txt);
}
.pi-hint {
  font-size: 11.5px;
  color: var(--txt-faint);
  margin-top: 1px;
}
.palette-empty {
  padding: 28px;
  text-align: center;
  font-size: 13px;
  color: var(--txt-faint);
}
</style>
