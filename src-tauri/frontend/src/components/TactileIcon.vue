<script setup lang="ts">
export type IconName =
  | 'library'
  | 'sparkles'
  | 'download'
  | 'globe'
  | 'settings'
  | 'search'
  | 'filter'
  | 'multi'
  | 'sun'
  | 'moon'
  | 'tv'
  | 'plus'
  | 'chevron'
  | 'magnet'
  | 'folder';

withDefaults(
  defineProps<{
    name: IconName;
    size?: number;
    active?: boolean;
  }>(),
  {
    size: 17,
    active: false,
  },
);
</script>

<template>
  <span class="ti-wrap" :class="[`ti-${name}`, { active }]" aria-hidden="true">
    <!-- 片库画廊 -->
    <svg v-if="name === 'library'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      <rect x="3" y="3" width="7.5" height="7.5" rx="2" class="ti-p1" />
      <rect x="13.5" y="3" width="7.5" height="7.5" rx="2" class="ti-p2" />
      <rect x="3" y="13.5" width="7.5" height="7.5" rx="2" class="ti-p3" />
      <rect x="13.5" y="13.5" width="7.5" height="7.5" rx="2" class="ti-p4" />
    </svg>

    <!-- AI 星芒 -->
    <svg v-else-if="name === 'sparkles'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      <path class="ti-star-main" d="M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9L12 3z" />
      <path class="ti-star-sub" d="M19 3v3M17.5 4.5h3M5 17v3M3.5 18.5h3" />
    </svg>

    <!-- 下载中心 -->
    <svg v-else-if="name === 'download'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      <g class="ti-dl-arrow">
        <path d="M12 4v11" />
        <path d="M7.5 11.5L12 16l4.5-4.5" />
      </g>
      <path d="M4 19.5h16" />
    </svg>

    <!-- 生态地球 -->
    <svg v-else-if="name === 'globe'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      <circle cx="12" cy="12" r="9" />
      <path class="ti-globe-inner" d="M3.6 9h16.8M3.6 15h16.8M12 3a13.5 13.5 0 0 1 0 18M12 3a13.5 13.5 0 0 0 0 18" />
    </svg>

    <!-- 偏好设置齿轮 -->
    <svg v-else-if="name === 'settings'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" class="ti-gear">
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.65 1.65 0 0 0 4.68 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.68a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9c.2.64.78 1.08 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
    </svg>

    <!-- 搜索 -->
    <svg v-else-if="name === 'search'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round">
      <circle cx="11" cy="11" r="7" />
      <path d="M20 20l-3.8-3.8" />
    </svg>

    <!-- 筛选滑杆 -->
    <svg v-else-if="name === 'filter'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      <line x1="4" y1="7" x2="20" y2="7" />
      <circle cx="9" cy="7" r="2.2" fill="var(--bg-surface, #fff)" class="ti-sl-1" />
      <line x1="4" y1="17" x2="20" y2="17" />
      <circle cx="15" cy="17" r="2.2" fill="var(--bg-surface, #fff)" class="ti-sl-2" />
    </svg>

    <!-- 多选 -->
    <svg v-else-if="name === 'multi'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      <rect x="4" y="4" width="16" height="16" rx="4" />
      <path class="ti-check" d="M8.5 12.2l2.4 2.4 4.8-5.2" />
    </svg>

    <!-- 太阳 -->
    <svg v-else-if="name === 'sun'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" class="ti-sun">
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2.2M12 19.8V22M4.9 4.9l1.6 1.6M17.5 17.5l1.6 1.6M2 12h2.2M19.8 12H22M4.9 19.1l1.6-1.6M17.5 6.5l1.6-1.6" />
    </svg>

    <!-- 月亮 -->
    <svg v-else-if="name === 'moon'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" class="ti-moon">
      <path d="M20.5 14.5A8.5 8.5 0 0 1 9.5 3.5a8.5 8.5 0 1 0 11 11z" />
    </svg>

    <!-- 主机大屏 TV -->
    <svg v-else-if="name === 'tv'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      <rect x="3" y="5" width="18" height="12" rx="2.5" />
      <path d="M8 20h8" />
      <circle cx="17.2" cy="8.6" r="1.2" fill="#EF4444" stroke="none" class="ti-tv-dot" />
    </svg>

    <!-- 添加 + -->
    <svg v-else-if="name === 'plus'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" class="ti-plus">
      <path d="M12 5v14M5 12h14" />
    </svg>

    <!-- 下拉箭头 -->
    <svg v-else-if="name === 'chevron'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="ti-chevron">
      <path d="M6 9l6 6 6-6" />
    </svg>

    <!-- 磁链 -->
    <svg v-else-if="name === 'magnet'" :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      <path d="M6 4v8a6 6 0 0 0 12 0V4" />
      <path d="M6 8h3.5M14.5 8H18" />
    </svg>

    <!-- 文件夹 -->
    <svg v-else :width="size" :height="size" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
      <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z" />
    </svg>
  </span>
