<script setup lang="ts">
import { ref, watch } from 'vue';
import SlidingSegmented from '@/components/SlidingSegmented.vue';
import { setThemeMode, useTheme, type ThemeMode } from '@/composables/useTheme';
import { v1Api, type AppUpdateView } from '@/api/cinema';

const props = defineProps<{
  visible: boolean;
  previewEnabled: boolean;
  sidebarCollapsed: boolean;
  splashEnabled: boolean;
}>();

const emit = defineEmits<{
  close: [];
  'update:previewEnabled': [val: boolean];
  'update:sidebarCollapsed': [val: boolean];
  'update:splashEnabled': [val: boolean];
  replaySplash: [];
  triggerAction: [action: string];
  toast: [message: string];
}>();

const { themeMode } = useTheme();

type SectionId = 'appearance' | 'player' | 'library' | 'storage' | 'security';
const activeSection = ref<SectionId>('appearance');
const updateInfo = ref<AppUpdateView | null>(null);
const checking = ref(false);
const mpvConfText = ref('');
const mpvConfLoaded = ref(false);
const mpvConfSaving = ref(false);

const mpvPresets: Array<{ label: string; snippet: string }> = [
  {
    label: 'HDR 影院映射',
    snippet: '# HDR 影院色调映射 (gpu-next)\nvo=gpu-next\ntone-mapping=bt.2446a\nhdr-compute-peak=yes\n',
  },
  {
    label: '去色带 + 锐化',
    snippet: '# 动漫/电影去色带与高质量缩放\ndeband=yes\ndeband-iterations=2\nscale=ewa_lanczossharp\ncscale=ewa_lanczossharp\n',
  },
  {
    label: '高刷流畅补帧',
    snippet: '# 120Hz/144Hz 显示器平滑补帧\nvideo-sync=display-resample\ninterpolation=yes\ntscale=oversample\n',
  },
];

async function loadMpvConf() {
  if (mpvConfLoaded.value) return;
  try {
    mpvConfText.value = await v1Api.getCustomMpvConf();
    mpvConfLoaded.value = true;
  } catch {
    // 忽略加载失败
  }
}

function applyMpvPreset(snippet: string) {
  const base = mpvConfText.value.trim();
  mpvConfText.value = base ? `${base}\n\n${snippet.trim()}\n` : snippet;
}

async function saveMpvConf() {
  mpvConfSaving.value = true;
  try {
    const count = await v1Api.saveCustomMpvConf(mpvConfText.value);
    emit(
      'toast',
      count > 0
        ? `已保存 ${count} 条 mpv.conf 参数，下次打开影片生效`
        : '已清空自定义 mpv.conf，恢复默认内核参数',
    );
  } catch (err) {
    emit('toast', `保存失败：${String(err)}`);
  } finally {
    mpvConfSaving.value = false;
  }
}

const sections: Array<{ id: SectionId; icon: string; label: string; desc: string }> = [
  { id: 'appearance', icon: '🎨', label: '外观与体验', desc: '皮肤主题、动效与交互' },
  { id: 'player', icon: '🎛️', label: '播放内核', desc: '进阶 mpv.conf 自定义与画质预设' },
  { id: 'library', icon: '📁', label: '片库与来源', desc: '本地目录、云盘与源管理' },
  { id: 'storage', icon: '💾', label: '存储与数据', desc: '存储路径、元数据与迁移' },
  { id: 'security', icon: '🛡️', label: '安全与体检', desc: '老板键、PIN 锁、GPU 与自检' },
];

const themeOptions = [
  { value: 'light', icon: '☀️', label: '经典白' },
  { value: 'dark', icon: '🌙', label: '影院暗' },
  { value: 'auto', icon: '🖥️', label: '跟随系统' },
];

function onSelectTheme(val: string, ev: MouseEvent) {
  setThemeMode(val as ThemeMode, ev);
}

function runAndClose(action: string) {
  emit('close');
  emit('triggerAction', action);
}

async function checkUpdates() {
  checking.value = true;
  try {
    updateInfo.value = await v1Api.checkAppUpdate();
    emit('toast', updateInfo.value.message);
  } catch (err) {
    emit('toast', String(err));
  } finally {
    checking.value = false;
  }
}

watch(
  () => props.visible,
  (open) => {
    if (open) {
      if (!updateInfo.value) {
        void v1Api.checkAppUpdate().then((u) => (updateInfo.value = u)).catch(() => {});
      }
      void loadMpvConf();
    }
  },
  { immediate: true },
);
</script>

