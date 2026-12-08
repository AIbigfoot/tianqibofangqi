//! 内嵌手机/平板响应式 PWA 与客厅无线遥控器前端资源（单文件零构建依赖）。

pub const PWA_MANIFEST: &str = r##"{
  "name": "Nior · Private Cinema",
  "short_name": "Nior",
  "start_url": "/",
  "display": "standalone",
  "background_color": "#0b0d14",
  "theme_color": "#0b0d14",
  "description": "局域网私有影院串流与客厅无线遥控器"
}"##;

pub const PWA_HTML: &str = r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,viewport-fit=cover" />
<meta name="apple-mobile-web-app-capable" content="yes" />
<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent" />
<link rel="manifest" href="/manifest.webmanifest" />
<title>Nior · 移动影院 & 客厅遥控</title>
<style>
  :root {
    --bg: #0a0c12;
    --surface: rgba(255,255,255,0.06);
    --border: rgba(255,255,255,0.12);
    --text: #f3f5fb;
    --muted: rgba(243,245,251,0.58);
    --accent: #6c8cff;
    --gold: #f5b942;
    --danger: #ff5d6c;
  }
  * { box-sizing: border-box; -webkit-tap-highlight-color: transparent; }
  body {
    margin: 0; font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "Segoe UI", sans-serif;
    background: radial-gradient(circle at top, #171d2f 0%, var(--bg) 55%);
    color: var(--text); min-height: 100vh; padding-bottom: 74px;
  }
  header {
    position: sticky; top: 0; z-index: 20; backdrop-filter: blur(18px);
    background: rgba(10,12,18,0.82); border-bottom: 1px solid var(--border);
    padding: 12px 16px; display: flex; align-items: center; gap: 10px;
  }
  .logo { font-weight: 700; font-size: 16px; letter-spacing: 0.3px; white-space: nowrap; }
  .search {
    flex: 1; background: var(--surface); border: 1px solid var(--border);
    border-radius: 999px; color: var(--text); padding: 8px 14px; font-size: 14px; outline: none;
  }
  .search:focus { border-color: var(--accent); }
  .pill {
    background: var(--surface); border: 1px solid var(--border); color: var(--text);
    border-radius: 10px; padding: 7px 11px; font-size: 12px; cursor: pointer;
  }
  main { padding: 14px; max-width: 1120px; margin: 0 auto; }
  .grid {
    display: grid; grid-template-columns: repeat(auto-fill, minmax(145px, 1fr)); gap: 12px;
  }
  .card {
    background: var(--surface); border: 1px solid var(--border); border-radius: 14px;
    overflow: hidden; cursor: pointer; transition: transform .16s ease, border-color .16s ease;
  }
  .card:active { transform: scale(0.97); }
  .poster {
    width: 100%; aspect-ratio: 2/3; object-fit: cover; display: block;
    background: linear-gradient(135deg, #1b2235, #101420);
  }
  .meta { padding: 8px 10px; }
  .title {
    font-size: 13px; font-weight: 600; line-height: 1.3;
    display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden;
  }
  .sub { font-size: 11px; color: var(--muted); margin-top: 4px; display: flex; justify-content: space-between; }
  .load-more {
    display: block; width: 100%; margin: 18px 0; padding: 12px; border-radius: 12px;
    background: var(--surface); border: 1px solid var(--border); color: var(--text); font-size: 14px;
  }
  /* 遥控器视图 */
  .remote-wrap { max-width: 420px; margin: 8px auto; display: flex; flex-direction: column; gap: 16px; }
  .remote-card {
    background: var(--surface); border: 1px solid var(--border); border-radius: 20px; padding: 18px;
  }
  .dpad {
    display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px; max-width: 240px; margin: 0 auto;
  }
  .rbtn {
    background: rgba(255,255,255,0.08); border: 1px solid var(--border); color: var(--text);
    border-radius: 14px; height: 54px; font-size: 16px; font-weight: 600; cursor: pointer;
    display: flex; align-items: center; justify-content: center; user-select: none;
  }
  .rbtn:active { background: var(--accent); transform: scale(0.95); }
  .rbtn.primary { background: rgba(108,140,255,0.28); border-color: rgba(108,140,255,0.65); }
  .rbtn.danger { background: rgba(255,93,108,0.2); border-color: rgba(255,93,108,0.5); color: #ffd1d6; }
  .row3 { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px; }
  .row2 { display: grid; grid-template-columns: repeat(2, 1fr); gap: 10px; }
  /* 播放器弹窗 */
  .modal {
    position: fixed; inset: 0; z-index: 40; background: rgba(6,8,14,0.92);
    backdrop-filter: blur(18px); display: none; flex-direction: column; padding: 14px; overflow-y: auto;
  }
  .modal.open { display: flex; }
  video {
    width: 100%; max-height: 58vh; background: #000; border-radius: 14px; margin-top: 10px;
  }
  .m-actions { display: flex; gap: 10px; flex-wrap: wrap; margin-top: 14px; }
  /* 底部导航 */
  nav {
    position: fixed; left: 0; right: 0; bottom: 0; z-index: 30;
    backdrop-filter: blur(18px); background: rgba(10,12,18,0.88);
    border-top: 1px solid var(--border); display: grid; grid-template-columns: 1fr 1fr;
    padding: 8px 12px calc(8px + env(safe-area-inset-bottom));
  }
  .nav-btn {
    background: none; border: none; color: var(--muted); font-size: 13px; padding: 6px;
    border-radius: 10px; cursor: pointer; font-weight: 600;
  }
  .nav-btn.active { color: #fff; background: rgba(108,140,255,0.22); }
  .toast {
    position: fixed; left: 50%; bottom: 84px; transform: translateX(-50%); z-index: 60;
    background: rgba(20,24,36,0.96); border: 1px solid var(--border); color: #fff;
    padding: 9px 16px; border-radius: 999px; font-size: 13px; display: none;
  }
</style>
</head>
<body>
<header>
  <div class="logo" style="display:flex;align-items:center;gap:7px;">
    <svg viewBox="0 0 64 64" width="22" height="22" fill="none"><rect x="2" y="2" width="60" height="60" rx="15" fill="#181b26"/><path d="M16 48V18C16 16.9 16.9 16 18 16H22.2L42 40.5V28H48V46C48 47.1 47.1 48 46 48H41.8L22 23.5V48H16Z" fill="#F8FAFC"/><circle cx="45" cy="18.5" r="5" fill="#EF4444"/></svg>
    <span>Nior</span>
  </div>
  <input id="q" class="search" type="search" placeholder="搜索片名、番号、标签..." />
  <button id="pinBtn" class="pill" title="设置配对 PIN">🔑 PIN</button>
</header>

<main>
  <section id="view-library">
    <div id="stats" style="font-size:12px;color:var(--muted);margin-bottom:10px;">正在连接影院库...</div>
    <div id="grid" class="grid"></div>
    <button id="moreBtn" class="load-more" style="display:none;">加载更多影片</button>
  </section>

  <section id="view-remote" style="display:none;">
    <div class="remote-wrap">
      <div class="remote-card">
        <div style="font-size:13px;color:var(--muted);margin-bottom:12px;text-align:center;">
          客厅 HTPC 方向导航（配合桌面 F10 影院模式）
        </div>
        <div class="dpad">
          <div></div>
          <button class="rbtn" data-act="dpad_up">▲</button>
          <div></div>
          <button class="rbtn" data-act="dpad_left">◀</button>
          <button class="rbtn primary" data-act="dpad_ok">OK</button>
          <button class="rbtn" data-act="dpad_right">▶</button>
          <div></div>
          <button class="rbtn" data-act="dpad_down">▼</button>
          <button class="rbtn" data-act="dpad_back">↩</button>
        </div>
      </div>

      <div class="remote-card">
        <div class="row3" style="margin-bottom:10px;">
          <button class="rbtn" data-act="seek_rel" data-val="-15">-15s</button>
          <button class="rbtn primary" data-act="play_pause">⏯ 播放/暂停</button>
          <button class="rbtn" data-act="seek_rel" data-val="15">+15s</button>
        </div>
        <div class="row3" style="margin-bottom:10px;">
          <button class="rbtn" data-act="volume_delta" data-val="-10">🔉 音量-</button>
          <button class="rbtn" data-act="mute">🔇 静音</button>
          <button class="rbtn" data-act="volume_delta" data-val="10">🔊 音量+</button>
        </div>
        <div class="row2">
          <button class="rbtn" data-act="sub_toggle">💬 切换字幕</button>
          <button class="rbtn" data-act="fullscreen">⛶ 全屏切换</button>
        </div>
      </div>

      <div class="remote-card">
        <button class="rbtn danger" style="width:100%;" data-act="boss_key">🛡️ 一键隐身（老板键）</button>
      </div>
    </div>
  </section>
</main>

<div id="playerModal" class="modal">
  <div style="display:flex;align-items:center;justify-content:space-between;gap:10px;">
    <div id="mTitle" style="font-size:16px;font-weight:700;"></div>
    <button id="closeModal" class="pill">✕ 关闭</button>
  </div>
  <div id="mMeta" style="font-size:12px;color:var(--muted);margin-top:4px;"></div>
  <video id="video" controls playsinline preload="metadata"></video>
  <div class="m-actions">
    <button id="castBtn" class="pill" style="background:rgba(108,140,255,0.28);border-color:rgba(108,140,255,0.65);">📺 在电脑端立即播放</button>
    <button id="peakBtn" class="pill" style="display:none;background:rgba(245,185,66,0.22);border-color:rgba(245,185,66,0.6);">🔥 空降高能瞬间</button>
  </div>
  <div id="mOverview" style="font-size:13px;line-height:1.6;color:var(--muted);margin-top:12px;"></div>
</div>

<nav>
  <button class="nav-btn active" id="tabLib">🎬 移动片库</button>
  <button class="nav-btn" id="tabRem">🎮 客厅遥控</button>
</nav>
<div id="toast" class="toast"></div>

<script>
let offset = 0, limit = 36, total = 0, query = '', currentItem = null;
const getPin = () => localStorage.getItem('cinema_lan_pin') || '';
const headers = () => getPin() ? { 'X-Cinema-Pin': getPin() } : {};
const toast = (msg) => {
  const el = document.getElementById('toast');
  el.textContent = msg; el.style.display = 'block';
  clearTimeout(window.__t); window.__t = setTimeout(() => el.style.display = 'none', 2200);
};
const fmtDur = (ms) => {
  if (!ms) return '';
  const m = Math.round(ms / 60000);
  return m >= 60 ? `${Math.floor(m/60)}h${m%60}m` : `${m}m`;
};

async function fetchItems(reset = false) {
  if (reset) { offset = 0; document.getElementById('grid').innerHTML = ''; }
  const url = `/api/items?limit=${limit}&offset=${offset}&q=${encodeURIComponent(query)}`;
  const res = await fetch(url, { headers: headers() });
  if (res.status === 401) { toast('需要配对 PIN，请点右上角 🔑 PIN'); return; }
  const data = await res.json();
  total = data.total || 0;
  document.getElementById('stats').textContent = `共 ${total} 部影片 · 局域网原画 HTTP Range 串流就绪`;
  const grid = document.getElementById('grid');
  for (const it of (data.items || [])) {
    const card = document.createElement('div');
    card.className = 'card';
    const pinQ = getPin() ? `?pin=${encodeURIComponent(getPin())}` : '';
    card.innerHTML = `
      <img class="poster" loading="lazy" src="/api/thumb/${encodeURIComponent(it.id)}${pinQ}" onerror="this.style.opacity=0.25" />
      <div class="meta">
        <div class="title">${(it.title || '').replace(/</g,'&lt;')}</div>
        <div class="sub"><span>${it.external_code || it.year || ''}</span><span>${fmtDur(it.duration_ms)}</span></div>
      </div>`;
    card.onclick = () => openItem(it.id);
    grid.appendChild(card);
  }
  offset += (data.items || []).length;
  document.getElementById('moreBtn').style.display = offset < total ? 'block' : 'none';
}

async function openItem(id) {
  const res = await fetch(`/api/items/${encodeURIComponent(id)}`, { headers: headers() });
  if (!res.ok) { toast('无法加载影片详情'); return; }
  const it = await res.json();
  currentItem = it;
  document.getElementById('mTitle').textContent = it.title || '未命名';
  document.getElementById('mMeta').textContent = [it.external_code, it.year, fmtDur(it.duration_ms), (it.tags||[]).slice(0,5).join(' · ')].filter(Boolean).join('  |  ');
  document.getElementById('mOverview').textContent = it.overview || '';
  const pinQ = getPin() ? `?pin=${encodeURIComponent(getPin())}` : '';
  const v = document.getElementById('video');
  v.src = `/api/stream/${encodeURIComponent(id)}${pinQ}`;
  const peakBtn = document.getElementById('peakBtn');
  if (it.peak_ms && it.peak_ms > 0) {
    peakBtn.style.display = 'inline-block';
    peakBtn.onclick = () => { v.currentTime = it.peak_ms / 1000; v.play(); toast('已空降高能片段'); };
  } else {
    peakBtn.style.display = 'none';
  }
  document.getElementById('playerModal').classList.add('open');
}

async function sendRemote(action, value = null) {
  const res = await fetch('/api/remote', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', ...headers() },
    body: JSON.stringify({ action, value })
  });
  if (res.status === 401) { toast('PIN 校验失败，请点击右上角 🔑 PIN'); return; }
  const data = await res.json().catch(() => ({}));
  toast(data.ok ? `已发送指令：${action}` : (data.error || '桌面端遥控未开启'));
}

document.getElementById('closeModal').onclick = () => {
  const v = document.getElementById('video'); v.pause(); v.removeAttribute('src'); v.load();
  document.getElementById('playerModal').classList.remove('open');
};
document.getElementById('castBtn').onclick = () => {
  if (currentItem) sendRemote('play_item', currentItem.id);
};
document.getElementById('moreBtn').onclick = () => fetchItems(false);
let searchTimer;
document.getElementById('q').oninput = (e) => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => { query = e.target.value.trim(); fetchItems(true); }, 260);
};
document.getElementById('pinBtn').onclick = () => {
  const p = prompt('输入桌面端显示的 4 位配对 PIN（留空清除）', getPin());
  if (p !== null) { localStorage.setItem('cinema_lan_pin', p.trim()); fetchItems(true); toast('PIN 已更新'); }
};
document.getElementById('tabLib').onclick = () => {
  document.getElementById('view-library').style.display = 'block';
  document.getElementById('view-remote').style.display = 'none';
  document.getElementById('tabLib').classList.add('active');
  document.getElementById('tabRem').classList.remove('active');
};
document.getElementById('tabRem').onclick = () => {
  document.getElementById('view-library').style.display = 'none';
  document.getElementById('view-remote').style.display = 'block';
  document.getElementById('tabRem').classList.add('active');
  document.getElementById('tabLib').classList.remove('active');
};
document.querySelectorAll('[data-act]').forEach(btn => {
  btn.onclick = () => sendRemote(btn.dataset.act, btn.dataset.val || null);
});
fetchItems(true);
</script>
</body>
</html>
"##;