</template>

<style scoped>
.ti-wrap {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex: none;
  transition: transform 0.24s cubic-bezier(0.32, 1.28, 0.48, 1);
}

/* 齿轮悬浮柔顺旋转 45° */
.ti-gear {
  transition: transform 0.38s cubic-bezier(0.32, 1.28, 0.48, 1);
}
:where(button, .dock-btn):hover .ti-gear {
  transform: rotate(52deg);
}

/* 星芒悬浮灵动微旋与闪烁 */
.ti-star-main,
.ti-star-sub {
  transform-origin: center;
  transition: transform 0.34s cubic-bezier(0.32, 1.28, 0.48, 1), opacity 0.2s ease;
}
:where(button, .dock-btn):hover .ti-star-main {
  transform: scale(1.12) rotate(14deg);
}
:where(button, .dock-btn):hover .ti-star-sub {
  transform: scale(1.22) rotate(-14deg);
}

/* 下载箭头轻快弹跳 */
.ti-dl-arrow {
  transition: transform 0.26s cubic-bezier(0.32, 1.28, 0.48, 1);
}
:where(button, .dock-btn):hover .ti-dl-arrow {
  transform: translateY(2px);
}

/* 地球微倾 */
.ti-globe-inner {
  transform-origin: center;
  transition: transform 0.36s cubic-bezier(0.32, 1.28, 0.48, 1);
}
:where(button, .dock-btn):hover .ti-globe-inner {
  transform: scaleX(0.86) rotate(10deg);
}

/* 筛选双滑杆交错滑动 */
.ti-sl-1,
.ti-sl-2 {
  transition: transform 0.28s cubic-bezier(0.32, 1.28, 0.48, 1);
}
:where(button):hover .ti-sl-1 {
  transform: translateX(4px);
}
:where(button):hover .ti-sl-2 {
  transform: translateX(-4px);
}

/* 添加 + 旋转 90° */
.ti-plus {
  transition: transform 0.28s cubic-bezier(0.32, 1.28, 0.48, 1);
}
:where(button):hover .ti-plus {
  transform: rotate(90deg);
}

/* 太阳/月亮轻转 */
.ti-sun,
.ti-moon {
  transition: transform 0.34s cubic-bezier(0.32, 1.28, 0.48, 1);
}
:where(button):hover .ti-sun {
  transform: rotate(28deg) scale(1.08);
}
:where(button):hover .ti-moon {
  transform: rotate(-16deg) scale(1.08);
}

/* 下拉箭头翻转 */
.ti-chevron {
  transition: transform 0.26s cubic-bezier(0.32, 1.28, 0.48, 1);
}
.ti-chevron.active,
.ti-wrap.active .ti-chevron {
  transform: rotate(180deg);
}

/* TV 红点悬浮呼吸 */
.ti-tv-dot {
  transition: transform 0.24s cubic-bezier(0.32, 1.28, 0.48, 1);
  transform-origin: 17.2px 8.6px;
}
:where(button):hover .ti-tv-dot {
  transform: scale(1.45);
}

/* 片库四格轻浮 */
:where(button, .dock-btn):hover .ti-library {
  transform: scale(1.08);
}
</style>
