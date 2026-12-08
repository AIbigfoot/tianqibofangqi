import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const frontendDir = resolve(__dirname, '..');
const legacyUiDir = resolve(frontendDir, '../ui');
const publicDir = resolve(frontendDir, 'public');

mkdirSync(publicDir, { recursive: true });
copyFileSync(resolve(legacyUiDir, 'styles.css'), resolve(publicDir, 'styles.css'));
copyFileSync(resolve(legacyUiDir, 'app.js'), resolve(publicDir, 'app.js'));

// 基于主布局生成 Vite 入口 index.html：挂载 Vue 3 虚拟海报墙与安全护盾
let html = readFileSync(resolve(legacyUiDir, 'index.html'), 'utf-8');
html = html.replace(
  '<div id="grid" class="grid"></div>',
  '<div id="grid" class="grid hidden"></div>\n        <div id="vue-wall-mount"></div>',
);
html = html.replace(
  '<script src="app.js"></script>',
  '<div id="vue-root"></div>\n    <script type="module" src="/src/entries/main.ts"></script>',
);
writeFileSync(resolve(frontendDir, 'index.html'), html, 'utf-8');
console.log('[sync-public] synced styles.css, app.js and generated frontend/index.html');
