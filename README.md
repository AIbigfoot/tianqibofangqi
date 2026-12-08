# Nior — Private Cinema (`tianqibofangqi`)

> **Rust 四层六边形核心 + Tauri v2 + 原生 `libmpv` GPU 硬解引擎 + 多屏同播 + F10 主机大屏模式**  
> 为本地海量片库与多源视听爱好者打造的原生桌面私人超级影院。

[![CI & Release](https://github.com/AIbigfoot/tianqibofangqi/actions/workflows/ci-release.yml/badge.svg)](https://github.com/AIbigfoot/tianqibofangqi/actions/workflows/ci-release.yml)
![Version](https://img.shields.io/badge/Release-v1.0.0-brightgreen)
![Rust](https://img.shields.io/badge/Rust-1.80%2B-orange?logo=rust)
![Tauri](https://img.shields.io/badge/Tauri-v2-24C8DB?logo=tauri)
![Vue](https://img.shields.io/badge/Frontend-Vue%203%20%2B%20TS%20%2B%20Vite-42b883?logo=vuedotjs)
![Engine](https://img.shields.io/badge/Player-libmpv%20GPU%20HWDEC-purple)

---

## 核心特性（Core Highlights）

- **原生 `libmpv` GPU 硬件解码引擎**：默认开启 `hwdec=auto-safe`（支持 `d3d11va` / `nvdec` / `vulkan` 切换），轻松驾驭 4K HEVC/AV1 与多路并发播放；零 FFmpeg 依赖实现卡片悬停实时片段预览与关键帧抽帧。
- **独家多屏同步播放**：独立 `libmpv` 多实例 + 解码配额保护 + 单路/并发发声自由切换 + 悬浮倍速与控制条。
- **F10 沉浸式主机大屏模式（HTPC Console Mode）**：环境光海报交叉淡化、全键盘方向键导航、大模型（LLM）结合高赞短评生成的结构化推荐看点横排。
- **万级片库极速架构**：SQLite FTS5 全文检索 + 零改表通用多维标签系统 + 分页检索与零 N+1 查询 + `cinema-asset://` 零拷贝自定义协议（自动生成 360px WebP 缩略图缓存）+ 事件驱动封面刷新。
- **完整字幕工具箱**：支持原生文件选择器一键加载本地 `.srt/.ass/.vtt` 外挂字幕、±0.1s / ±0.5s 实时时间轴微调（同时作用于叠层与内嵌轨道）、迅雷在线字幕检索，以及可持续扩展的端侧 AI 字幕协议。
- **私密影院级隐私护盾**：
  - **全局老板键（Boss Key）**：自定义全局快捷键（默认 `Alt+X`），毫秒级全路静音暂停 + 隐藏全部画面与悬浮窗驻留系统托盘。
  - **PIN 应用锁**：加盐迭代 SHA-256 哈希保护，支持启动锁定、空闲自动锁定与老板键恢复自动上锁。
  - **系统凭据加密托管**：通过 Windows Credential Manager（`keyring`）加密保存 LLM API Key 与站点 Cookie，自动迁移并清除数据库历史明文。

---

## 系统架构（Hexagonal Rust Architecture）

```mermaid
flowchart TB
    UI["L0 桌面交互层 (Tauri v2 多窗口 + cinema-asset:// 零拷贝协议)"]
    APP["L1 应用编排层 (crates/app: Import / Search / Playback / Subtitle / Portability)"]
    DOM["L2 纯领域规则层 (crates/domain: 端口 Trait / 组合筛选 / 续播策略 / 标签派生)"]
    ADP["L3 外部适配器 (crates/adapters: libmpv 硬解 / 在线源 / 元数据刮削 / LLM / ASR)"]
    INF["L4 基础设施层 (crates/infra: SQLite + FTS5 + 自动备份迁移 + 仓储)"]

    UI --> APP
    APP --> DOM
    APP --> ADP
    APP --> INF
    ADP --> DOM
    INF --> DOM
```

---

## 快速开始（Quick Start）

### 方式一：直接下载（推荐）
前往 [GitHub Releases](https://github.com/AIbigfoot/tianqibofangqi/releases) 下载：
- **安装包**：`AI Cinema_*_x64-setup.exe`（Windows NSIS 一键安装）
- **绿色便携版**：`AI-Cinema-windows-x64-portable.zip`（内置 `libmpv-2.dll` 与 `yt-dlp.exe`，解压双击即用）

### 方式二：本地源码开发与隔离沙盒运行

前置依赖：Windows 10/11 + Rust Stable（`rustup`）+ `libmpv-2.dll`（放在可执行文件同目录或通过 `CINEMA_LIBMPV` 指定）。

```powershell
# 1. 运行核心四层单元测试与契约测试
cargo test --workspace

# 2. 运行桌面端单元测试（含零拷贝缩略图与隐私锁测试）
Set-Location src-tauri
cargo test

# 3. 使用隔离沙盒数据目录启动开发态（严禁直接拿生产库做破坏性实验）
powershell -ExecutionPolicy Bypass -File scripts/dev-sandbox.ps1 -Run
```

> **数据目录指定**：支持通过环境变量 `CINEMA_DATA_DIR` 指定元数据根目录（含 `cinema.db`、`posters/`、`thumbs/`、`shots/`、`trailers/`）。生产库快照备份可使用 `scripts/backup-db.ps1`。

### 方式三：一核多端 NAS / Docker 部署与手机遥控（`cinema-server`）

除桌面端内置「一键开启局域网服务（✨ AI 大脑 → 📡 多端串流 / 遥控）」外，还可将同一核心以极轻无头服务部署在群晖/威联通/Linux NAS：

```bash
# 使用 Docker Compose 启动无头服务端（默认端口 8765）
docker compose up -d --build
```

同一局域网下用手机 / iPad 浏览器打开 `http://<局域网IP>:8765`，即可：
- 浏览万级海报墙，原生 **HTTP Range (`206 Partial Content`)** 零转码流畅拖拽播放；
- 切换到 **🎮 客厅无线遥控器** 操控桌面端播放与 F10 HTPC 影院模式，或将手机选中的影片一键投屏到电脑端播放。

---

## 演进路线图（Roadmap）

- [x] **Step 0**：工程基线、剧集父子归组（schema v10）与生产库隔离沙盒
- [x] **Step 1 (v0.2.0)**：`libmpv` `mpv_free` 泄漏修复 + 默认 GPU 硬解、千级片库分页与零拷贝 WebP 缩略图、字幕选择器与时间轴微调、全局老板键 / PIN 应用锁 / 凭据加密、CI/CD 自动打包
- [x] **Step 2 (v0.3.0)**：后端 Command 模块化拆解 + 前端现代化（Vue 3 + TypeScript + Vite + `@tanstack/vue-virtual` 虚拟滚动海报墙）
- [x] **Step 3 (v0.4.0)**：真·端侧 GPU 实时双语 AI 字幕（Whisper.cpp Vulkan/CUDA 热驻服务 / SenseVoice + 模型管理器 + `.srt/.ass` 双语导出）+ AI 自然语言搜片 + 翻译与同义标签归一 + 代理多引擎联网搜索
- [x] **Step 4 (v0.5.0)**：内置 GLSL 画质预设（Anime4K / CAS / HDR / 暗部提亮）+ 实时 EQ/旋转/A-B循环/高清截图、进度条 WebP 雪碧图预览、时间点书签（v11）、F10 手柄原生适配与 Cinema Doctor 体检面板
- [x] **Step 5 (v0.8.0)**：WebDAV/NAS 云盘源、Kodi/Emby 标准 `.nfo` 双向互通、去重与 Dry-Run 安全重命名工作台、qBittorrent/Aria2 下载闭环与油猴脚本、Bangumi/TMDB 多源刮削 + 内置登录窗、声明式站点插件引擎 + 本地 Range 流式代理 + 追更订阅（v12）
- [x] **Step 6 (v1.0.0)**：多模态 AI 向量索引（语义相似推荐 + 视觉指纹「以图搜片」、schema v13）、AI 时间轴高能曲线与一键空降峰值、一核多端 `cinema-server`（无头 NAS/Docker 服务 + 手机平板 PWA 原画串流 + 客厅无线遥控器）、跨平台抽象边界与版本更新检查

---

## English Summary

**AI Cinema (`tianqibofangqi`) v1.0.0** is a flagship native desktop & LAN home theater powered by a **hexagonal Rust workspace**, **Tauri v2**, **Vue 3 + TypeScript + Vite**, **SQLite (FTS5)**, and **native `libmpv` GPU hardware decoding**. Highlights include synchronized multi-screen playback, GLSL Anime4K/CAS shaders, local GPU real-time bilingual AI subtitles, multimodal semantic & visual image search, AI timeline energy curves, WebDAV/NFO/qBittorrent/Aria2/declarative source plugins, and an embedded + Docker-ready `cinema-server` with Mobile PWA streaming and a living-room wireless remote.