<template>
  <Transition name="cinema-modal">
    <div v-if="visible" class="modal" @click.self="emit('close')">
      <div class="modal-card settings-shell">
        <aside class="settings-nav">
          <div class="settings-nav-title">偏好设置</div>
          <button
            v-for="sec in sections"
            :key="sec.id"
            type="button"
            class="settings-nav-item"
            :class="{ active: activeSection === sec.id }"
            @click="activeSection = sec.id"
          >
            <span class="sni-ico">{{ sec.icon }}</span>
            <span class="sni-text">{{ sec.label }}</span>
          </button>
          <div class="settings-nav-foot">
            <span class="muted-tiny">Nior v1.0.0</span>
          </div>
        </aside>

        <section class="settings-body">
          <header class="settings-head">
            <div>
              <h3>{{ sections.find((s) => s.id === activeSection)?.label }}</h3>
              <p class="settings-sub">
                {{ sections.find((s) => s.id === activeSection)?.desc }}
              </p>
            </div>
            <button class="icon-pill-btn" type="button" title="关闭" @click="emit('close')">✕</button>
          </header>

          <Transition name="cinema-fade" mode="out-in">
            <!-- 1. 外观与体验 -->
            <div v-if="activeSection === 'appearance'" key="appearance" class="settings-pane">
              <div class="setting-row">
                <div>
                  <div class="sr-title">界面皮肤主题</div>
                  <div class="sr-desc">支持经典极简白与影院暗夜；观影与 F10 模式自动保持护眼暗色</div>
                </div>
                <SlidingSegmented
                  :model-value="themeMode"
                  :options="themeOptions"
                  size="sm"
                  @select="onSelectTheme"
                />
              </div>

              <div class="setting-row">
                <div>
                  <div class="sr-title">海报悬停实时预览</div>
                  <div class="sr-desc">鼠标停留在影片卡片上时自动抽取并播放精彩片段</div>
                </div>
                <button
                  type="button"
                  role="switch"
                  :aria-checked="previewEnabled"
                  class="ios-switch"
                  :class="{ on: previewEnabled }"
                  @click="emit('update:previewEnabled', !previewEnabled)"
                >
                  <span class="ios-knob" />
                </button>
              </div>

              <div class="setting-row">
                <div>
                  <div class="sr-title">展开左侧极简片库边栏</div>
                  <div class="sr-desc">关闭后海报画廊将占满 100% 窗口宽度（也可随时在左上角切换）</div>
                </div>
                <button
                  type="button"
                  role="switch"
                  :aria-checked="!sidebarCollapsed"
                  class="ios-switch"
                  :class="{ on: !sidebarCollapsed }"
                  @click="emit('update:sidebarCollapsed', !sidebarCollapsed)"
                >
                  <span class="ios-knob" />
                </button>
              </div>

              <div class="setting-row">
                <div>
                  <div class="sr-title">程序启动视觉动画（光束启幕）</div>
                  <div class="sr-desc">启动 Nior 时播放 1.1s 零阻塞银幕光束启幕动画</div>
                </div>
                <div style="display: flex; align-items: center; gap: 8px">
                  <button class="btn ghost" type="button" @click="emit('replaySplash')">▶ 预览</button>
                  <button
                    type="button"
                    role="switch"
                    :aria-checked="splashEnabled"
                    class="ios-switch"
                    :class="{ on: splashEnabled }"
                    @click="emit('update:splashEnabled', !splashEnabled)"
                  >
                    <span class="ios-knob" />
                  </button>
                </div>
              </div>

              <div class="setting-row">
                <div>
                  <div class="sr-title">版本与运行环境</div>
                  <div class="sr-desc">
                    {{
                      updateInfo
                        ? `${updateInfo.message} · ${updateInfo.platform.os}/${updateInfo.platform.arch}`
                        : 'v1.0.0 旗舰版 · 点击检查远端更新'
                    }}
                  </div>
                </div>
                <button class="btn" type="button" :disabled="checking" @click="checkUpdates">
                  {{ checking ? '检查中...' : '检查更新' }}
                </button>
              </div>
            </div>

            <!-- 2. 播放内核 (mpv.conf) -->
            <div v-else-if="activeSection === 'player'" key="player" class="settings-pane">
              <div class="mpv-preset-bar">
                <span class="mpv-preset-label">一键追加预设：</span>
                <button
                  v-for="p in mpvPresets"
                  :key="p.label"
                  class="btn ghost mpv-preset-chip"
                  type="button"
                  @click="applyMpvPreset(p.snippet)"
                >
                  + {{ p.label }}
                </button>
                <button
                  class="btn ghost mpv-preset-chip"
                  type="button"
                  @click="mpvConfText = ''"
                >
                  清空
                </button>
              </div>
              <textarea
                v-model="mpvConfText"
                class="mpv-conf-editor"
                spellcheck="false"
                placeholder="# 每行一条 mpv 选项，支持 # 注释，例如：&#10;vo=gpu-next&#10;tone-mapping=bt.2446a&#10;deband=yes"
              />
              <div class="mpv-conf-foot">
                <span class="sr-desc">
                  保存后下次打开影片生效；系统会自动忽略非法参数与 wid，避免破坏播放窗口。
                </span>
                <button
                  class="btn primary"
                  type="button"
                  :disabled="mpvConfSaving"
                  @click="saveMpvConf"
                >
                  {{ mpvConfSaving ? '保存中...' : '保存 mpv.conf' }}
                </button>
              </div>
            </div>

            <!-- 3. 片库与来源 -->
            <div v-else-if="activeSection === 'library'" key="library" class="settings-pane">
              <div class="action-grid">
                <button class="action-tile" type="button" @click="runAndClose('add-folder')">
                  <span class="at-ico">📂</span>
                  <div class="at-title">添加本机目录</div>
                  <div class="at-desc">选择硬盘文件夹自动扫描入库</div>
                </button>
                <button class="action-tile" type="button" @click="runAndClose('add-online')">
                  <span class="at-ico">🌍</span>
                  <div class="at-title">添加在线站点源</div>
                  <div class="at-desc">粘贴片库地址解析目录与封面</div>
                </button>
                <button class="action-tile" type="button" @click="runAndClose('open-eco')">
                  <span class="at-ico">☁️</span>
                  <div class="at-title">挂载 WebDAV / NAS</div>
                  <div class="at-desc">连接 Alist / 群晖零落盘直播</div>
                </button>
                <button class="action-tile" type="button" @click="runAndClose('manage-sources')">
                  <span class="at-ico">🗂️</span>
                  <div class="at-title">媒体源与库管理</div>
                  <div class="at-desc">重扫、合并附加目录与清理记录</div>
                </button>
              </div>
            </div>

            <!-- 3. 存储与数据 -->
            <div v-else-if="activeSection === 'storage'" key="storage" class="settings-pane">
              <div class="action-grid">
                <button class="action-tile" type="button" @click="runAndClose('storage')">
                  <span class="at-ico">💽</span>
                  <div class="at-title">存储路径配置</div>
                  <div class="at-desc">配置元数据目录与视频下载保存位置</div>
                </button>
                <button class="action-tile" type="button" @click="runAndClose('metadata')">
                  <span class="at-ico">🏷️</span>
                  <div class="at-title">元数据与刮削补齐</div>
                  <div class="at-desc">配置站点源 Cookie 并批量补全资料</div>
                </button>
                <button class="action-tile" type="button" @click="runAndClose('data-migrate')">
                  <span class="at-ico">📦</span>
                  <div class="at-title">数据迁移（导出 / 导入）</div>
                  <div class="at-desc">跨机器无损迁移进度、标签与自制字幕</div>
                </button>
                <button class="action-tile" type="button" @click="runAndClose('open-eco')">
                  <span class="at-ico">🧹</span>
                  <div class="at-title">NFO 互通 / 去重 / 重命名</div>
                  <div class="at-desc">Kodi/Emby 标准互导与安全整理</div>
                </button>
              </div>
            </div>

            <!-- 4. 安全与体检 -->
            <div v-else key="security" class="settings-pane">
              <div class="action-grid">
                <button class="action-tile" type="button" @click="runAndClose('privacy')">
                  <span class="at-ico">🔐</span>
                  <div class="at-title">安全护盾与 GPU 解码</div>
                  <div class="at-desc">老板键快捷键、PIN 应用锁与硬解模式</div>
                </button>
                <button class="action-tile" type="button" @click="runAndClose('doctor')">
                  <span class="at-ico">🩺</span>
                  <div class="at-title">影院全面体检</div>
                  <div class="at-desc">检测 libmpv、数据库健康与缩略图缓存</div>
                </button>
                <button class="action-tile" type="button" @click="runAndClose('open-ai')">
                  <span class="at-ico">✨</span>
                  <div class="at-title">AI 大脑 & 多端串流</div>
                  <div class="at-desc">GPU 实时字幕、以图搜片与手机遥控器</div>
                </button>
                <button class="action-tile" type="button" @click="runAndClose('console')">
                  <span class="at-ico">📺</span>
                  <div class="at-title">进入 F10 客厅主机模式</div>
                  <div class="at-desc">大屏沉浸视图，支持手柄与手机遥控</div>
                </button>
              </div>
            </div>
          </Transition>
        </section>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.settings-shell {
  width: min(760px, 92vw);
  height: min(520px, 84vh);
  padding: 0 !important;
  display: flex;
  overflow: hidden;
}
.settings-nav {
  width: 196px;
  flex: none;
  padding: 18px 12px 14px;
  background: var(--bg-pill);
  border-right: 1px solid var(--line-soft);
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.settings-nav-title {
  padding: 0 10px 10px;
  font-size: 12px;
  font-weight: 700;
  color: var(--txt-faint);
  letter-spacing: 0.4px;
}
.settings-nav-item {
  width: 100%;
  height: 36px;
  padding: 0 10px;
  border: none;
  border-radius: 10px;
  background: transparent;
  color: var(--txt-dim);
  font-size: 13px;
  font-weight: 500;
  display: flex;
  align-items: center;
  gap: 9px;
  cursor: pointer;
  transition:
    background-color 0.16s ease,
    color 0.16s ease,
    transform 0.14s var(--cinema-spring);
}
.settings-nav-item:hover {
  background: var(--bg-pill-hover);
  color: var(--txt);
}
.settings-nav-item:active {
  transform: scale(0.97);
}
.settings-nav-item.active {
  background: var(--bg-pill-thumb);
  color: var(--txt);
  font-weight: 600;
  box-shadow: var(--cinema-shadow-thumb);
}
.sni-ico {
  font-size: 14px;
}
.settings-nav-foot {
  margin-top: auto;
  padding: 8px 10px 0;
}
.muted-tiny {
  font-size: 11px;
  color: var(--txt-faint);
  font-family: ui-monospace, Consolas, monospace;
}
.settings-body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  padding: 18px 22px 22px;
  overflow-y: auto;
}
.settings-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  padding-bottom: 14px;
  margin-bottom: 14px;
  border-bottom: 1px solid var(--line-soft);
}
.settings-head h3 {
  margin: 0;
  font-size: 17px;
  color: var(--txt);
}
.settings-sub {
  margin: 3px 0 0;
  font-size: 12px;
  color: var(--txt-faint);
}
.settings-pane {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.setting-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 12px 14px;
  border-radius: 12px;
  background: var(--bg-pill);
  border: 1px solid var(--line-soft);
}
.sr-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--txt);
}
.sr-desc {
  margin-top: 2px;
  font-size: 11.5px;
  color: var(--txt-faint);
}

