import { createApp } from 'vue';
import '@/styles/tokens.css';
import MainVueApp from '@/apps/MainVueApp.vue';

const root = document.getElementById('vue-root');
if (root) {
  createApp(MainVueApp).mount(root);
}

// Vue 3 虚拟海报墙与安全护盾挂载完毕后再加载既有交互桥接脚本，确保零竞态
const legacyScript = document.createElement('script');
legacyScript.src = './app.js';
document.body.appendChild(legacyScript);