/* Apple 风格弹簧开关 */
.ios-switch {
  width: 44px;
  height: 26px;
  padding: 3px;
  border-radius: 999px;
  border: none;
  background: var(--line);
  cursor: pointer;
  flex: none;
  display: flex;
  align-items: center;
  transition: background-color 0.24s var(--cinema-ease);
}
.ios-switch.on {
  background: var(--blue);
}
.ios-knob {
  width: 20px;
  height: 20px;
  border-radius: 50%;
  background: #ffffff;
  box-shadow: 0 2px 5px rgba(0, 0, 0, 0.2);
  transform: translateX(0);
  transition: transform 0.3s var(--cinema-spring);
}
.ios-switch.on .ios-knob {
  transform: translateX(18px);
}

.action-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
}
.action-tile {
  text-align: left;
  padding: 15px 16px;
  border-radius: 14px;
  border: 1px solid var(--line-soft);
  background: var(--bg-pill);
  cursor: pointer;
  display: flex;
  flex-direction: column;
  gap: 5px;
  transition:
    background-color 0.18s var(--cinema-ease),
    border-color 0.18s ease,
    transform 0.2s var(--cinema-spring),
    box-shadow 0.2s ease;
}
.action-tile:hover {
  background: var(--bg-surface);
  border-color: var(--blue-border);
  transform: translateY(-2px);
  box-shadow: var(--cinema-shadow-card);
}
.action-tile:active {
  transform: scale(0.97);
}
.at-ico {
  font-size: 20px;
  margin-bottom: 2px;
}
.at-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--txt);
}
.at-desc {
  font-size: 11.5px;
  color: var(--txt-faint);
  line-height: 1.45;
}
.mpv-preset-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}
.mpv-preset-label {
  font-size: 12px;
  color: var(--txt-faint);
  font-weight: 500;
}
.mpv-preset-chip {
  height: 28px;
  padding: 0 10px;
  font-size: 12px;
  border-radius: 999px;
}
.mpv-conf-editor {
  width: 100%;
  min-height: 240px;
  resize: vertical;
  padding: 12px 14px;
  border-radius: 12px;
  border: 1px solid var(--line);
  background: var(--bg-inset);
  color: var(--txt);
  font-family: ui-monospace, 'Cascadia Code', Consolas, monospace;
  font-size: 12.5px;
  line-height: 1.55;
  outline: none;
  transition: border-color 0.16s ease, box-shadow 0.16s ease;
}
.mpv-conf-editor:focus {
  border-color: var(--blue);
  box-shadow: 0 0 0 3px var(--blue-soft);
}
.mpv-conf-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
</style>
