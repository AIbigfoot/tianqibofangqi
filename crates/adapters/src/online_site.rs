//! P-01 实现：在线站点源（联网导入）。
//!
//! **本文件是什么**：`OnlineSiteProvider` 是 [`SourceKind::OnlineSite`] 的 L3 实现。
//! 用户粘贴一个**网站地址**（首页或站内任意一页）。本提供者自己找到影片列表、
//! 顺着分页把标题和详情页地址收齐，封面按需缓存到本地海报目录。播放时如果没有
//! 可直接交给播放内核的地址，才把影片写入临时缓冲（不是「下载保存」）。
//! 它是「发现」与「解析」分离端口契约的又一个实现——只加实现，不改 L2 端口与 L1 流程。
//!
//! **与既有 `DirectUrlProvider` 的关系**：两者都是「在线」源、都产出可直接交给播放
//! 内核的引用，但职责不同。`DirectUrlProvider` 只处理**单个视频直链**（源本身即为
//! 一条候选，`open` 直接原样返回该直链）；本提供者处理**站点页面**，需要先把页面
//! 展开成多条候选，再把详情页「展开成」一个本地缓存文件。
//!
//! **为什么是「边下边播」而不是把直链交给播放内核**（实测结论，见架构文档 A.20）：
//! 目标站点走 Cloudflare，`mpv`（libcurl）直连其 CDN 一律 `[curl] error: SSL connect
//! error` / `loading failed`——只有 yt-dlp 自带的 curl_cffi 指纹伪装能取到流。因此
//! `open` 不再解析直链，而是让 yt-dlp 把影片写到 `<数据目录>/streams/<hash>.mp4`，
//! 播放内核打开这个**正在增长**的本地文件即可（实测该站 mp4 的 `moov` 在文件头，
//! 下载到 100MB+ 时 mpv 已能读出完整时长 910s）。
//!
//! **为什么 `open` 必须立刻返回**：Tauri 的同步命令跑在**主线程**上，命令体里任何
//! 阻塞都会冻结整个界面（包括 webview 渲染）。旧实现里 `open` 要串两次 yt-dlp
//! （抓封面 + 解析直链，合计约 10 秒），这就是「点击播放后软件卡住」的根因。
//! 现在 `open` 只做「算路径 + 起一个分离的下载子进程」，毫秒级返回；文件尚未长成
//! 时播放内核会先装载失败，由组合根在心跳里补一次 `loadfile`（见 `poll_screens`）。
//!
//! **为什么用子进程而不是内置 HTTP**：站点通常是动态页面、带登录/防盗链/多编码流，
//! 用纯 HTTP 抓 HTML 再解析既脆弱又无法覆盖各类站点；yt-dlp 已把这些「如何取流地址
//! 与请求头」的知识沉淀在稳定 CLI 契约里（`-j` / `--write-info-json`），因此本层只做
//! **子进程编排 + 取字段**，不引入 reqwest/tokio 等网络依赖，保持 L3 依赖方向干净
//! （仅 `cinema_domain` + 标准库 + serde_json）。
//!
//! **发现为什么要分两条路径**（实测结论，见架构文档 A.18）：
//! yt-dlp 的 `--flat-playlist --dump-single-json` 只对**自己写了 extractor 的站点**
//! 有效；对没有 extractor 的站点（如 hanime1.me），列表页会直接报
//! `Unsupported URL`。但这类站点的列表页 HTML 结构稳定，且 yt-dlp 在报错**之前**
//! 已经把页面抓了下来。因此 `discover` 先走路径一（结构化枚举，覆盖 yt-dlp 原生
//! 支持的站点），拿不到条目再走路径二（`--write-pages` 落盘页面 → 自行解析卡片）。
//! 详情页解析（`open`）不受影响，因为 yt-dlp 对**单集页面**能正常取到直链。
//!
//! **反爬前提**：目标站点走 Cloudflare，普通请求返回 403；yt-dlp 需带
//! `--impersonate chrome`（其自带的 curl_cffi 指纹伪装）才能取到页面。
//! 该参数对本文件的每次真实调用都必须携带，否则站点侧 403。

use std::collections::{HashMap, HashSet};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cinema_domain::error::{PortError, Result};
use cinema_domain::model::{
    DiscoverStat, DiscoveredItem, MediaItem, MediaSource, PlayableRef, ScrapedComment, SourceKind,
    StreamFacts,
};
use cinema_domain::ports::media_source::{DiscoverSink, MediaSourceProvider};

// ---------------------------------------------------------------------------
// 分离下载：状态、句柄与登记表
// ---------------------------------------------------------------------------

/// 一次分离下载的当前状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadState {
    /// 已登记，进程仍在运行（文件还在增长）。
    Running,
    /// 进程已正常退出（文件已完整）。
    Finished,
    /// 进程非正常退出，附诊断片段（供错误卡显示）。
    Failed(String),
    /// 未登记：例如文件是上一次会话留下的完整文件，或本次尚未发起下载。
    Unknown,
}

/// 一个分离下载的句柄：能被查询状态与终止。
///
/// 之所以抽象成接口：单测环境不该真的拉起几分钟的下载进程，注入替身即可对
/// 「什么时候起下载、什么时候复用、什么时候停」逐条断言。
pub trait DownloadHandle: Send {
    /// 轮询一次进度：仍在运行返回 `None`，已结束返回终态（实现须缓存终态，
    /// 重复轮询结果一致）。
    fn poll(&mut self) -> Option<DownloadState>;
    /// 终止并回收子进程（窗口关闭 / 程序退出时防止孤儿进程残留）。
    fn kill(&mut self);
}

/// 分离下载的登记表：本地缓存文件路径 → 下载句柄 / 终态。
///
/// 它跨命令存活（挂在组合根的 `AppState` 上），因此「同一条目重复点播放」不会
/// 重复起下载；窗口关闭时由组合根调 [`DownloadRegistry::stop`] 收尾。
#[derive(Default)]
pub struct DownloadRegistry {
    slots: Mutex<HashMap<PathBuf, Slot>>,
}

enum Slot {
    Running(Box<dyn DownloadHandle>),
    Settled(DownloadState),
}

impl DownloadRegistry {
    /// 空登记表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一个刚起的下载。
    pub fn register(&self, target: PathBuf, handle: Box<dyn DownloadHandle>) {
        if let Ok(mut slots) = self.slots.lock() {
            slots.insert(target, Slot::Running(handle));
        }
    }

    /// 查询某本地缓存文件的下载状态。
    pub fn state(&self, target: &Path) -> DownloadState {
        let Ok(mut slots) = self.slots.lock() else {
            return DownloadState::Unknown;
        };
        let settled = {
            let Some(slot) = slots.get_mut(target) else {
                return DownloadState::Unknown;
            };
            match slot {
                Slot::Settled(state) => return state.clone(),
                Slot::Running(handle) => match handle.poll() {
                    None => return DownloadState::Running,
                    Some(state) => state,
                },
            }
        };
        // 进程已结束：换成终态，后续轮询不再触碰进程
        slots.insert(target.to_path_buf(), Slot::Settled(settled.clone()));
        settled
    }

    /// 终止某文件的下载（无登记时什么都不做）。
    pub fn stop(&self, target: &Path) {
        if let Ok(mut slots) = self.slots.lock() {
            if let Some(Slot::Running(handle)) = slots.get_mut(target) {
                handle.kill();
            }
            slots.remove(target);
        }
    }

    /// 终止全部下载（退出多屏 / 关闭播放 / 程序退出时调用）。
    pub fn stop_all(&self) {
        if let Ok(mut slots) = self.slots.lock() {
            for slot in slots.values_mut() {
                if let Slot::Running(handle) = slot {
                    handle.kill();
                }
            }
            slots.clear();
        }
    }
}

// ---------------------------------------------------------------------------
// 进程运行器（可注入，便于离线单测）
// ---------------------------------------------------------------------------

/// 运行外部程序的抽象。
///
/// 之所以做成可注入接口：`OnlineSiteProvider` 的真实依赖是「外部进程 + 网络」，
/// 单测环境既无网络也不该真的拉起 yt-dlp，注入一个替身即可对「命令行参数、页面
/// 解析、封面落盘与缓存复用」逐条断言，而不用去连真实站点。
pub trait ProcessRunner: Send + Sync {
    /// 运行外部程序并返回标准输出文本；失败返回 [`PortError::Backend`]（含 stderr 片段）。
    ///
    /// `cwd` 指定子进程工作目录：yt-dlp 的 `--write-pages` **只把页面写到当前目录**
    /// （文件名由 URL 派生），因此必须能控制工作目录，否则会把调试文件散落到
    /// 主程序的启动目录里。
    fn run(&self, program: &Path, args: &[String], cwd: Option<&Path>) -> Result<String>;

    /// 启动一个**分离**子进程（不等待退出），stdout/stderr 落到 `log` 指定文件。
    ///
    /// 与 [`ProcessRunner::run`] 的区别是「不等待」：边下边播的下载要跑几分钟，必须
    /// 立刻拿到句柄交给 [`DownloadRegistry`]，命令才不会阻塞界面。日志落文件而不是
    /// 管道，是因为没有线程去持续读它——写满管道缓冲会把下载卡死。
    fn spawn(&self, program: &Path, args: &[String], log: &Path) -> Result<Box<dyn DownloadHandle>>;
}

/// 一次同站 JSON POST 的结果。cookie 只记录站点自己 `Set-Cookie` 的内容。
pub(crate) struct JsonReply {
    status: u16,
    body: String,
    set_cookies: Vec<String>,
}

/// 站点公开的空 JSON POST。用来领取账户和播放凭证，不伪造 cookie。
pub(crate) trait SiteJsonPost: Send + Sync {
    fn post_empty_json(&self, url: &str, cookie: &str, referer: &str) -> Result<JsonReply>;
}

struct UreqJsonPost;

impl SiteJsonPost for UreqJsonPost {
    fn post_empty_json(&self, url: &str, cookie: &str, referer: &str) -> Result<JsonReply> {
        let origin = url_origin(referer);
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(20))
            .redirects(0)
            .build();
        let mut req = agent
            .post(url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json")
            .set("Referer", referer);
        if !origin.is_empty() {
            req = req.set("Origin", &origin);
        }
        if !cookie.is_empty() {
            req = req.set("Cookie", cookie);
        }
        let response = match req.send_string("{}") {
            Ok(response) => response,
            Err(ureq::Error::Status(_, response)) => response,
            Err(err) => {
                return Err(PortError::Backend(format!("播放接口不可用：{err}")));
            }
        };
        let status = response.status();
        let set_cookies = response
            .all("set-cookie")
            .into_iter()
            .map(str::to_owned)
            .collect();
        let body = response.into_string().unwrap_or_default();
        Ok(JsonReply {
            status,
            body,
            set_cookies,
        })
    }
}

/// 真实实现：拉起子进程并带超时收集 stdout/stderr。
///
/// **为何不用 `Command::output()`**：它内部会阻塞等待子进程退出，没有超时机制；
/// 一旦 yt-dlp 因站点卡住/等待输入而长期不返回，就会永久阻塞扫描线程。这里改为
/// `spawn()` + 两个读取线程 draining 管道 + 主线程 `try_wait()` 轮询并设截止时间，
/// 超时即 `kill()`，保证任何情况下都有界返回。
#[derive(Debug, Clone)]
pub struct SystemProcessRunner {
    timeout: Duration,
}

impl SystemProcessRunner {
    /// 默认 120 秒超时。
    pub fn new() -> Self {
        Self {
            timeout: Duration::from_secs(120),
        }
    }
}

impl Default for SystemProcessRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessRunner for SystemProcessRunner {
    fn run(&self, program: &Path, args: &[String], cwd: Option<&Path>) -> Result<String> {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd {
            command.current_dir(dir);
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW：避免弹出控制台窗口，与项目其它子进程（cinema-asr）保持一致
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = command.spawn().map_err(|e| {
            // 程序不存在（PATH 上没有 yt-dlp / 路径写错）必须给出可读错误
            if e.kind() == std::io::ErrorKind::NotFound {
                PortError::Backend(format!("未找到可执行文件: {}", program.display()))
            } else {
                PortError::Backend(format!("启动子进程失败: {e}"))
            }
        })?;

        // 管道交给独立线程持续读干：主线程只负责轮询退出，避免「写满缓冲」互锁
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PortError::Backend("子进程 stdout 不可用".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| PortError::Backend("子进程 stderr 不可用".into()))?;

        let out_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut pipe = stdout;
            let _ = pipe.read_to_end(&mut buf);
            buf
        });
        let err_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut pipe = stderr;
            let _ = pipe.read_to_end(&mut buf);
            buf
        });

        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait(); // 回收僵尸进程
                        return Err(PortError::Backend(format!(
                            "yt-dlp 超时（{}s）",
                            self.timeout.as_secs()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(PortError::Backend(format!("等待子进程失败: {e}"))),
            }
        };

        // 退出码已拿到，管道随之 EOF，读取线程随即结束，可安全取回缓冲
        let out = out_thread.join().unwrap_or_default();
        let err = err_thread.join().unwrap_or_default();

        if !status.success() {
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "未知".into());
            let err_text = String::from_utf8_lossy(&err);
            return Err(PortError::Backend(format!(
                "yt-dlp 退出码 {code}: {}",
                snippet(err_text.trim(), 200)
            )));
        }

        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn spawn(
        &self,
        program: &Path,
        args: &[String],
        log: &Path,
    ) -> Result<Box<dyn DownloadHandle>> {
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir).map_err(|e| {
                PortError::Backend(format!("建下载日志目录失败（{}）：{e}", dir.display()))
            })?;
        }
        let out = File::create(log)
            .map_err(|e| PortError::Backend(format!("创建下载日志失败（{}）：{e}", log.display())))?;
        let err = out
            .try_clone()
            .map_err(|e| PortError::Backend(format!("复制下载日志句柄失败：{e}")))?;

        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let child = command.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                PortError::Backend(format!("未找到可执行文件: {}", program.display()))
            } else {
                PortError::Backend(format!("启动下载子进程失败: {e}"))
            }
        })?;

        Ok(Box::new(SystemDownload {
            child,
            log: log.to_path_buf(),
            settled: None,
        }))
    }
}

/// 真实下载句柄：持有一个跑着 yt-dlp 的子进程。
struct SystemDownload {
    child: Child,
    log: PathBuf,
    /// 已判定出的终态（进程退出后缓存，避免重复 `try_wait` 与重复读日志）。
    settled: Option<DownloadState>,
}

impl DownloadHandle for SystemDownload {
    fn poll(&mut self) -> Option<DownloadState> {
        if let Some(state) = &self.settled {
            return Some(state.clone());
        }
        let status = match self.child.try_wait() {
            Ok(Some(status)) => status,
            Ok(None) => return None,
            Err(e) => {
                let state = DownloadState::Failed(format!("等待下载进程失败：{e}"));
                self.settled = Some(state.clone());
                return Some(state);
            }
        };
        let state = if status.success() {
            DownloadState::Finished
        } else {
            DownloadState::Failed(self.failure_text(status.code()))
        };
        self.settled = Some(state.clone());
        Some(state)
    }

    fn kill(&mut self) {
        if self.settled.is_some() {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait(); // 回收僵尸进程
    }
}

impl SystemDownload {
    /// 组装失败说明：yt-dlp 的错误在 stderr（已落日志），取末尾一行最有信息量。
    fn failure_text(&self, code: Option<i32>) -> String {
        let code = code.map(|c| c.to_string()).unwrap_or_else(|| "未知".into());
        let tail = std::fs::read_to_string(&self.log)
            .ok()
            .map(|text| {
                text.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .next_back()
                    .unwrap_or("")
                    .to_owned()
            })
            .unwrap_or_default();
        if tail.is_empty() {
            format!("yt-dlp 退出码 {code}")
        } else {
            format!("yt-dlp 退出码 {code}：{}", snippet(&tail, 160))
        }
    }
}

// ---------------------------------------------------------------------------
// 在线站点提供者
// ---------------------------------------------------------------------------

/// 在线站点源实现：枚举列表页条目，播放时把影片边下边播到本地缓存文件。
///
/// `covers` 是海报缓存目录（由组合根传入，通常是 `<数据目录>/posters`）；封面以
/// 「确定性文件名」缓存在此处，界面层用「文件是否存在」判断是否显示真实封面。
///
/// `streams` 是影片缓存目录（通常是 `<数据目录>/streams`）。`open` 把条目映射成
/// 该目录下一个确定性命名的 `.mp4`，并让 yt-dlp 后台写入；播放内核打开这个文件。
///
/// `downloads` 是**跨命令存活**的下载登记表（挂在组合根的 `AppState` 上）：
/// 同一条目重复点播放不会重复起下载，窗口关闭时由组合根收尾子进程。
pub struct OnlineSiteProvider {
    /// yt-dlp 可执行文件路径。
    ytdlp: PathBuf,
    /// 海报缓存目录。
    covers: PathBuf,
    /// 影片缓存目录。
    streams: PathBuf,
    /// 下载登记表（与组合根共享）。
    downloads: Arc<DownloadRegistry>,
    /// 进程运行器（真实实现或单测替身）。
    runner: Arc<dyn ProcessRunner>,
    /// 站点公开的 JSON POST（账户引导、播放凭证）。单测注入替身，不连真实站点。
    json_post: Arc<dyn SiteJsonPost>,
    /// 本次提供者生命周期内已经抓到的页面。添加源会先走一遍列表再交给 `discover`，
    /// 同一页不重复联网。
    pages: Mutex<HashMap<String, String>>,
}

/// 详情页抓取结果（只含站点字段，文件落盘由组合根负责）。
///
/// 列表页只给标题与详情页地址；作者 / 类别 / 标签 / 简介 / 时长 / 发行日期 / 番号
/// 都要从详情页补齐。截图恒为一张（站点只有 `og:image` 那张视频帧，没有多图库）。
pub struct OnlineDetail {
    pub title: String,
    pub overview: Option<String>,
    pub duration_ms: Option<i64>,
    pub release_date: Option<String>,
    pub author: Option<String>,
    pub categories: Vec<String>,
    pub tags: Vec<String>,
    pub external_code: Option<String>,
    pub frame_url: Option<String>,
    pub comments: Vec<ScrapedComment>,
    /// 所属播放清单 / 系列名（详情页「清單」区块）。
    pub series: Option<String>,
    /// 清单地址，便于界面跳转到站点查看整个系列。
    pub series_url: Option<String>,
    /// 同系列的其他作品（不含当前条目）。
    pub related: Vec<RelatedWork>,
}

/// 同系列作品：标题 + 详情页地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedWork {
    pub title: String,
    pub url: String,
}

impl OnlineSiteProvider {
    /// 以真实子进程运行器创建提供者。
    pub fn new(
        ytdlp: PathBuf,
        covers: PathBuf,
        streams: PathBuf,
        downloads: Arc<DownloadRegistry>,
    ) -> Self {
        Self::with_runner(ytdlp, covers, streams, downloads, Arc::new(SystemProcessRunner::new()))
    }

    /// 注入自定义运行器（单测使用）。
    pub fn with_runner(
        ytdlp: PathBuf,
        covers: PathBuf,
        streams: PathBuf,
        downloads: Arc<DownloadRegistry>,
        runner: Arc<dyn ProcessRunner>,
    ) -> Self {
        Self {
            ytdlp,
            covers,
            streams,
            downloads,
            runner,
            json_post: Arc::new(UreqJsonPost),
            pages: Mutex::new(HashMap::new()),
        }
    }

    /// 单测替换 JSON POST。
    pub(crate) fn with_json_post(mut self, json_post: Arc<dyn SiteJsonPost>) -> Self {
        self.json_post = json_post;
        self
    }

    fn cached_page(&self, url: &str) -> Option<String> {
        self.pages
            .lock()
            .ok()
            .and_then(|pages| pages.get(&normalize_url(url)).cloned())
    }

    fn remember_page(&self, url: &str, html: &str) {
        if let Ok(mut pages) = self.pages.lock() {
            pages.insert(normalize_url(url), html.to_owned());
        }
    }

    fn forget_page(&self, url: &str) {
        if let Ok(mut pages) = self.pages.lock() {
            pages.remove(&normalize_url(url));
        }
    }

    /// 每个网站一份 Netscape cookie 文件，放在封面目录里，添加源、翻页、详情和播放共用。
    ///
    /// 文件只由 yt-dlp 在访问站点后回写。这里不预填任何 cookie。
    fn cookie_jar(&self, url: &str) -> Option<PathBuf> {
        let host = url_host(url);
        if host.is_empty() || host.contains(['/', '\\', ':']) {
            return None;
        }
        let dir = self.covers.join("site-cookies");
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join(format!("{host}.txt"));
        if !path.is_file() {
            std::fs::write(&path, "# Netscape HTTP Cookie File\n").ok()?;
        }
        Some(path)
    }

    /// 把已保存的、该主机自己发过的 cookie 拼成请求头。文件里没有就不加。
    fn cookie_header(&self, url: &str) -> Option<String> {
        let path = self.cookie_jar(url)?;
        let host = url_host(url);
        let text = std::fs::read_to_string(path).ok()?;
        let mut pairs = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || (line.starts_with('#') && !line.starts_with("#HttpOnly_")) {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 7 {
                continue;
            }
            let domain = cols[0]
                .trim_start_matches("#HttpOnly_")
                .trim_start_matches('.');
            if host != domain && !host.ends_with(&format!(".{domain}")) {
                continue;
            }
            let name = cols[5].trim();
            let value = cols[6].trim();
            if name.is_empty() || value.is_empty() {
                continue;
            }
            pairs.push(format!("{name}={value}"));
        }
        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }

    fn args_with_cookies(&self, url: &str, mut args: Vec<String>) -> Vec<String> {
        if let Some(jar) = self.cookie_jar(url) {
            let at = args.len().saturating_sub(1);
            args.insert(at, "--cookies".to_owned());
            args.insert(at + 1, jar.to_string_lossy().into_owned());
        }
        args
    }

    fn media_headers_for(&self, detail: &str) -> Vec<(String, String)> {
        let mut headers = media_headers(detail);
        if let Some(cookie) = self.cookie_header(detail) {
            headers.push(("Cookie".to_owned(), cookie));
        }
        headers
    }

    fn remember_set_cookies(&self, page_url: &str, headers: &[String]) {
        let Some(path) = self.cookie_jar(page_url) else {
            return;
        };
        let host = url_host(page_url);
        let mut lines: Vec<String> = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .filter(|line| !line.trim().is_empty())
            .collect();
        if lines.is_empty() || !lines[0].starts_with("# Netscape") {
            lines.insert(0, "# Netscape HTTP Cookie File".to_owned());
        }
        for header in headers {
            let Some(row) = netscape_from_set_cookie(header, &host) else {
                continue;
            };
            let name = row.split('\t').nth(5).unwrap_or("");
            lines.retain(|line| {
                let cookie_row = line.starts_with("#HttpOnly_") || !line.starts_with('#');
                !cookie_row || line.split('\t').nth(5).unwrap_or("") != name
            });
            lines.push(row);
        }
        let _ = std::fs::write(path, lines.join("\n") + "\n");
    }

    /// 向站点公开的播放接口要一个可播地址，并把站点发回的 cookie 写入本站 cookie 文件。
    ///
    /// 返回 `Ok(None)` 表示这个站没有该接口（404），调用方可以继续用页面里的直链。
    /// 401 会先做一次账户引导再重试。402 或明确的锁定文案直接失败，不退回裸地址。
    fn official_playback_url(&self, page_url: &str, video_id: &str) -> Result<Option<String>> {
        let origin = url_origin(page_url);
        if origin.is_empty() || video_id.is_empty() {
            return Ok(None);
        }
        if !self.cookie_header(page_url).unwrap_or_default().contains("account") {
            let bootstrap = format!("{origin}/api/account/bootstrap");
            if let Ok(reply) = self.json_post.post_empty_json(
                &bootstrap,
                &self.cookie_header(page_url).unwrap_or_default(),
                page_url,
            ) {
                if reply.status < 400 {
                    self.remember_set_cookies(page_url, &reply.set_cookies);
                }
            }
        }
        let playback = format!("{origin}/api/playback/{video_id}?mode=native&startup=1");
        let mut reply = self.json_post.post_empty_json(
            &playback,
            &self.cookie_header(page_url).unwrap_or_default(),
            page_url,
        )?;
        if reply.status == 404 {
            return Ok(None);
        }
        if reply.status == 401 {
            let bootstrap = format!("{origin}/api/account/bootstrap");
            if let Ok(boot) = self.json_post.post_empty_json(
                &bootstrap,
                &self.cookie_header(page_url).unwrap_or_default(),
                page_url,
            ) {
                if boot.status < 400 {
                    self.remember_set_cookies(page_url, &boot.set_cookies);
                }
            }
            reply = self.json_post.post_empty_json(
                &playback,
                &self.cookie_header(page_url).unwrap_or_default(),
                page_url,
            )?;
        }
        self.remember_set_cookies(page_url, &reply.set_cookies);
        if reply.status == 402 || playback_locked(&reply.body) {
            return Err(PortError::Backend("这一集未解锁".into()));
        }
        if reply.status >= 400 {
            return Err(PortError::Backend(playback_error_text(reply.status, &reply.body)));
        }
        match playback_media_url(&reply.body, &origin) {
            Some(url) => Ok(Some(url)),
            None => Err(PortError::Backend("播放接口没有返回可播放地址".into())),
        }
    }

    /// 从用户粘贴的任意站内地址出发，找出要导入的列表页。
    ///
    /// 粘贴的页面上已经有影片卡片时，就从这一页开始顺着「下一页」走。
    /// 页面上没有卡片（典型是网站首页）时，先在同站链接里找更像目录的地址，
    /// 再从那一页开始翻页。不会下载影片。页数有上限，翻到没有新标题就停。
    pub fn listing_pages(&self, pasted: &str) -> Result<Vec<String>> {
        let pasted = pasted.trim();
        if pasted.is_empty() {
            return Err(PortError::NotFound("网站地址为空".into()));
        }
        // yt-dlp 能把整份播放清单一次枚举出来时，不必再按 HTML 翻页。
        if let Ok(cards) = self.flat_playlist_cards(pasted) {
            if cards.len() >= 2 {
                return Ok(vec![pasted.to_owned()]);
            }
        }

        let html = self.fetch_page_html(pasted)?;
        let (mut current, mut html) = if !parse_cards(&html, pasted).is_empty() {
            (pasted.to_owned(), html)
        } else {
            let mut found: Option<(String, String, usize)> = None;
            for candidate in catalog_candidates(&html, pasted).into_iter().take(5) {
                let page = match self.fetch_page_html(&candidate) {
                    Ok(page) => page,
                    Err(_) => continue,
                };
                let count = parse_cards(&page, &candidate).len();
                if count > found.as_ref().map(|(_, _, n)| *n).unwrap_or(0) {
                    found = Some((candidate, page, count));
                }
                if count >= 8 {
                    break;
                }
            }
            match found {
                Some((url, page, count)) if count > 0 => (url, page),
                _ => {
                    return Err(PortError::Backend(
                        "未能从这个网站找到影片列表。可以改贴站内的影片页面再试，这一步不会下载视频".into(),
                    ));
                }
            }
        };

        let mut pages = vec![current.clone()];
        let mut seen_pages = HashSet::new();
        seen_pages.insert(normalize_url(&current));
        let mut seen_cards = HashSet::new();
        for card in parse_cards(&html, &current) {
            seen_cards.insert(normalize_url(&card.detail));
        }
        while pages.len() < AUTO_LISTING_PAGE_CAP {
            let Some(next) = next_listing_url(&html, &current) else {
                break;
            };
            if url_host(&next) != url_host(&current) || !seen_pages.insert(normalize_url(&next)) {
                break;
            }
            let next_html = match self.fetch_page_html(&next) {
                Ok(page) => page,
                Err(_) => break,
            };
            let cards = parse_cards(&next_html, &next);
            if cards.is_empty() {
                break;
            }
            let fresh = cards
                .iter()
                .filter(|card| seen_cards.insert(normalize_url(&card.detail)))
                .count();
            if fresh == 0 {
                break;
            }
            pages.push(next.clone());
            html = next_html;
            current = next;
        }
        Ok(pages)
    }

    /// 读取一部剧的选集。单集可播放页返回空列表。
    pub fn series_episodes(&self, page_url: &str) -> Result<Vec<SeriesEpisode>> {
        let html = self.fetch_page_html(page_url)?;
        Ok(parse_series_episodes(&html, page_url))
    }

    /// 抓一遍列表页，把该页**每张卡片**的封面图下载到海报目录（已存在的跳过），
    /// 返回本次新落盘的张数。
    ///
    /// **为什么封面取自列表页卡片而不是详情页**（实测结论，见架构文档 A.21）：
    /// 详情页用 yt-dlp `--write-thumbnail` 取到的是 `og:image`——那是**视频帧**
    /// （16:9），不是站点真正的封面 art；列表页卡片的 `<img src>` 才是封面图
    /// （通常指向站点 CDN 的 `/image/cover/<id>.jpg`）。卡片封面是**异站直链**，
    /// yt-dlp 的 generic extractor 能直接把它下下来（实测
    /// `[generic] jpeg: Downloading 1 format(s): 0`）。
    ///
    /// **整体尽力而为**：拿不到列表页、单张下载失败、封面本就没有，一律不抛错——
    /// 封面缺失不该阻断导入与播放，前端会保留占位图。
    pub fn fetch_covers(&self, location: &str) -> usize {
        let cards = match self.listing_cards(location) {
            Ok(cards) => cards,
            Err(err) => {
                eprintln!("[封面] 列表页解析失败 {location}：{}", err.reason());
                return 0;
            }
        };
        let mut fetched = 0;
        let mut failed = 0usize;
        for card in cards {
            let Some(cover) = card.cover else {
                continue;
            };
            let file_name = cover_file_name(&card.detail);
            if self.covers.join(&file_name).is_file() {
                continue; // 已下过：重复导入 / 重启后重抓都不重复下载
            }
            if self.fetch_cover_image(&cover, &file_name) {
                fetched += 1;
            } else {
                failed += 1;
            }
        }
        if failed > 0 {
            eprintln!("[封面] {location} 有 {failed} 张封面下载失败（{fetched} 张成功）");
        }
        fetched
    }

    /// 把一张直链封面图下载到海报目录，返回是否真的落盘了一张 JPEG。
    ///
    /// 目标站点的图片走 CDN 且带 `secure` 令牌，普通 HTTP 客户端会被挡，因此同样借
    /// yt-dlp 的指纹伪装（`--impersonate chrome`）。**不把非零退出当失败**：只要
    /// 文件落盘且确为 JPEG 就算成功；否则删掉半成品，避免留下 HTML/JSON 错误页
    /// 冒充封面（那会是一张「破图」）。
    pub fn fetch_cover_image(&self, url: &str, file_name: &str) -> bool {
        let target = self.covers.join(file_name);
        let args = vec![
            "--impersonate".to_owned(),
            "chrome".to_owned(),
            "--no-warnings".to_owned(),
            "--ignore-config".to_owned(),
            "--no-playlist".to_owned(),
            "--force-overwrites".to_owned(),
            "-o".to_owned(),
            target.to_string_lossy().into_owned(),
            url.to_owned(),
        ];
        let args = self.args_with_cookies(url, args);
        // 有意忽略返回值：非零退出时文件也常已落盘，以文件内容为准
        let _ = self.runner.run(&self.ytdlp, &args, None);
        let landed = jpeg_at(&target);
        if landed {
            true
        } else {
            let _ = std::fs::remove_file(&target);
            false
        }
    }

    /// 抓一张详情页：字段解析 + 评论（评论失败不影响字段）。
    ///
    /// 页面抓取与列表页走同一条路（`--write-pages` 落盘再读），因为目标站点
    /// 同样需要 yt-dlp 的指纹伪装才不会被 403。
    pub fn scrape_detail(&self, detail_url: &str) -> Result<OnlineDetail> {
        let html = self.fetch_page_html(detail_url).map_err(|err| {
            PortError::Backend(format!(
                "未能获取详情页内容：{detail_url}（{}）",
                err.reason()
            ))
        })?;
        let mut detail = parse_detail(&html, detail_url);
        // 评论是 AJAX 端点，失败时保留空列表：评论缺失不该让整条详情失败
        if let Some(comments_html) = self.load_comments_html(detail_url) {
            detail.comments = parse_comments(&comments_html);
        }
        Ok(detail)
    }

    /// 下载一张图片直链并读回字节，校验确实是 JPEG；否则返回错误。
    ///
    /// 与封面同理走 yt-dlp 指纹伪装（图片在走 CDN 且带 `secure` 令牌，普通请求会被挡）。
    /// 落盘位置是临时目录，读完即清，不污染截图目录——真正落盘由组合根完成。
    pub fn fetch_image_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let dir = unique_temp_dir("cinema-image");
        std::fs::create_dir_all(&dir)
            .map_err(|e| PortError::Backend(format!("建截图临时目录失败：{e}")))?;
        let target = dir.join("img.%(ext)s");
        let args = vec![
            "--impersonate".to_owned(),
            "chrome".to_owned(),
            "--no-warnings".to_owned(),
            "--ignore-config".to_owned(),
            "--no-playlist".to_owned(),
            "-o".to_owned(),
            target.to_string_lossy().into_owned(),
            url.to_owned(),
        ];
        let args = self.args_with_cookies(url, args);
        // 有意忽略退出码：非零退出时文件也常已落盘，以文件内容为准
        let _ = self.runner.run(&self.ytdlp, &args, Some(&dir));
        let bytes = read_named_dump(&dir, "img.");
        let _ = std::fs::remove_dir_all(&dir);
        match bytes {
            Some(bytes) if bytes.starts_with(&[0xff, 0xd8, 0xff]) => Ok(bytes),
            _ => Err(PortError::Backend(format!("未能下载截图：{url}"))),
        }
    }

    /// 把一条详情页的影片**完整下载**到 `dir`，边下边回报进度（0–100）。
    ///
    /// 与边下边播用的 `start_download` 不同：这里同步等到下载结束（在后台线程里调用），
    /// 并按用户设置的视频下载目录落盘；最终文件名由 yt-dlp 依站点标题生成，
    /// `--print after_move:filepath` 让它把**最终路径**打印到 stdout，避免再猜文件名。
    pub fn download_to_dir<F>(&self, detail_url: &str, dir: &Path, mut on_progress: F) -> Result<PathBuf>
    where
        F: FnMut(f64),
    {
        std::fs::create_dir_all(dir)
            .map_err(|e| PortError::Backend(format!("建视频下载目录失败：{e}")))?;
        let args = vec![
            "--impersonate".to_owned(),
            "chrome".to_owned(),
            "--no-warnings".to_owned(),
            "--ignore-config".to_owned(),
            "--no-playlist".to_owned(),
            // 逐行输出进度（`[download]  12.3% ...`），否则进度会以 `\r` 原地刷新
            "--newline".to_owned(),
            // `--print` 会隐含 quiet，这里显式保留进度行
            "--progress".to_owned(),
            "--no-simulate".to_owned(),
            "--continue".to_owned(),
            "--windows-filenames".to_owned(),
            "--print".to_owned(),
            "after_move:filepath".to_owned(),
            "-P".to_owned(),
            dir.to_string_lossy().into_owned(),
            "-o".to_owned(),
            "%(title).80B [%(id)s].%(ext)s".to_owned(),
            detail_url.to_owned(),
        ];
        let args = self.args_with_cookies(detail_url, args);

        let mut command = Command::new(&self.ytdlp);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                PortError::Backend(format!("未找到可执行文件: {}", self.ytdlp.display()))
            } else {
                PortError::Backend(format!("启动下载进程失败: {e}"))
            }
        })?;

        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| PortError::Backend("下载进程 stderr 不可用".into()))?;
        // stderr 必须在独立线程里读干：yt-dlp 的日志量大，写满管道会把下载卡死
        let err_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut pipe = stderr;
            let _ = pipe.read_to_end(&mut buf);
            buf
        });

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PortError::Backend("下载进程 stdout 不可用".into()))?;
        let mut final_path: Option<PathBuf> = None;
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Some(percent) = parse_progress_percent(&line) {
                on_progress(percent);
                continue;
            }
            // `after_move:filepath` 打印的就是最终文件路径（绝对路径）
            if line.starts_with(['/', '\\']) || line.contains(":\\") {
                final_path = Some(PathBuf::from(line.trim()));
            }
        }
        let status = child
            .wait()
            .map_err(|e| PortError::Backend(format!("等待下载进程失败：{e}")))?;
        let stderr_text = err_thread.join().unwrap_or_default();
        let stderr_text = String::from_utf8_lossy(&stderr_text).into_owned();

        if !status.success() {
            let tail: String = stderr_text
                .lines()
                .rev()
                .take(3)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" | ");
            return Err(PortError::Backend(format!(
                "yt-dlp 下载失败（退出码 {:?}）：{tail}",
                status.code()
            )));
        }
        if let Some(path) = final_path.filter(|path| path.is_file()) {
            return Ok(path);
        }
        // 兜底：yt-dlp 没有打印路径时，取目录里最新的视频文件
        let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()).map(|ext| {
                matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mkv" | "webm" | "avi")
            }) != Some(true)
            {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if newest.as_ref().map(|(time, _)| modified > *time).unwrap_or(true) {
                newest = Some((modified, path));
            }
        }
        newest
            .map(|(_, path)| path)
            .ok_or_else(|| PortError::Backend("下载结束但未找到落盘的视频文件".into()))
    }

    /// 抓 `/loadComment` 的 JSON，取出 `comments` 字段里的 HTML。
    ///
    /// 该地址直接 HTTP 请求会 403，因此仍交给 yt-dlp 当直链下载（**不能加
    /// `--skip-download`**，否则不会落盘内容）。任何失败都返回 `None`。
    fn load_comments_html(&self, detail_url: &str) -> Option<String> {
        let id = video_id(detail_url)?;
        let origin = url_origin(detail_url);
        if origin.is_empty() {
            return None;
        }
        let url = format!("{origin}/loadComment?id={id}&type=video&content=comment-tablink");
        let dir = unique_temp_dir("cinema-comments");
        std::fs::create_dir_all(&dir).ok()?;
        let target = dir.join("comments.%(ext)s");
        let args = vec![
            "--impersonate".to_owned(),
            "chrome".to_owned(),
            "--no-warnings".to_owned(),
            "--ignore-config".to_owned(),
            "--no-playlist".to_owned(),
            "-o".to_owned(),
            target.to_string_lossy().into_owned(),
            url.clone(),
        ];
        let args = self.args_with_cookies(&url, args);
        let _ = self.runner.run(&self.ytdlp, &args, Some(&dir));
        let bytes = read_named_dump(&dir, "comments.");
        let _ = std::fs::remove_dir_all(&dir);
        let text = String::from_utf8_lossy(&bytes?).into_owned();
        let json = parse_json(&text).ok()?;
        json.get("comments")
            .and_then(|value| value.as_str())
            .map(str::to_owned)
    }

    /// 抓一页 HTML：`--write-pages` 落盘后读回内容，失败时删除临时目录。
    ///
    /// 列表页与详情页共用。若这一页没有影片卡片、但有同站的年龄/进入确认链接，
    /// 会先访问那个官方入口（由站点自己写 cookie），再抓一次原地址。
    fn fetch_page_html(&self, url: &str) -> Result<String> {
        if let Some(html) = self.cached_page(url) {
            return Ok(html);
        }
        let html = self.fetch_page_html_uncached(url)?;
        if parse_cards(&html, url).is_empty() {
            if let Some(entry) = entry_confirmation_url(&html, url) {
                let _ = self.fetch_page_html_uncached(&entry);
                self.forget_page(url);
                let html = self.fetch_page_html_uncached(url)?;
                self.remember_page(url, &html);
                return Ok(html);
            }
        }
        self.remember_page(url, &html);
        Ok(html)
    }

    fn fetch_page_html_uncached(&self, url: &str) -> Result<String> {
        let dir = unique_temp_dir("cinema-page");
        std::fs::create_dir_all(&dir)
            .map_err(|e| PortError::Backend(format!("建页面临时目录失败：{e}")))?;

        let args = vec![
            "--impersonate".to_owned(),
            "chrome".to_owned(),
            "--no-warnings".to_owned(),
            "--ignore-config".to_owned(),
            "--skip-download".to_owned(),
            "--no-playlist".to_owned(),
            "--write-pages".to_owned(),
            url.to_owned(),
        ];
        let args = self.args_with_cookies(url, args);
        let outcome = self.runner.run(&self.ytdlp, &args, Some(&dir));
        let html = read_page_dump(&dir);
        // 页面已读进内存，临时目录不再需要
        let _ = std::fs::remove_dir_all(&dir);

        match html {
            Some(html) => Ok(html),
            // 连页面都没拿到：此时子进程的错误才是真正的原因（缺 yt-dlp、网络不可达等）
            None => Err(outcome.err().unwrap_or_else(|| {
                PortError::Backend(format!("未能获取页面内容：{url}"))
            })),
        }
    }

    /// 起一个分离下载：把详情页对应的影片写到 `target`，立刻返回。
    fn start_download(&self, detail: &str, target: &Path) -> Result<()> {
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| PortError::Backend(format!("建影片缓存目录失败：{e}")))?;
        }
        // `--no-part` 直接写目标文件（不写 `.part` 再改名）：播放内核要在下载过程中
        // 就读这个文件。`--continue` 让失败的下载能从已落盘的部分接着下。
        let args = vec![
            "--impersonate".to_owned(),
            "chrome".to_owned(),
            "--no-warnings".to_owned(),
            "--ignore-config".to_owned(),
            "--no-playlist".to_owned(),
            "--no-part".to_owned(),
            "--continue".to_owned(),
            "-o".to_owned(),
            target.to_string_lossy().into_owned(),
            detail.to_owned(),
        ];
        let args = self.args_with_cookies(detail, args);
        let log = target.with_extension("log");
        let handle = self.runner.spawn(&self.ytdlp, &args, &log)?;
        self.downloads.register(target.to_path_buf(), handle);
        Ok(())
    }

    /// 路径一：交给 yt-dlp 的结构化枚举（仅对它有 extractor 的站点有效）。
    fn flat_playlist_cards(&self, location: &str) -> Result<Vec<ListingCard>> {
        // `--flat-playlist` 只枚举条目、不进入每条详情页（快）；`--dump-single-json`
        // 让整页以**单个** JSON 对象输出，便于一次解析
        let args = vec![
            "--no-warnings".to_owned(),
            "--ignore-config".to_owned(),
            "--flat-playlist".to_owned(),
            "--dump-single-json".to_owned(),
            location.to_owned(),
        ];
        let args = self.args_with_cookies(location, args);
        let output = self.runner.run(&self.ytdlp, &args, None)?;
        let value = parse_json(&output)?;
        // 单条视频页也会返回一个对象（`_type` 通常是 `video`）；两种形态都要能处理
        Ok(extract_entries(&value)
            .into_iter()
            .filter_map(|entry| {
                let detail = detail_url(entry)?;
                Some(ListingCard {
                    detail,
                    title: entry
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty()),
                    note: None,
                    // 结构化枚举只给详情页地址，不带封面（封面由列表页卡片解析提供）
                    cover: None,
                })
            })
            .collect())
    }

    /// 路径二：抓下列表页 HTML 自行解析卡片（覆盖 yt-dlp 没有 extractor 的站点）。
    ///
    /// 用 `--write-pages` 让 yt-dlp 把**已抓到的页面**写到指定目录：即便站点没有
    /// extractor（yt-dlp 随后以「Unsupported URL」非零退出），页面也已经落盘，
    /// 因此**不把非零退出当成失败**，而是以「有没有页面文件」为准。
    fn listing_cards(&self, location: &str) -> Result<Vec<ListingCard>> {
        let html = self.fetch_page_html(location).map_err(|err| {
            PortError::Backend(format!("未能获取列表页内容：{location}（{}）", err.reason()))
        })?;
        Ok(parse_cards(&html, location))
    }
}

impl MediaSourceProvider for OnlineSiteProvider {
    fn kind(&self) -> SourceKind {
        SourceKind::OnlineSite
    }

    fn discover(&self, src: &MediaSource, sink: &dyn DiscoverSink) -> Result<DiscoverStat> {
        let location = src.location.trim();
        if location.is_empty() {
            return Err(PortError::NotFound("在线站点列表页地址为空".into()));
        }

        // 添加源刚刚抓过这些列表页：直接用缓存，避免每一页再跑一遍 yt-dlp。
        if let Some(html) = self.cached_page(location) {
            let cards = parse_cards(&html, location);
            if !cards.is_empty() {
                return emit_cards(src, sink, cards);
            }
        }

        // 先试结构化枚举；站点没有 extractor 时它会失败，此时回落到页面解析
        let (mut cards, mut first_error) = match self.flat_playlist_cards(location) {
            Ok(cards) => (cards, None),
            Err(err) => (Vec::new(), Some(err)),
        };
        if cards.is_empty() {
            cards = self.listing_cards(location)?;
        }
        if cards.is_empty() {
            return Err(first_error.take().unwrap_or_else(|| {
                PortError::Backend(format!("未在列表页中找到可导入的条目：{location}"))
            }));
        }

        emit_cards(src, sink, cards)
    }

    /// 为播放准备一个可交给 mpv 的地址，并立刻返回。
    ///
    /// 这里的 `streams/` 文件只是播放缓冲：点播放不会把条目标成「已下载」，
    /// 也不会写入用户的下载目录。用户要留一份成品，走单独的「下载保存」。
    ///
    /// 三种情形：
    /// 1. 同一缓冲已在写入或已经写完 → 直接复用，不重复起进程；
    /// 2. 详情页里能抽出可直出的媒体地址 → 交给播放内核在线播；
    /// 3. 其余 → 起一个分离的缓冲下载，`--continue` 接着已落盘的部分写。
    ///
    /// 返回的 `headers` 在读本地缓冲时为空；直出地址会带上详情页来源。
    fn open(&self, item: &MediaItem) -> Result<PlayableRef> {
        let detail = item
            .url
            .as_ref()
            .ok_or_else(|| PortError::NotFound(format!("条目 {} 缺少详情页地址", item.id)))?;

        let target = self.streams.join(stream_file_name(detail));
        let cached = match self.downloads.state(&target) {
            // 缓冲正在写或已经写完：直接播这份临时文件，不视为已下载保存
            DownloadState::Running | DownloadState::Finished => true,
            _ => target.is_file(),
        };
        if cached {
            return Ok(PlayableRef {
                location: target.to_string_lossy().into_owned(),
                headers: Vec::new(),
            });
        }

        // 未缓存：先看页面是不是「要先向站点要播放地址」的播放器。
        // 页面里的 master.m3u8 有时只是占位，不带播放凭证会 403。
        // 站点若在播放器上给出 data-video，并且同站 `/api/playback/{id}` 肯发地址，
        // 就用它返回的地址，并把站点写回的 cookie 交给播放器。
        if let Ok(html) = self.fetch_page_html(detail) {
            if let Some(video_id) = player_video_id(&html) {
                match self.official_playback_url(detail, &video_id) {
                    Ok(Some(media)) => {
                        return Ok(PlayableRef {
                            location: media,
                            headers: self.media_headers_for(detail),
                        });
                    }
                    Ok(None) => {}
                    Err(err) => return Err(err),
                }
            }
            if let Some(media) = extract_media_url(&html).or_else(|| relative_media_url(&html, detail))
            {
                return Ok(PlayableRef {
                    location: media,
                    headers: self.media_headers_for(detail),
                });
            }
        }

        // 回退：后台把片子写入播放缓冲（失败过也重试，`--continue` 续传）。这不是下载保存。
        self.start_download(detail, &target)?;
        Ok(PlayableRef {
            location: target.to_string_lossy().into_owned(),
            headers: Vec::new(),
        })
    }

    /// 零开销返回空事实。
    ///
    /// 在线源在 `open` 时**不联网**（那正是卡死的来源），因此时长 / 分辨率这类
    /// 「需要解析才拿到」的事实此处给不出；真正的时长由播放内核装载后读出，
    /// 经心跳回填进度表，界面上依然可见。
    fn probe(&self, _ref_: &PlayableRef) -> Result<StreamFacts> {
        Ok(StreamFacts::default())
    }
}

// ---------------------------------------------------------------------------
// 列表页卡片解析（纯字符串处理，不引入 HTML 解析依赖）
// ---------------------------------------------------------------------------

/// 一次自动翻页最多跟随的列表页数，避免站点的「下一页」永远指向自己时不停抓。
const AUTO_LISTING_PAGE_CAP: usize = 40;

fn emit_cards(src: &MediaSource, sink: &dyn DiscoverSink, cards: Vec<ListingCard>) -> Result<DiscoverStat> {
    let mut stat = DiscoverStat::default();
    for card in cards {
        if sink.is_cancelled() {
            stat.cancelled = true;
            break;
        }
        let candidate = DiscoveredItem {
            stable_key: format!("{}|{}", src.id, normalize_url(&card.detail)),
            rel_path: None,
            url: Some(card.detail.clone()),
            title_hint: card.title,
            poster_ref: Some(cover_file_name(&card.detail)),
            note: card.note,
        };
        if sink.submit(candidate).is_ok() {
            stat.discovered += 1;
        }
    }
    Ok(stat)
}

/// 列表页上解析出的一条卡片。
struct ListingCard {
    /// 详情页地址（条目身份）。
    detail: String,
    /// 卡片标题文本（可能为空）。
    title: Option<String>,
    /// 卡片上已经写明的集数，例如「更新至18集」。
    note: Option<String>,
    /// 卡片封面图地址（站点 CDN 直链，可能为空）。
    ///
    /// 与 `detail` 同为绝对地址，但**可以指向其它主机**（封面常放在独立 CDN 上），
    /// 因此解析时不能套用「同站」过滤。
    cover: Option<String>,
}

/// 从一个列表页 HTML 中解析出卡片。
///
/// 判定规则刻意保守，宁可漏也不要收进「非条目」链接：
/// 1. 只认带 `href` 的 `<a>...</a>`，且**必须是本页同站链接**（滤掉广告等外站跳转）；
/// 2. 锚点内部必须含 `<img>`（滤掉「下一页 / 分类」这类纯文字导航）；
/// 3. 同一详情页地址只保留一次（页面常出现同一卡片的重复渲染）。
/// 封面取锚点内**第一张 `<img>` 的 `src`**，绝对化时不做同站限制（封面常在独立 CDN 上）。
fn parse_cards(html: &str, listing_url: &str) -> Vec<ListingCard> {
    let host = url_host(listing_url);
    let origin = url_origin(listing_url);
    let listing_key = normalize_url(listing_url);
    let mut cards: Vec<ListingCard> = Vec::new();
    let mut seen: VecDeque<String> = VecDeque::new();
    let mut cursor = 0usize;

    while let Some(open) = find_from(html, cursor, "<a") {
        // `<a` 之后必须是空白或 `>`：否则会误吞 `<audio` / `<article` 等标签
        let is_anchor = html[open + 2..]
            .chars()
            .next()
            .map(|c| c.is_whitespace() || c == '>')
            .unwrap_or(false);
        if !is_anchor {
            cursor = open + 2;
            continue;
        }
        let Some(tag_len) = html[open..].find('>') else {
            break;
        };
        let tag_end = open + tag_len;
        let tag = &html[open..tag_end];
        let Some(close_len) = html[tag_end..].find("</a>") else {
            break;
        };
        let inner = &html[tag_end + 1..tag_end + close_len];
        cursor = tag_end + close_len + "</a>".len();

        let Some(href) = attr_value(tag, "href") else {
            continue;
        };
        let Some(detail) = resolve_href(&href, &origin) else {
            continue;
        };
        if !host.is_empty() && url_host(&detail) != host {
            continue; // 外站链接（广告位）不算条目
        }
        if !inner.contains("<img") {
            continue; // 没有封面图的锚点多半是导航
        }
        if normalize_url(&detail) == listing_key {
            continue; // 指向本页自身的链接
        }
        if seen.contains(&detail) {
            continue;
        }
        seen.push_back(detail.clone());
        cards.push(ListingCard {
            detail,
            title: extract_title(inner),
            note: episode_count_note(inner),
            // 封面是异站直链：绝对化即可，不能套用上面的同站过滤
            cover: first_img_src(inner).and_then(|src| resolve_href(&src, &origin)),
        });
    }
    cards
}

struct PageLink {
    href: String,
    text: String,
    rel_next: bool,
}

/// 页面上的链接（含没有封面图的导航），供找目录和找「下一页」使用。
fn page_links(html: &str) -> Vec<PageLink> {
    let mut links = Vec::new();
    let mut cursor = 0usize;
    while let Some(open) = find_from(html, cursor, "<a") {
        let is_anchor = html[open + 2..]
            .chars()
            .next()
            .map(|c| c.is_whitespace() || c == '>')
            .unwrap_or(false);
        if !is_anchor {
            cursor = open + 2;
            continue;
        }
        let Some(tag_len) = html[open..].find('>') else {
            break;
        };
        let tag_end = open + tag_len;
        let tag = &html[open..=tag_end.min(html.len() - 1)];
        let Some(close_len) = html[tag_end..].find("</a>") else {
            break;
        };
        let inner = &html[tag_end + 1..tag_end + close_len];
        cursor = tag_end + close_len + "</a>".len();
        let Some(href) = attr_value(tag, "href") else {
            continue;
        };
        let rel = attr_value(tag, "rel").unwrap_or_default();
        links.push(PageLink {
            href,
            text: anchor_text(inner),
            rel_next: rel.split_whitespace().any(|part| part.eq_ignore_ascii_case("next")),
        });
    }
    links
}

fn anchor_text(inner: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in inner.chars() {
        if ch == '<' {
            in_tag = true;
            continue;
        }
        if ch == '>' {
            in_tag = false;
            continue;
        }
        if !in_tag {
            out.push(ch);
        }
    }
    decode_entities(out.trim())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 列表页的下一页。只认同站链接：`rel=next`、明确的「下一页」文字，或页码加一。
fn next_listing_url(html: &str, page_url: &str) -> Option<String> {
    let host = url_host(page_url);
    let here = normalize_url(page_url);
    let links = page_links(html);
    let resolved = |href: &str| {
        let url = resolve_page_href(href, page_url)?;
        if !host.is_empty() && url_host(&url) != host {
            return None;
        }
        if normalize_url(&url) == here {
            return None;
        }
        Some(url)
    };
    if let Some(url) = rel_next_href(html).and_then(|href| resolved(&href)) {
        return Some(url);
    }
    for link in &links {
        if !link.rel_next {
            continue;
        }
        if let Some(url) = resolved(&link.href) {
            return Some(url);
        }
    }
    for link in &links {
        if !is_next_label(&link.text) {
            continue;
        }
        if let Some(url) = resolved(&link.href) {
            return Some(url);
        }
    }
    let current = explicit_page(page_url).unwrap_or(1);
    let want = current.checked_add(1)?;
    for link in &links {
        let Some(url) = resolved(&link.href) else {
            continue;
        };
        if explicit_page(&url) == Some(want) {
            return Some(url);
        }
    }
    None
}

fn rel_next_href(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..]
        .find("rel=\"next\"")
        .or_else(|| lower[from..].find("rel='next'"))
    {
        let at = from + rel;
        let start = html[..at].rfind('<').unwrap_or(at);
        let end = html[at..].find('>').map(|i| at + i).unwrap_or(html.len().saturating_sub(1));
        let tag = &html[start..=end.min(html.len() - 1)];
        if let Some(href) = attr_value(tag, "href") {
            return Some(href);
        }
        from = at + 8;
    }
    None
}

/// 同站的年龄/进入确认链接。只认路径段本身就是入口，并且文案或 `next` 参数表明这是确认。
fn entry_confirmation_url(html: &str, page_url: &str) -> Option<String> {
    let host = url_host(page_url);
    for link in page_links(html) {
        let Some(url) = resolve_page_href(&link.href, page_url) else {
            continue;
        };
        if !host.is_empty() && url_host(&url) != host {
            continue;
        }
        if is_entry_confirmation(&url, &link.text) {
            return Some(url);
        }
    }
    None
}

fn is_entry_confirmation(url: &str, text: &str) -> bool {
    let path = url_path(url).to_ascii_lowercase();
    let gate = path.split('/').any(|seg| {
        matches!(
            seg,
            "age" | "enter" | "age-check" | "confirm-age" | "adult-ok"
        )
    });
    if !gate {
        return false;
    }
    let lower = text.to_lowercase();
    let text_ok = text.contains("18")
        || text.contains("已满")
        || text.contains("进入")
        || text.contains("同意")
        || lower.contains("enter")
        || lower.contains("confirm")
        || lower.contains("continue");
    let next_ok = url.split('?').nth(1).is_some_and(|query| {
        query.split('&').any(|part| part == "next" || part.starts_with("next="))
    });
    text_ok || next_ok
}

fn is_next_label(text: &str) -> bool {
    let text = text.trim();
    let lower = text.to_lowercase();
    lower == "next"
        || lower.starts_with("next ")
        || text.starts_with("下一页")
        || text.starts_with("下页")
        || text.starts_with("下一頁")
        || matches!(text, "»" | "›" | ">>" | ">" | "»»")
}

fn explicit_page(url: &str) -> Option<u32> {
    let bare = url.split('#').next().unwrap_or(url);
    if let Some(query) = bare.split_once('?').map(|(_, q)| q) {
        for part in query.split('&') {
            let value = if let Some(value) = part.strip_prefix("page=") {
                value
            } else if let Some(value) = part.strip_prefix("p=") {
                value
            } else {
                continue;
            };
            if let Ok(n) = value.parse::<u32>() {
                if (1..100_000).contains(&n) {
                    return Some(n);
                }
            }
        }
    }
    let path = bare.split('?').next().unwrap_or(bare).trim_end_matches('/');
    let mut segs = path.split('/').rev();
    let last = segs.next()?;
    let prev = segs.next().unwrap_or("");
    if prev.eq_ignore_ascii_case("page") || prev.eq_ignore_ascii_case("p") {
        let n = last.parse::<u32>().ok()?;
        if (1..100_000).contains(&n) {
            return Some(n);
        }
    }
    None
}

/// 首页上更像「影片目录」的同站链接，按像不像目录排序。
fn catalog_candidates(html: &str, page_url: &str) -> Vec<String> {
    let host = url_host(page_url);
    let here = normalize_url(page_url);
    let mut scored: Vec<(i32, String)> = Vec::new();
    let mut seen = HashSet::new();
    for link in page_links(html) {
        let Some(url) = resolve_page_href(&link.href, page_url) else {
            continue;
        };
        if !host.is_empty() && url_host(&url) != host {
            continue;
        }
        let key = normalize_url(&url);
        if key == here || !seen.insert(key) {
            continue;
        }
        let path = url_path(&url).to_ascii_lowercase();
        if is_utility_path(&path) {
            continue;
        }
        let mut score = 0;
        for hint in [
            "search", "videos", "video", "latest", "newest", "catalog", "category", "categories",
            "genre", "browse", "list", "anime", "movie", "rank", "hot",
        ] {
            if path.contains(hint) {
                score += 4;
                break;
            }
        }
        for hint in ["最新", "全部", "分类", "影片", "视频", "目录", "番", "热门"] {
            if link.text.contains(hint) {
                score += 3;
                break;
            }
        }
        if explicit_page(&url).unwrap_or(1) > 1 {
            score -= 3;
        }
        if score <= 0 {
            continue;
        }
        scored.push((score, url));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())));
    scored.into_iter().map(|(_, url)| url).collect()
}

fn is_utility_path(path: &str) -> bool {
    [
        "login", "signin", "signup", "register", "account", "user", "about", "contact", "privacy",
        "terms", "dmca", "faq", "help", "rss", "feed", "wp-admin", "cdn-cgi",
    ]
    .iter()
    .any(|hint| path.contains(hint))
}

fn resolve_page_href(href: &str, page_url: &str) -> Option<String> {
    let href = decode_entities(href.trim());
    if href.is_empty() || href.starts_with('#') {
        return None;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("javascript:") || lower.starts_with("mailto:") {
        return None;
    }
    if let Some(abs) = resolve_href(&href, &url_origin(page_url)) {
        return Some(abs);
    }
    if href.starts_with('?') {
        let bare = page_url.split('#').next().unwrap_or(page_url);
        let path = bare.split('?').next().unwrap_or(bare);
        return Some(format!("{path}{href}"));
    }
    if href.contains("://") {
        return None;
    }
    let origin = url_origin(page_url);
    if origin.is_empty() {
        return None;
    }
    let base = url_path(page_url);
    let dir = match base.rfind('/') {
        Some(i) => &base[..=i],
        None => "/",
    };
    let joined = format!("{dir}{href}");
    let (path_part, query) = match joined.split_once('?') {
        Some((path, query)) => (path.to_owned(), Some(query)),
        None => (joined, None),
    };
    let path = normalize_dot_segments(&path_part);
    match query {
        Some(query) => Some(format!("{origin}{path}?{query}")),
        None => Some(format!("{origin}{path}")),
    }
}

fn url_path(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or("");
    let path = rest
        .find('/')
        .map(|i| &rest[i..])
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .split('#')
        .next()
        .unwrap_or("/");
    if path.is_empty() { "/".to_owned() } else { path.to_owned() }
}

fn normalize_dot_segments(path: &str) -> String {
    let mut out = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            out.pop();
            continue;
        }
        out.push(seg);
    }
    format!("/{}", out.join("/"))
}

/// 目录卡片里写着的集数，例如「更新至18集」。没有就返回空。
fn episode_count_note(inner: &str) -> Option<String> {
    let text = anchor_text(inner);
    let at = text.find("更新至")?;
    let rest = &text[at..];
    let end = rest.find('集')?;
    let phrase: String = rest[..=end + "集".len() - 1]
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    if phrase.chars().any(|ch| ch.is_ascii_digit()) {
        Some(phrase)
    } else {
        None
    }
}

/// 一部剧的一集。库里仍是一部一条；这一集只在选集时出现。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesEpisode {
    pub season: u32,
    pub number: u32,
    pub title: String,
    pub url: String,
    /// 页面标明需要付费或未解锁。不发起播放。
    pub unavailable: bool,
}

/// 从剧集页解析选集。
///
/// 这一页自己就能播（已经有 m3u8 / mp4）时返回空，单集站点保持原样。
/// 至少两集才当成一部剧，避免把「相关推荐」收成选集。
pub fn parse_series_episodes(html: &str, page_url: &str) -> Vec<SeriesEpisode> {
    if extract_media_url(html).is_some() || relative_media_url(html, page_url).is_some() {
        return Vec::new();
    }
    let host = url_host(page_url);
    let mut episodes = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = 0usize;
    while let Some(open) = find_from(html, cursor, "<a") {
        let is_anchor = html[open + 2..]
            .chars()
            .next()
            .map(|ch| ch.is_whitespace() || ch == '>')
            .unwrap_or(false);
        if !is_anchor {
            cursor = open + 2;
            continue;
        }
        let Some(tag_len) = html[open..].find('>') else {
            break;
        };
        let tag_end = open + tag_len;
        let tag = &html[open..=tag_end.min(html.len() - 1)];
        let Some(close_len) = html[tag_end..].find("</a>") else {
            break;
        };
        let inner = &html[tag_end + 1..tag_end + close_len];
        cursor = tag_end + close_len + "</a>".len();
        let Some(href) = attr_value(tag, "href") else {
            continue;
        };
        let Some(url) = resolve_page_href(&href, page_url) else {
            continue;
        };
        if !host.is_empty() && url_host(&url) != host {
            continue;
        }
        if normalize_url(&url) == normalize_url(page_url) {
            continue;
        }
        let text = anchor_text(inner);
        if is_watch_cta(&text)
            && attr_value(tag, "data-episode-number").is_none()
            && !class_has_episode(tag)
        {
            continue;
        }
        if !looks_like_episode(tag, &url, &text) {
            continue;
        }
        let key = normalize_url(&url);
        if !seen.insert(key) {
            continue;
        }
        let season = season_number(&url).unwrap_or(1);
        let number = episode_number(tag, &url, &text).unwrap_or(episodes.len() as u32 + 1);
        let title = episode_title(tag, &text, number);
        episodes.push(SeriesEpisode {
            season,
            number,
            title,
            url,
            unavailable: episode_unavailable(tag),
        });
    }
    episodes.sort_by(|a, b| a.season.cmp(&b.season).then(a.number.cmp(&b.number)));
    if episodes.len() < 2 {
        Vec::new()
    } else {
        episodes
    }
}

fn is_watch_cta(text: &str) -> bool {
    matches!(
        text.trim(),
        "立即观看" | "立即播放" | "播放" | "观看" | "play" | "watch" | "watch now"
    )
}

fn class_has_episode(tag: &str) -> bool {
    attr_value(tag, "class")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .split_whitespace()
        .any(|part| part.contains("episode"))
}

fn looks_like_episode(tag: &str, url: &str, text: &str) -> bool {
    if attr_value(tag, "data-episode-number").is_some() || attr_value(tag, "data-episode").is_some() {
        return true;
    }
    let class = attr_value(tag, "class").unwrap_or_default().to_ascii_lowercase();
    if class.split_whitespace().any(|part| part.contains("episode")) {
        return true;
    }
    if episode_number_in_path(url).is_some() {
        return true;
    }
    text_episode_number(text).is_some()
}

fn episode_unavailable(tag: &str) -> bool {
    for name in ["data-paid", "data-locked", "data-vip"] {
        if let Some(value) = attr_value(tag, name) {
            let value = value.to_ascii_lowercase();
            if value == "true" || value == "1" || value == "yes" {
                return true;
            }
        }
    }
    let class = attr_value(tag, "class").unwrap_or_default().to_ascii_lowercase();
    class.split_whitespace().any(|part| part == "paid" || part == "locked" || part == "vip")
}

fn episode_number(tag: &str, url: &str, text: &str) -> Option<u32> {
    attr_value(tag, "data-episode-number")
        .and_then(|value| value.parse().ok())
        .or_else(|| episode_number_in_path(url))
        .or_else(|| text_episode_number(text))
}

fn episode_number_in_path(url: &str) -> Option<u32> {
    let path = url_path(url).to_ascii_lowercase();
    for marker in ["episode-", "episode/", "ep-", "ep/"] {
        if let Some(at) = path.find(marker) {
            let rest = &path[at + marker.len()..];
            let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn text_episode_number(text: &str) -> Option<u32> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i + 1 < chars.len() {
        if chars[i] == '第' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let start = j;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > start && j < chars.len() && chars[j] == '集' {
                let n: String = chars[start..j].iter().collect();
                if let Ok(n) = n.parse::<u32>() {
                    if n > 0 {
                        return Some(n);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn season_number(url: &str) -> Option<u32> {
    let path = url_path(url).to_ascii_lowercase();
    for marker in ["season-", "season/"] {
        if let Some(at) = path.find(marker) {
            let rest = &path[at + marker.len()..];
            let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn episode_title(tag: &str, text: &str, number: u32) -> String {
    if let Some(title) = attr_value(tag, "title") {
        let title = decode_entities(title.trim());
        if !title.is_empty() {
            return title;
        }
    }
    let text = text.trim();
    if !text.is_empty() && text_episode_number(text).is_none() {
        return text.to_owned();
    }
    format!("第{number}集")
}

/// 取锚点内第一张 `<img>` 的 `src`（卡片封面图地址）。
fn first_img_src(inner: &str) -> Option<String> {
    let at = find_ci(inner, "<img")?;
    let tag_end = at + inner[at..].find('>')?;
    attr_value(&inner[at..=tag_end], "src")
}

/// 取卡片标题：优先「内含 `title` 字样的元素」的文本，其次 `alt` 属性。
fn extract_title(inner: &str) -> Option<String> {
    if let Some(at) = find_ci(inner, "title") {
        if let Some(gt) = inner[at..].find('>') {
            let start = at + gt + 1;
            if let Some(lt) = inner[start..].find('<') {
                let text = decode_entities(inner[start..start + lt].trim());
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
    }
    if let Some(alt) = attr_value(inner, "alt") {
        let alt = decode_entities(alt.trim());
        if !alt.is_empty() {
            return Some(alt);
        }
    }
    // 有的目录把标题放在 h3，而不是带 title 的 class。
    for tag in ["<h1", "<h2", "<h3"] {
        let Some(at) = find_ci(inner, tag) else {
            continue;
        };
        let Some(gt) = inner[at..].find('>') else {
            continue;
        };
        let start = at + gt + 1;
        let Some(lt) = inner[start..].find('<') else {
            continue;
        };
        let text = decode_entities(inner[start..start + lt].trim());
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

/// 取标签属性值，兼容 `name="v"` / `name='v'` / `name=v` 三种写法。
///
/// 只接受**紧跟在分隔符之后**的 `name=`，否则 `data-src=` 里的 `src=` 会被误命中。
fn attr_value(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{name}=");
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(&needle) {
        let at = from + rel;
        let boundary_ok = lower[..at]
            .chars()
            .last()
            .map(|c| c.is_whitespace() || c == '<')
            .unwrap_or(true);
        if boundary_ok {
            let rest = tag[at + needle.len()..].trim_start();
            let quote = rest.chars().next()?;
            if quote == '"' || quote == '\'' {
                let body = &rest[quote.len_utf8()..];
                let end = body.find(quote)?;
                return Some(body[..end].to_owned());
            }
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '>')
                .unwrap_or(rest.len());
            return Some(rest[..end].to_owned());
        }
        from = at + needle.len();
    }
    None
}

/// 把 `href` 归一到绝对地址：支持 `//host/path`、`/path` 与完整 URL，其余（锚点、
/// 脚本、相对路径）一律丢弃——拿不准的链接宁可不要。
fn resolve_href(href: &str, origin: &str) -> Option<String> {
    let href = decode_entities(href.trim());
    if href.is_empty() || href.starts_with('#') {
        return None;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("javascript:") || lower.starts_with("mailto:") {
        return None;
    }
    if href.starts_with("//") {
        return Some(format!("https:{href}"));
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(href);
    }
    if href.starts_with('/') && !origin.is_empty() {
        return Some(format!("{origin}{href}"));
    }
    None
}

/// 取 URL 主机名（小写、去 userinfo 与端口）；无法解析时返回空串。
fn url_host(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host);
    host.trim().to_ascii_lowercase()
}

/// 取 URL 的 `scheme://host` 前缀，用于把站内相对链接补成绝对地址。
fn url_origin(url: &str) -> String {
    let scheme = url.split("://").next().unwrap_or("");
    let host = url_host(url);
    if scheme.is_empty() || host.is_empty() {
        String::new()
    } else {
        format!("{scheme}://{host}")
    }
}

/// 解码页面里会影响「标题文本 / 链接参数」的实体：具名若干 + 数字引用。
///
/// 只做必要解码（`&amp;` 与数字引用在列表页最常见），不做完整 HTML 实体表。
fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        let mut name = String::new();
        while let Some(&next) = chars.peek() {
            if (next.is_ascii_alphanumeric() || next == '#') && name.len() < 10 {
                name.push(next);
                chars.next();
            } else {
                break;
            }
        }
        if chars.peek() != Some(&';') {
            // 不是实体：原样写回，避免吞掉正文里孤立的 `&`
            out.push('&');
            out.push_str(&name);
            continue;
        }
        chars.next();
        match name.as_str() {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" | "#39" => out.push('\''),
            "nbsp" => out.push(' '),
            _ => {
                let code = name
                    .strip_prefix('#')
                    .and_then(|digits| match digits.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => digits.parse::<u32>().ok(),
                    })
                    .and_then(char::from_u32);
                match code {
                    Some(decoded) => out.push(decoded),
                    // 认不出就原样保留，便于在界面上看出原始文本
                    None => {
                        out.push('&');
                        out.push_str(&name);
                        out.push(';');
                    }
                }
            }
        }
    }
    out
}

/// 从 `from` 字节位置开始查找子串。
fn find_from(haystack: &str, from: usize, needle: &str) -> Option<usize> {
    haystack
        .get(from..)
        .and_then(|rest| rest.find(needle))
        .map(|rel| from + rel)
}

/// 大小写不敏感地查找子串，返回原串中的字节位置。
fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    haystack
        .to_ascii_lowercase()
        .find(&needle.to_ascii_lowercase())
}

/// 进程内唯一的临时目录（`--write-pages` 的落盘位置）。
fn unique_temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("{tag}-{}-{n}", std::process::id()))
}

/// 读取 `--write-pages` 落盘的页面：取目录里最大的 `.dump` 文件。
///
/// 该参数按 URL 派生文件名（含百分号编码等），名字不可预测，因此按扩展名筛选、
/// 取体积最大者——一个目录里只会有本次抓取的那一页。
fn read_page_dump(dir: &Path) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("dump") {
            continue;
        }
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        if best.as_ref().map(|(best_size, _)| size > *best_size).unwrap_or(true) {
            best = Some((size, path));
        }
    }
    let (_, path) = best?;
    std::fs::read(&path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// 文件头三字节是否为 JPEG magic（`FF D8 FF`）。
/// 用「文件头」而不是「文件是否存在」来判断封面是否真的下来了：目标站点的 CDN
/// 在令牌过期 / 被挡时可能返回一张 HTML 或 JSON 错误页，那种「文件」并不是封面，
/// 贴到卡片上就是破图。只读前 3 字节，不把整张图读进内存。
fn jpeg_at(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut head = [0u8; 3];
    file.read_exact(&mut head).is_ok() && head == [0xff, 0xd8, 0xff]
}

/// 读取目录中文件名以 `prefix` 开头、体积最大的文件内容。
///
/// yt-dlp 的 `-o` 用 `%(ext)s` 时真实扩展名由响应头决定（可能是 `.unknown_video`），
/// 无法预先知道，因此按前缀筛选；`.part` / `.ytdl` 是未完成的中间文件，跳过。
fn read_named_dump(dir: &Path, prefix: &str) -> Option<Vec<u8>> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(prefix) || name.ends_with(".part") || name.ends_with(".ytdl") {
            continue;
        }
        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        if best.as_ref().map(|(best_size, _)| size > *best_size).unwrap_or(true) {
            best = Some((size, entry.path()));
        }
    }
    let (_, path) = best?;
    std::fs::read(&path).ok()
}

// ---------------------------------------------------------------------------
// 详情页解析（纯字符串处理，不引入 HTML 解析依赖）
// ---------------------------------------------------------------------------

/// 从 yt-dlp 的 `[download]  12.3% of ...` 行里取百分比。
fn parse_progress_percent(line: &str) -> Option<f64> {
    let rest = line.strip_prefix("[download]")?.trim_start();
    let head = rest.split('%').next()?;
    head.trim().parse::<f64>().ok()
}

/// 从详情页 HTML 解析出站点字段。
///
/// 判定规则与列表页解析一致：只认结构稳定的标记（`id` / `property` / `class`），
/// 拿不准就留空，宁可少字段也不要塞进错误内容。
fn parse_detail(html: &str, detail_url: &str) -> OnlineDetail {
    // 参数用于从「清單」里排除当前条目自身

    let title = text_of_element(html, "id=\"shareBtn-title\"", "</h3")
        .map(|raw| clean_text(&raw))
        .unwrap_or_default();

    let overview = meta_content(html, "og:description").filter(|text| !text.is_empty());
    let duration_ms = meta_content(html, "og:video:duration")
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .map(|secs| secs.saturating_mul(1000));
    let frame_url = meta_content(html, "og:image").filter(|text| !text.is_empty());

    // 发行日期只在标题之后的统计行里找，避免误取简介里提到的日期
    let after_title = html
        .find("id=\"shareBtn-title\"")
        .and_then(|at| html[at..].find("</h3").map(|rel| at + rel))
        .unwrap_or(0);
    let stats: String = html[after_title..].chars().take(2000).collect();
    let release_date = find_date(&stats);

    let author = text_of_element(html, "id=\"video-artist-name\"", "</a")
        .map(|raw| clean_text(&raw))
        .filter(|text| !text.is_empty());

    // 类别：作者锚点之后 1500 字符内的 genre 链接（作者链接本身带 query=，排除）
    let categories = html
        .find("id=\"video-artist-name\"")
        .and_then(|at| html[at..].find("</a").map(|rel| at + rel + "</a".len()))
        .map(|start| {
            let window: String = html[start..].chars().take(1500).collect();
            let mut values: Vec<String> = Vec::new();
            for (href, raw) in anchors_in(&window) {
                let href = decode_entities(&href);
                if !href.contains("search?genre=") || href.contains("query=") {
                    continue;
                }
                let text = clean_text(&raw);
                if text.is_empty() || values.contains(&text) {
                    continue;
                }
                values.push(text);
                if values.len() >= 5 {
                    break;
                }
            }
            values
        })
        .unwrap_or_default();

    let tags = parse_tags(html);
    let external_code = bracket_code(&title);

    let (series, series_url, related) = parse_playlist(html);
    // 当前条目自身也在清单里，关联列表只保留其他作品
    let current = video_id(detail_url);
    let related: Vec<RelatedWork> = related
        .into_iter()
        .filter(|work| match (&current, video_id(&work.url)) {
            (Some(current), Some(other)) => other != *current,
            _ => true,
        })
        .collect();

    OnlineDetail {
        title,
        overview,
        duration_ms,
        release_date,
        author,
        categories,
        tags,
        external_code,
        frame_url,
        comments: Vec::new(),
        series,
        series_url,
        related,
    }
}

/// 解析详情页右侧的「清單」（播放清单 / 系列）区块。
///
/// 站点把同系列作品放在 `#playlist-top-block`（清单名与地址）与
/// `#playlist-scroll`（每张卡片都带 `data-href="...watch?v=NNN"`）里。
/// 同一页面有桌面 / 移动两份相同区块，取第一份即可。
/// 解析不到就整体留空：宁可没有关联，也不要错关联。
fn parse_playlist(html: &str) -> (Option<String>, Option<String>, Vec<RelatedWork>) {
    let Some(top) = html.find("id=\"playlist-top-block\"") else {
        return (None, None, Vec::new());
    };
    // 清单名与清单地址都在滚动区之前
    let head_end = find_from(html, top, "id=\"playlist-scroll\"")
        .or_else(|| find_from(html, top, "id=\"playlist-footer\""))
        .unwrap_or(html.len());
    let head: String = html[top..head_end].chars().take(4000).collect();

    let mut series = None;
    let mut series_url = None;
    for (href, raw) in anchors_in(&head) {
        let href = decode_entities(&href);
        if !href.contains("/playlist?list=") {
            continue;
        }
        let text = clean_text(&raw);
        if text.is_empty() {
            continue;
        }
        series = Some(text);
        series_url = Some(href);
        break;
    }

    let scroll_end = find_from(html, head_end, "id=\"playlist-footer\"").unwrap_or(html.len());
    let scroll: String = html[head_end..scroll_end.max(head_end)]
        .chars()
        .take(80_000)
        .collect();

    let mut related: Vec<RelatedWork> = Vec::new();
    let mut cursor = 0usize;
    while let Some(at) = find_from(&scroll, cursor, "data-href=\"") {
        let value_start = at + "data-href=\"".len();
        let Some(value_len) = scroll[value_start..].find('"') else {
            break;
        };
        let href = decode_entities(&scroll[value_start..value_start + value_len]);
        cursor = value_start + value_len;
        if !href.contains("/watch?v=") {
            continue;
        }
        // 标题取卡片内 `video-title` 之后的第一个锚点：卡片前面还有缩略图锚点，
        // 它的文本是时长 / 播放量，不能当标题。
        let window_end = find_from(&scroll, cursor, "data-href=\"").unwrap_or(scroll.len());
        let window: String = scroll[cursor..window_end].chars().take(4000).collect();
        let title = find_from(&window, 0, "video-title")
            .and_then(|at| anchors_in(&window[at..]).into_iter().next())
            .map(|(_, raw)| clean_text(&raw))
            .unwrap_or_default();
        if related.iter().any(|work| work.url == href) {
            continue;
        }
        related.push(RelatedWork { title, url: href });
    }
    (series, series_url, related)
}

/// 解析评论 HTML（`/loadComment` 返回的 `comments` 字段）。
///
/// 每条评论以 `report-btn-wrapper` 的 `<div>` 起始；块内第一个锚点是作者，
/// 第一个 `comment-index-text` 里取时间，第二个才是正文。表单块没有该标记，
/// 因此自然不会进入结果；正文为空的块（点赞 / 举报等装饰块）也跳过。最多 10 条。
fn parse_comments(html: &str) -> Vec<ScrapedComment> {
    const MARKER: &str = "report-btn-wrapper";
    let mut comments: Vec<ScrapedComment> = Vec::new();
    let mut cursor = 0usize;

    while let Some(at) = find_from(html, cursor, MARKER) {
        let Some(tag_end) = html[at..].find('>').map(|rel| at + rel) else {
            break;
        };
        let block_start = tag_end + 1;
        let block_end = find_from(html, block_start, MARKER).unwrap_or(html.len());
        cursor = block_end;
        let block = &html[block_start..block_end];

        let author = anchors_in(block)
            .into_iter()
            .next()
            .map(|(_, raw)| {
                // 作者锚点里还套着时间 `<span>`，作者名只到它之前
                let part = match raw.find("<span") {
                    Some(span) => &raw[..span],
                    None => &raw,
                };
                clean_text(part)
            })
            .filter(|text| !text.is_empty());

        let first_meta = find_from(block, 0, "class=\"comment-index-text\"");
        let posted_at = first_meta.and_then(|at| {
            let tag_end = at + block[at..].find('>')?;
            let inner_end = tag_end + block[tag_end..].find("</div>")?;
            let inner = &block[tag_end + 1..inner_end];
            let span_at = inner.find("<span")?;
            let span_tag_end = span_at + inner[span_at..].find('>')?;
            let span_end = span_tag_end + inner[span_tag_end..].find("</span>")?;
            let text = clean_text(&inner[span_tag_end + 1..span_end]);
            (!text.is_empty()).then_some(text)
        });

        let content = first_meta
            .and_then(|at| find_from(block, at + 1, "class=\"comment-index-text\""))
            .and_then(|at| {
                let tag_end = at + block[at..].find('>')?;
                let inner_end = tag_end + block[tag_end..].find("</div>")?;
                Some(clean_text(&block[tag_end + 1..inner_end]))
            })
            .unwrap_or_default();
        if content.is_empty() {
            continue; // 没有正文的块（表单 / 装饰）不算评论
        }

        comments.push(ScrapedComment {
            author,
            score: None,
            content,
            likes: 0, // 站点不提供点赞数
            posted_at,
        });
        if comments.len() >= 10 {
            break;
        }
    }
    comments
}

/// 取 `<div class="single-video-tag">` 块内首个锚点的文本（截到 `<span` 前）。
fn parse_tags(html: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    while let Some(at) = find_from(html, cursor, "class=\"single-video-tag\"") {
        let Some(open) = find_from(html, at, "<a") else {
            break;
        };
        let Some(tag_len) = html[open..].find('>') else {
            break;
        };
        let tag_end = open + tag_len;
        let Some(close_len) = html[tag_end..].find("</a>") else {
            break;
        };
        let inner = &html[tag_end + 1..tag_end + close_len];
        cursor = tag_end + close_len + "</a>".len();
        // 站点在标签文本后附带计数 `<span>(1)</span>`，它不是标签本身
        let text_part = match inner.find("<span") {
            Some(span) => &inner[..span],
            None => inner,
        };
        let text = clean_text(text_part);
        if !text.is_empty() && !tags.contains(&text) {
            tags.push(text);
            if tags.len() >= 20 {
                break;
            }
        }
    }
    tags
}

/// 从标题的 `[...]` 里取番号：长度 2..=20 且只含字母 / 数字 / `_` / `-`。
fn bracket_code(title: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(open) = find_from(title, from, "[") {
        let rest = &title[open + 1..];
        let Some(close) = rest.find(']') else {
            break;
        };
        let inner = rest[..close].trim();
        let count = inner.chars().count();
        if (2..=20).contains(&count)
            && inner
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            return Some(inner.to_owned());
        }
        from = open + 1;
    }
    None
}

/// 取 HTML 中某个标记（如 `id="x"`）所在元素的文本。
///
/// `close` 是结束标签的前缀（如 `</h3`）：元素内部的嵌套标签由 [`strip_tags`]
/// 一并剥掉，因此不必真正匹配 DOM。
fn text_of_element(html: &str, marker: &str, close: &str) -> Option<String> {
    let at = html.find(marker)?;
    let tag_end = at + html[at..].find('>')?;
    let rest = &html[tag_end + 1..];
    let end = rest.find(close)?;
    Some(rest[..end].to_owned())
}

/// 取 `<meta>` 的 `content`（按 `property` / `name` 的取值定位）。
fn meta_content(html: &str, key: &str) -> Option<String> {
    let at = html.find(key)?;
    let start = html[..at].rfind("<meta")?;
    let end = start + html[start..].find('>')?;
    attr_value(&html[start..=end], "content").map(|value| decode_entities(value.trim()))
}

/// 取片段中所有 `<a>` 的（原始 href，**原始 inner HTML**）。
///
/// 文本清洗由调用方负责：作者锚点要截掉后面的 `<span>` 时间，类别锚点则整段清洗。
fn anchors_in(segment: &str) -> Vec<(String, String)> {
    let mut anchors = Vec::new();
    let mut cursor = 0usize;
    while let Some(open) = find_from(segment, cursor, "<a") {
        let is_anchor = segment[open + 2..]
            .chars()
            .next()
            .map(|c| c.is_whitespace() || c == '>')
            .unwrap_or(false);
        if !is_anchor {
            cursor = open + 2;
            continue;
        }
        let Some(tag_len) = segment[open..].find('>') else {
            break;
        };
        let tag_end = open + tag_len;
        let Some(close_len) = segment[tag_end..].find("</a>") else {
            break;
        };
        let inner = &segment[tag_end + 1..tag_end + close_len];
        cursor = tag_end + close_len + "</a>".len();
        let href = attr_value(&segment[open..tag_end], "href").unwrap_or_default();
        anchors.push((href, inner.to_owned()));
    }
    anchors
}

/// 取文本里的第一个 `YYYY-MM-DD` 日期。
fn find_date(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    for index in 0..=bytes.len() - 10 {
        let window = &bytes[index..index + 10];
        if window[4] == b'-'
            && window[7] == b'-'
            && window[..4].iter().all(u8::is_ascii_digit)
            && window[5..7].iter().all(u8::is_ascii_digit)
            && window[8..].iter().all(u8::is_ascii_digit)
        {
            return text.get(index..index + 10).map(str::to_owned);
        }
    }
    None
}

/// 去掉 `<...>` 标签。刻意在解码实体**之前**做：正文里的 `&lt;` 解码后会变成
/// `<`，那时再剥就会误吞正文。
fn strip_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

/// 元素文本的公共清洗：去标签 → 解实体 → 去首尾空白。
fn clean_text(raw: &str) -> String {
    let stripped = strip_tags(raw);
    decode_entities(&stripped).trim().to_owned()
}

/// 从详情页地址里取视频 id（`v=NNNNN` 的数字部分）。
fn video_id(url: &str) -> Option<String> {
    let at = url.find("v=")?;
    let digits: String = url[at + 2..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    (!digits.is_empty()).then_some(digits)
}

// ---------------------------------------------------------------------------
// 纯函数：JSON 解析与字段提取
// ---------------------------------------------------------------------------

/// 从 yt-dlp 输出中取出 JSON。
///
/// yt-dlp 可能在 JSON 前/后打印杂项（如进度行），因此取**第一个 `{` 到最后一个 `}`**
/// 之间的子串再解析；解析失败返回可读错误并附带输出片段（截断到 200 字符）。
fn parse_json(raw: &str) -> Result<serde_json::Value> {
    let slice = match (raw.find('{'), raw.rfind('}')) {
        (Some(start), Some(end)) if start <= end => &raw[start..=end],
        _ => "",
    };
    serde_json::from_str::<serde_json::Value>(slice).map_err(|_| {
        // 领域层没有专门的 Format 变体，解析失败归类为底层失败（Backend）
        PortError::Backend(format!("解析 yt-dlp JSON 失败：{}", snippet(raw.trim(), 200)))
    })
}

/// 取出条目数组。若无 `entries`（或它不是数组），则把整个对象当作单条候选。
fn extract_entries(root: &serde_json::Value) -> Vec<&serde_json::Value> {
    match root.get("entries") {
        Some(entries) => match entries.as_array() {
            Some(array) => array.iter().collect(),
            None => vec![root],
        },
        None => vec![root],
    }
}

/// 取详情页地址：优先 `webpage_url`，否则 `url`，否则 `original_url`；须以 http 开头。
fn detail_url(entry: &serde_json::Value) -> Option<String> {
    for key in ["webpage_url", "url", "original_url"] {
        if let Some(value) = entry.get(key).and_then(|v| v.as_str()) {
            let value = value.trim();
            if value.starts_with("http") {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// 规范化 URL：与 `crates/adapters/src/media_source.rs` 的同名私有函数行为一致
/// （trim + 去掉末尾 `/`），本文件自持一份，不跨文件导出。
fn normalize_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_owned()
}

/// 截断文本到 `limit` 个字符，供诊断信息使用。
fn snippet(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// 影片缓存文件名（含 `.mp4`），按详情页地址确定性命名。
///
/// 与封面同理：同一详情页在任何一次会话里都映射到同一个文件，因此「重复点播放」
/// 天然复用已下载的内容，而不是重下一份。
fn stream_file_name(url: &str) -> String {
    format!("online-{:016x}.mp4", fnv1a_64(url))
}

/// 播放器节点上的 `data-video`。没有这个节点就不是「先向站点要地址」的页面。
fn player_video_id(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..]
        .find("id=\"player\"")
        .or_else(|| lower[from..].find("id='player'"))
    {
        let at = from + rel;
        let start = html[..at].rfind('<').unwrap_or(at);
        let end = html[at..]
            .find('>')
            .map(|i| at + i)
            .unwrap_or(html.len().saturating_sub(1));
        let tag = &html[start..=end.min(html.len() - 1)];
        if let Some(id) = attr_value(tag, "data-video") {
            let id = id.trim();
            if !id.is_empty()
                && id
                    .chars()
                    .all(|ch| ch.is_ascii_hexdigit() || ch == '-')
            {
                return Some(id.to_owned());
            }
        }
        from = at + 8;
    }
    None
}

fn playback_media_url(body: &str, origin: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let url = value.get("url")?.as_str()?.trim();
    if url.is_empty() {
        return None;
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        Some(url.to_owned())
    } else {
        resolve_page_href(url, &format!("{origin}/"))
    }
}

fn playback_locked(body: &str) -> bool {
    body.contains("未解锁") || body.contains("需要付费") || body.contains("付费")
}

fn playback_error_text(status: u16, body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(message) = value.get("error").and_then(|item| item.as_str()) {
            let message = message.trim();
            if !message.is_empty() {
                return message.to_owned();
            }
        }
    }
    if status == 402 {
        "这一集未解锁".to_owned()
    } else if status == 401 {
        "播放凭证无效，请重试".to_owned()
    } else {
        format!("播放地址获取失败（{status}）")
    }
}

fn netscape_from_set_cookie(header: &str, host: &str) -> Option<String> {
    let mut parts = header.split(';');
    let pair = parts.next()?.trim();
    let (name, value) = pair.split_once('=')?;
    let name = name.trim();
    let value = value.trim();
    if name.is_empty() || name.starts_with('$') {
        return None;
    }
    let mut path = "/".to_owned();
    let mut secure = false;
    let mut http_only = false;
    let mut max_age: Option<i64> = None;
    let mut domain = host.to_owned();
    for attr in parts {
        let attr = attr.trim();
        if attr.eq_ignore_ascii_case("secure") {
            secure = true;
        } else if attr.eq_ignore_ascii_case("httponly") {
            http_only = true;
        } else if let Some((key, val)) = attr.split_once('=') {
            let val = val.trim().trim_matches('"');
            if key.trim().eq_ignore_ascii_case("path") && !val.is_empty() {
                path = val.to_owned();
            } else if key.trim().eq_ignore_ascii_case("domain") && !val.is_empty() {
                domain = val.trim_start_matches('.').to_owned();
            } else if key.trim().eq_ignore_ascii_case("max-age") {
                max_age = val.parse().ok();
            }
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let expiry = match max_age {
        Some(age) if age > 0 => now + age,
        _ => 0,
    };
    let domain = if http_only {
        format!("#HttpOnly_{domain}")
    } else {
        domain
    };
    let secure = if secure { "TRUE" } else { "FALSE" };
    Some(format!("{domain}\tFALSE\t{path}\t{secure}\t{expiry}\t{name}\t{value}"))
}

/// 详情页里可直接播放的媒体地址：先 HLS（`.m3u8`），再直链视频（`.mp4`）。
///
/// 站点的播放器由 `<script>` 初始化（`const source = '…m3u8…'`），yt-dlp 的 generic
/// 提取器不会解析 JS 变量，于是以 `Unsupported URL` 失败、什么也下载不到。
/// 这里直接扫页面文本，把可交给播放内核的绝对地址捞出来。
pub(crate) fn extract_media_url(html: &str) -> Option<String> {
    [".m3u8", ".mp4"]
        .iter()
        .find_map(|needle| find_url_containing(html, needle))
        .map(|url| decode_entities(&url))
}

/// 页面里的相对媒体地址，例如 `<video src="/s/1.mp4?q=high">`。
fn relative_media_url(html: &str, page_url: &str) -> Option<String> {
    for needle in [".m3u8", ".mp4"] {
        let mut cursor = 0usize;
        while let Some(rel) = html[cursor..].find(needle) {
            let at = cursor + rel;
            cursor = at + needle.len();
            let head = &html[..at];
            let start = head.rfind(['"', '\'']).map(|i| i + 1)?;
            if head[start..].chars().any(|ch| ch.is_whitespace() || ch == '>') {
                continue;
            }
            let tail = &html[at..];
            let end = tail
                .find(|ch: char| matches!(ch, '"' | '\'' | '>' | '<' | ')' | ']') || ch.is_whitespace())
                .unwrap_or(tail.len());
            let raw = decode_entities(&html[start..at + end]);
            if raw.starts_with("http://") || raw.starts_with("https://") {
                continue;
            }
            if let Some(abs) = resolve_page_href(&raw, page_url) {
                return Some(abs);
            }
        }
    }
    None
}

/// 找到第一个「包含 `needle` 且形如完整 URL」的片段。
fn find_url_containing(html: &str, needle: &str) -> Option<String> {
    let mut cursor = 0usize;
    while let Some(rel) = html[cursor..].find(needle) {
        let at = cursor + rel;
        cursor = at + needle.len();
        // 向前回溯到最近的协议头；中间若夹着引号 / 空白 / 标签，说明不是同一个地址
        let head = &html[..at];
        let start = match (head.rfind("https://"), head.rfind("http://")) {
            (Some(https), Some(http)) => https.max(http),
            (Some(start), None) | (None, Some(start)) => start,
            (None, None) => continue,
        };
        if head[start..]
            .chars()
            .any(|ch| matches!(ch, '"' | '\'' | '>' | '<') || ch.is_whitespace())
        {
            continue;
        }
        let tail = &html[at..];
        let end = tail
            .find(|ch: char| {
                matches!(ch, '"' | '\'' | '>' | '<' | ')' | ']') || ch.is_whitespace()
            })
            .unwrap_or(tail.len());
        return Some(html[start..at + end].to_owned());
    }
    None
}

/// 直链播放时的请求头：防盗链的 CDN 通常校验 Referer 与浏览器 UA。
fn media_headers(detail: &str) -> Vec<(String, String)> {
    let mut headers = vec![(
        "User-Agent".to_owned(),
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
         (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
            .to_owned(),
    )];
    let origin = url_origin(detail);
    if !origin.is_empty() {
        headers.push(("Referer".to_owned(), format!("{origin}/")));
    }
    headers
}

/// 封面文件名（含 `.jpg`），确定性命名。
fn cover_file_name(url: &str) -> String {
    format!("{}.jpg", cover_stem(url))
}

/// 封面文件主名（不含扩展名），供 yt-dlp `-o` 使用。
fn cover_stem(url: &str) -> String {
    format!("online-{:016x}", fnv1a_64(url))
}

/// FNV-1a 64 位哈希（与 L0 `source_id_for` 同款算法：先小写化再逐字节散列）。
fn fnv1a_64(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.to_lowercase().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

// ---------------------------------------------------------------------------
// 单测：全部使用 FakeRunner，绝不真的调用 yt-dlp（沙箱内无网络）
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;

    /// 一段「JPEG 头正确」的最小字节串：`fetch_cover_image` 只校验前三字节 magic，
    /// 因此不必造一张真图。
    const JPEG_BYTES: [u8; 4] = [0xff, 0xd8, 0xff, 0xe0];

    struct ScriptedJsonPost {
        replies: Mutex<VecDeque<JsonReply>>,
        calls: Mutex<Vec<String>>,
    }

    impl ScriptedJsonPost {
        fn new(replies: Vec<JsonReply>) -> Self {
            Self {
                replies: Mutex::new(replies.into()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("锁不可中毒").clone()
        }
    }

    impl SiteJsonPost for ScriptedJsonPost {
        fn post_empty_json(&self, url: &str, _cookie: &str, _referer: &str) -> Result<JsonReply> {
            self.calls.lock().expect("锁不可中毒").push(url.to_owned());
            self.replies
                .lock()
                .expect("锁不可中毒")
                .pop_front()
                .ok_or_else(|| PortError::Backend("没有预设的 JSON 响应".into()))
        }
    }

    /// 替身运行器的一次「调用结局」：直接返回文本，或模拟 `--write-pages`
    /// 把页面写进工作目录后以失败退出，或模拟下载直链图片把字节写到 `-o` 路径。
    enum FakeOut {
        Text(String),
        /// 把页面落到 `cwd/page.dump`，并像 yt-dlp 那样以「Unsupported URL」失败退出。
        Dump(String),
        /// 把给定字节写到 `-o` 指定的路径（模拟 yt-dlp 下载直链图片）。
        Image(Vec<u8>),
    }

    /// 预设「调用 → 结局」队列的替身运行器，并记录每次调用与每次分离下载。
    struct FakeRunner {
        outputs: Mutex<VecDeque<FakeOut>>,
        calls: Mutex<Vec<(PathBuf, Vec<String>)>>,
        spawns: Mutex<Vec<Vec<String>>>,
        /// 起下载时抛错（模拟缺 yt-dlp / 无法建进程）。
        spawn_error: Option<String>,
        /// 每次 `spawn` 配发的开关，测试据此把「下载中」翻成终态。
        knobs: Mutex<Vec<DownloadKnob>>,
    }

    impl FakeRunner {
        fn new(outputs: Vec<FakeOut>) -> Self {
            Self {
                outputs: Mutex::new(outputs.into()),
                calls: Mutex::new(Vec::new()),
                spawns: Mutex::new(Vec::new()),
                spawn_error: None,
                knobs: Mutex::new(Vec::new()),
            }
        }

        /// 一次 `run` 都不该发生的场景（例如 `open` 必须零联网）。
        fn never_called() -> Self {
            Self::new(Vec::new())
        }

        fn calls(&self) -> Vec<(PathBuf, Vec<String>)> {
            self.calls.lock().expect("锁不可中毒").clone()
        }

        fn spawns(&self) -> Vec<Vec<String>> {
            self.spawns.lock().expect("锁不可中毒").clone()
        }

        /// 第 `index` 次 `spawn` 配发的开关。
        fn knob(&self, index: usize) -> DownloadKnob {
            self.knobs.lock().expect("锁不可中毒")[index].clone()
        }

        /// 在「起下载」这一步就失败（`spawn` 返回错误）。
        fn failing_spawn(mut self) -> Self {
            self.spawn_error = Some("未找到可执行文件: yt-dlp.exe".into());
            self
        }
    }

    /// 替身下载的遥控开关：测试用它把「下载中」翻成「完成 / 失败」。
    #[derive(Clone, Default)]
    struct DownloadKnob {
        /// 0 = 仍在运行，1 = 正常结束，2 = 失败。
        code: Arc<AtomicU32>,
        /// 是否被 `kill` 过。
        killed: Arc<AtomicBool>,
        /// 失败文本。
        message: Arc<Mutex<String>>,
    }

    impl DownloadKnob {
        fn finish(&self) {
            self.code.store(1, Ordering::SeqCst);
        }

        fn fail(&self, message: &str) {
            *self.message.lock().expect("锁不可中毒") = message.to_owned();
            self.code.store(2, Ordering::SeqCst);
        }

        fn killed(&self) -> bool {
            self.killed.load(Ordering::SeqCst)
        }
    }

    impl DownloadHandle for DownloadKnob {
        fn poll(&mut self) -> Option<DownloadState> {
            match self.code.load(Ordering::SeqCst) {
                1 => Some(DownloadState::Finished),
                2 => Some(DownloadState::Failed(
                    self.message.lock().expect("锁不可中毒").clone(),
                )),
                _ => None,
            }
        }

        fn kill(&mut self) {
            self.killed.store(true, Ordering::SeqCst);
        }
    }

    impl ProcessRunner for FakeRunner {
        fn run(&self, program: &Path, args: &[String], cwd: Option<&Path>) -> Result<String> {
            self.calls
                .lock()
                .expect("锁不可中毒")
                .push((program.to_path_buf(), args.to_vec()));
            let mut outputs = self.outputs.lock().expect("锁不可中毒");
            let out = outputs
                .pop_front()
                .ok_or_else(|| PortError::Backend("FakeRunner 预设输出已用尽".into()))?;
            match out {
                FakeOut::Text(text) => Ok(text),
                FakeOut::Dump(html) => {
                    let dir = cwd.expect("模拟 --write-pages 时必须给出工作目录");
                    std::fs::write(dir.join("page.dump"), html).expect("写页面文件");
                    // 站点无 extractor 时 yt-dlp 抓完页面仍以非零退出
                    Err(PortError::Backend("yt-dlp 退出码 1: Unsupported URL".into()))
                }
                FakeOut::Image(bytes) => {
                    let at = args
                        .iter()
                        .position(|a| a == "-o")
                        .expect("模拟下载图片时必须给出 -o");
                    let path = PathBuf::from(&args[at + 1]);
                    if let Some(dir) = path.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    std::fs::write(path, &bytes).expect("写图片文件");
                    Ok(String::new())
                }
            }
        }

        fn spawn(&self, _program: &Path, args: &[String], _log: &Path) -> Result<Box<dyn DownloadHandle>> {
            if let Some(message) = &self.spawn_error {
                return Err(PortError::Backend(message.clone()));
            }
            self.spawns
                .lock()
                .expect("锁不可中毒")
                .push(args.to_vec());
            let knob = DownloadKnob::default();
            self.knobs.lock().expect("锁不可中毒").push(knob.clone());
            Ok(Box::new(knob))
        }
    }

    /// 收集被提交的候选项，可预设取消态。
    struct CollectSink {
        items: Mutex<Vec<DiscoveredItem>>,
        cancelled: AtomicBool,
    }

    impl CollectSink {
        fn new() -> Self {
            Self {
                items: Mutex::new(Vec::new()),
                cancelled: AtomicBool::new(false),
            }
        }

        fn items(&self) -> Vec<DiscoveredItem> {
            self.items.lock().expect("锁不可中毒").clone()
        }
    }

    impl DiscoverSink for CollectSink {
        fn submit(&self, item: DiscoveredItem) -> Result<()> {
            self.items.lock().expect("锁不可中毒").push(item);
            Ok(())
        }

        fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::SeqCst)
        }
    }

    /// 建一个进程内唯一且已存在的临时目录（用于海报缓存目录）。
    fn unique_dir(tag: &str) -> PathBuf {
        let dir = unique_temp_dir(&format!("cinema-online-{tag}"));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    fn online_source(location: &str) -> MediaSource {
        MediaSource {
            id: cinema_domain::model::SourceId::from("src-online"),
            kind: SourceKind::OnlineSite,
            name: "在线站点".into(),
            location: location.into(),
            exclude_rules: None,
            state: cinema_domain::model::SourceState::Idle,
            last_scan_at: None,
        }
    }

    /// 以替身运行器构造提供者。传入 `Arc` 是为了让测试仍能查回调用记录。
    fn provider(runner: Arc<FakeRunner>, covers: PathBuf) -> OnlineSiteProvider {
        provider_with(runner, covers, unique_dir("streams"), Arc::new(DownloadRegistry::new()))
    }

    /// 构造提供者并显式给出影片缓存目录与下载登记表（下载类测试要能查回它们）。
    fn provider_with(
        runner: Arc<FakeRunner>,
        covers: PathBuf,
        streams: PathBuf,
        downloads: Arc<DownloadRegistry>,
    ) -> OnlineSiteProvider {
        OnlineSiteProvider::with_runner(
            PathBuf::from("yt-dlp.exe"),
            covers,
            streams,
            downloads,
            runner,
        )
    }

    /// 造一个带详情页地址的在线条目。
    fn online_item(detail: &str) -> MediaItem {
        let mut item = MediaItem::pending_fill("it-1", "src-online", "样本");
        item.url = Some(detail.into());
        item
    }

    /// 真实站点的卡片结构（含一个外站广告卡与一个无图导航链接，二者都必须被滤掉）。
    const LISTING_HTML: &str = r#"
      <ul class="pagination"><li><a class="page-link" href="?genre=x&amp;page=2">2</a></li></ul>
      <a href="https://l.erodalabs.com/s/7duYXu" target="_blank">
        <div class="home-rows-videos-div"><img src="https://cdn.test/ad.jpg"></div>
      </a>
      <a style="text-decoration: none;" href="https://site.test/watch?v=408297" >
        <div class="video-card-inner">
          <img loading="lazy" src="https://cdn.test/image/cover/408297.jpg?secure=abc">
          <div class="home-rows-videos-title"> 少女彈珠汽水 8 </div>
        </div>
      </a>
      <a href="https://site.test/watch?v=408310">
        <div class="video-card-inner">
          <img src="https://cdn.test/image/cover/408310.jpg">
          <div class="home-rows-videos-title">A &amp; B 第2話</div>
        </div>
      </a>
    "#;

    #[test]
    fn discover_parses_flat_playlist_into_candidates() {
        let json = r#"{"_type":"playlist","entries":[
            {"title":"第一集","webpage_url":"https://site.test/ep1/","url":"https://site.test/ep1/"},
            {"title":"第二集","webpage_url":"https://site.test/ep2"}
        ]}"#;
        let provider = provider(
            Arc::new(FakeRunner::new(vec![FakeOut::Text(json.into())])),
            unique_dir("playlist"),
        );
        let sink = CollectSink::new();

        let stat = provider
            .discover(&online_source("https://site.test/list"), &sink)
            .expect("列表页发现应成功");

        assert_eq!(stat.discovered, 2, "两个 entry 应产出两个候选");
        let items = sink.items();
        assert_eq!(items.len(), 2);
        for item in &items {
            let poster = item.poster_ref.as_deref().expect("在线条目应登记封面文件名");
            assert!(poster.starts_with("online-"), "封面文件名必须有 online- 前缀");
            assert!(poster.ends_with(".jpg"), "封面文件名必须以 .jpg 结尾");
            assert!(
                item.stable_key.starts_with("src-online"),
                "稳定键必须以源 id 开头"
            );
        }
        assert_eq!(
            items[0].stable_key, "src-online|https://site.test/ep1",
            "稳定键应使用规范化后的详情页地址（去掉末尾 /）"
        );
        assert_eq!(items[0].url.as_deref(), Some("https://site.test/ep1/"));
    }

    #[test]
    fn discover_parses_single_video_object() {
        let json = r#"{"_type":"video","title":"独条","webpage_url":"https://site.test/solo"}"#;
        let provider = provider(
            Arc::new(FakeRunner::new(vec![FakeOut::Text(json.into())])),
            unique_dir("single"),
        );
        let sink = CollectSink::new();

        let stat = provider
            .discover(&online_source("https://site.test/solo"), &sink)
            .expect("单条视频页发现应成功");

        assert_eq!(stat.discovered, 1, "无 entries 时应按单条处理");
        assert_eq!(
            sink.items()[0].title_hint.as_deref(),
            Some("独条"),
            "标题应取自顶层 title"
        );
    }

    #[test]
    fn discover_falls_back_to_listing_html_when_ytdlp_has_no_extractor() {
        // 第 1 次调用：yt-dlp 不认识该站点，返回非 JSON；第 2 次：落盘页面后失败退出
        let runner = Arc::new(FakeRunner::new(vec![
            FakeOut::Text("ERROR: Unsupported URL".into()),
            FakeOut::Dump(LISTING_HTML.into()),
        ]));
        let provider = provider(runner, unique_dir("fallback"));
        let sink = CollectSink::new();

        let stat = provider
            .discover(&online_source("https://site.test/search?genre=x"), &sink)
            .expect("无 extractor 的站点应回落到页面解析");

        assert_eq!(stat.discovered, 2, "只应采纳两个站内视频卡片");
        let items = sink.items();
        assert_eq!(items[0].url.as_deref(), Some("https://site.test/watch?v=408297"));
        assert_eq!(
            items[0].title_hint.as_deref(),
            Some("少女彈珠汽水 8"),
            "标题应取自卡片内 title 元素并去掉首尾空白"
        );
        assert_eq!(
            items[1].title_hint.as_deref(),
            Some("A & B 第2話"),
            "标题里的 HTML 实体应被解码"
        );
    }

    #[test]
    fn listing_parse_skips_foreign_and_imageless_links() {
        let cards = parse_cards(LISTING_HTML, "https://site.test/search?genre=x");
        let details: Vec<&str> = cards.iter().map(|c| c.detail.as_str()).collect();
        assert_eq!(
            details,
            vec![
                "https://site.test/watch?v=408297",
                "https://site.test/watch?v=408310"
            ],
            "外站广告与无封面图的翻页链接都不得进入候选"
        );
    }

    #[test]
    fn next_page_follows_query_page_without_asking_for_a_range() {
        let next = next_listing_url(LISTING_HTML, "https://site.test/search?genre=x")
            .expect("列表页上的 page=2 应被当成下一页");
        assert_eq!(next, "https://site.test/search?genre=x&page=2");
    }

    #[test]
    fn listing_pages_finds_catalog_then_follows_pagination() {
        let home = r#"<a href="/login">登录</a><a href="/videos">最新影片</a>"#;
        let page1 = r#"
            <a href="/videos?page=2">下一页</a>
            <a href="https://site.test/watch?v=1"><img src="https://cdn.test/1.jpg"><div class="home-rows-videos-title">甲</div></a>
        "#;
        let page2 = r#"
            <a href="https://site.test/watch?v=2"><img src="https://cdn.test/2.jpg"><div class="home-rows-videos-title">乙</div></a>
        "#;
        let runner = Arc::new(FakeRunner::new(vec![
            FakeOut::Text("Unsupported URL".into()),
            FakeOut::Dump(home.into()),
            FakeOut::Dump(page1.into()),
            FakeOut::Dump(page2.into()),
        ]));
        let provider = provider(runner.clone(), unique_dir("crawl"));
        let pages = provider
            .listing_pages("https://site.test/")
            .expect("首页应自动找到目录并翻页");
        assert_eq!(
            pages,
            vec![
                "https://site.test/videos".to_owned(),
                "https://site.test/videos?page=2".to_owned(),
            ]
        );

        let sink = CollectSink::new();
        let stat = provider
            .discover(&online_source("https://site.test/videos"), &sink)
            .expect("已抓过的列表页不应再联网");
        assert_eq!(stat.discovered, 1);
        assert_eq!(runner.calls().len(), 4, "结构化枚举 1 次 + 首页 + 两页列表；发现阶段命中缓存");
    }

    const GATE_HTML: &str = r#"
      <h1>18+</h1>
      <a href="/age?next=/">我已满 18 岁，进入</a>
    "#;

    const CATALOG_HTML: &str = r#"
      <div class="grid">
        <a class="card" href="/watch/1"><span class="thumb"><img src="/p/1.jpg" alt=""></span><span class="b"><h3>甲</h3></span></a>
        <a class="card" href="/watch/2"><span class="thumb"><img src="/p/2.jpg" alt=""></span><span class="b"><h3>乙</h3></span></a>
      </div>
      <a class="pill" href="/?page=2&amp;q=&amp;sort=">下一页 →</a>
    "#;

    const CATALOG_PAGE2_HTML: &str = r#"
      <div class="grid">
        <a class="card" href="/watch/3"><img src="/p/3.jpg"><div class="home-rows-videos-title">丙</div></a>
      </div>
    "#;

    #[test]
    fn listing_follows_same_site_age_entry_then_paginates() {
        let runner = Arc::new(FakeRunner::new(vec![
            FakeOut::Text("Unsupported URL".into()),
            FakeOut::Dump(GATE_HTML.into()),
            FakeOut::Dump("<p>ok</p>".into()),
            FakeOut::Dump(CATALOG_HTML.into()),
            FakeOut::Dump(CATALOG_PAGE2_HTML.into()),
        ]));
        let covers = unique_dir("age-gate");
        let provider = provider(runner.clone(), covers.clone());
        let pages = provider
            .listing_pages("https://site.test/")
            .expect("确认进入后应读到目录并翻页");
        assert_eq!(
            pages,
            vec![
                "https://site.test/".to_owned(),
                "https://site.test/?page=2&q=&sort=".to_owned(),
            ]
        );

        let urls: Vec<String> = runner
            .calls()
            .into_iter()
            .filter_map(|(_, args)| args.last().cloned())
            .collect();
        assert!(
            urls.iter().any(|url| url.contains("/age?next=")),
            "必须访问页面上的同站进入链接，实际为：{urls:?}"
        );
        let jar = covers.join("site-cookies").join("site.test.txt");
        assert!(jar.is_file(), "会话文件应留在该源的封面目录旁");
        for (_, args) in runner.calls() {
            assert!(
                args.windows(2).any(|w| w[0] == "--cookies" && w[1] == jar.to_string_lossy()),
                "后续请求要带上同一次确认得到的 cookie 文件：{args:?}"
            );
        }

        let sink = CollectSink::new();
        let stat = provider
            .discover(&online_source("https://site.test/"), &sink)
            .expect("确认后的目录页应可复用");
        assert_eq!(stat.discovered, 2);
        assert_eq!(sink.items()[0].url.as_deref(), Some("https://site.test/watch/1"));
        assert_eq!(sink.items()[0].title_hint.as_deref(), Some("甲"));
    }

    #[test]
    fn cookie_header_only_reads_cookies_the_site_already_stored() {
        let covers = unique_dir("cookie-header");
        let provider = provider(Arc::new(FakeRunner::never_called()), covers.clone());
        assert!(provider.cookie_header("https://site.test/watch/1").is_none());
        let jar = covers.join("site-cookies").join("site.test.txt");
        std::fs::create_dir_all(jar.parent().expect("目录")).expect("建 cookie 目录");
        std::fs::write(
            &jar,
            "# Netscape HTTP Cookie File\n.site.test\tTRUE\t/\tFALSE\t0\tage_ok\t1\n",
        )
        .expect("写入站点发回的 cookie");
        assert_eq!(
            provider.cookie_header("https://site.test/watch/1").as_deref(),
            Some("age_ok=1")
        );
    }

    #[test]
    fn series_page_lists_episodes_and_skips_paid_ones() {
        let html = r#"
          <a class="watch-now" href="/dramas/demo/season-1/episode-1/">立即观看</a>
          <a class="series-episode-link" data-episode-number="1" data-paid="false" title="开场" href="/dramas/demo/season-1/episode-1/"><span>01</span>开场</a>
          <a class="series-episode-link" data-episode-number="2" data-paid="true" title="付费集" href="/dramas/demo/season-1/episode-2/">02</a>
          <a class="series-episode-link" data-episode-number="1" data-paid="false" title="第二季" href="/dramas/demo/season-2/episode-1/">第二季</a>
        "#;
        let episodes = parse_series_episodes(html, "https://site.test/dramas/demo/");
        assert_eq!(episodes.len(), 3);
        assert_eq!(episodes[0].season, 1);
        assert_eq!(episodes[0].number, 1);
        assert_eq!(episodes[0].title, "开场");
        assert!(!episodes[0].unavailable);
        assert_eq!(episodes[0].url, "https://site.test/dramas/demo/season-1/episode-1/");
        assert!(episodes[1].unavailable);
        assert_eq!(episodes[2].season, 2);
    }

    #[test]
    fn playable_page_is_not_treated_as_a_series() {
        let html = r#"
          <video src="https://site.test/media/demo/master.m3u8"></video>
          <a class="series-episode-link" data-episode-number="1" href="/dramas/demo/season-1/episode-1/">1</a>
          <a class="series-episode-link" data-episode-number="2" href="/dramas/demo/season-1/episode-2/">2</a>
        "#;
        assert!(parse_series_episodes(html, "https://site.test/dramas/demo/season-1/episode-1/").is_empty());
    }

    #[test]
    fn catalog_card_keeps_episode_count_note() {
        let html = r#"
          <a href="https://site.test/dramas/demo/">
            <img src="/p/1.jpg" alt="海报">
            <p class="drama-card-title">示例短剧</p>
            <span>更新至5集</span>
          </a>
        "#;
        let cards = parse_cards(html, "https://site.test/dramas/");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].title.as_deref(), Some("示例短剧"));
        assert_eq!(cards[0].note.as_deref(), Some("更新至5集"));
    }

    #[test]
    fn official_playback_url_replaces_bare_playlist_and_keeps_site_cookies() {
        let html = r#"
          <section id="player" data-video="ef200f18-d930-4d22-b482-49bb325d60a3" data-price="0"></section>
          <script type="application/ld+json">{"contentUrl":"https://site.test/media/bare/master.m3u8"}</script>
        "#;
        let post = Arc::new(ScriptedJsonPost::new(vec![
            JsonReply {
                status: 200,
                body: "{}".into(),
                set_cookies: vec!["eden_account=guest; Path=/; Secure; HttpOnly".into()],
            },
            JsonReply {
                status: 200,
                body: r#"{"url":"https://site.test/media/ef200f18/ver/master.m3u8","expires_at":"soon"}"#.into(),
                set_cookies: vec![
                    "eden_play_ef200f18=tok; Path=/media/ef200f18/; Max-Age=900; Secure; HttpOnly".into(),
                ],
            },
        ]));
        let runner = Arc::new(FakeRunner::new(vec![FakeOut::Dump(html.into())]));
        let covers = unique_dir("playback-cookies");
        let provider = provider(runner, covers.clone()).with_json_post(post.clone());
        let opened = provider.open(&online_item("https://site.test/dramas/demo/season-1/episode-1/")).expect("应拿到播放接口返回的地址");
        assert_eq!(opened.location, "https://site.test/media/ef200f18/ver/master.m3u8");
        assert!(opened.location.contains("bare").eq(&false));
        let cookie = opened.headers.iter().find(|(k, _)| k == "Cookie").map(|(_, v)| v.as_str());
        assert!(cookie.unwrap_or("").contains("eden_account=guest"), "账户 cookie 要交给播放器");
        assert!(cookie.unwrap_or("").contains("eden_play_ef200f18=tok"), "播放 cookie 要交给播放器");
        let calls = post.calls();
        assert!(calls.iter().any(|url| url.ends_with("/api/account/bootstrap")));
        assert!(calls.iter().any(|url| url.contains("/api/playback/ef200f18-d930-4d22-b482-49bb325d60a3")));
        assert!(covers.join("site-cookies").join("site.test.txt").is_file());
    }

    #[test]
    fn locked_playback_response_does_not_fall_back_to_the_bare_url() {
        let html = r#"<section id="player" data-video="aaaaaaaa-1111-2222-3333-444444444444" data-paid="true"></section>
          <script>{"contentUrl":"https://site.test/media/paid/master.m3u8"}</script>"#;
        let post = Arc::new(ScriptedJsonPost::new(vec![
            JsonReply { status: 200, body: "{}".into(), set_cookies: vec!["eden_account=guest; Path=/".into()] },
            JsonReply { status: 402, body: r#"{"error":"这一集未解锁"}"#.into(), set_cookies: vec![] },
        ]));
        let runner = Arc::new(FakeRunner::new(vec![FakeOut::Dump(html.into())]));
        let provider = provider(runner, unique_dir("playback-locked")).with_json_post(post);
        let err = provider.open(&online_item("https://site.test/watch/paid")).expect_err("付费集不能播放");
        assert!(err.reason().contains("未解锁"), "{}", err.reason());
    }

    #[test]
    fn page_without_player_id_still_uses_the_direct_media_url() {
        let html = r#"<script>const source = 'https://cdn.test/show/master.m3u8';</script>"#;
        let runner = Arc::new(FakeRunner::new(vec![FakeOut::Dump(html.into())]));
        let post = Arc::new(ScriptedJsonPost::new(vec![]));
        let provider = provider(runner, unique_dir("direct-still")).with_json_post(post.clone());
        let opened = provider.open(&online_item("https://site.test/watch/1")).expect("直链站点仍可播");
        assert_eq!(opened.location, "https://cdn.test/show/master.m3u8");
        assert!(post.calls().is_empty());
    }

    #[test]
    fn relative_watch_video_src_becomes_absolute() {
        let html = r#"<video src="/s/1.mp4?q=high"></video>"#;
        assert_eq!(
            relative_media_url(html, "https://site.test/watch/1").as_deref(),
            Some("https://site.test/s/1.mp4?q=high")
        );
    }

    #[test]
    fn discover_reports_error_when_both_paths_fail() {
        // 两条路径都拿不到东西：结构化枚举解析失败、页面也没落盘
        let runner = Arc::new(FakeRunner::new(vec![
            FakeOut::Text("no json here at all".into()),
            FakeOut::Text("".into()),
        ]));
        let provider = provider(runner, unique_dir("both-fail"));
        let sink = CollectSink::new();

        let err = provider
            .discover(&online_source("https://site.test/list"), &sink)
            .expect_err("两条路径都失败时必须报错");

        assert!(
            err.reason().contains("未能获取列表页内容"),
            "错误应说明列表页没抓到，实际为：{}",
            err.reason()
        );
    }

    #[test]
    fn open_returns_local_cache_path_and_starts_a_download_without_any_foreground_call() {
        let detail = "https://site.test/movie";
        // 目录先建出来，好让测试能算出期望的缓存路径
        let streams = unique_dir("open-streams");
        let runner = Arc::new(FakeRunner::never_called());
        let downloads = Arc::new(DownloadRegistry::new());
        let provider = provider_with(
            runner.clone(),
            unique_dir("open-covers"),
            streams.clone(),
            Arc::clone(&downloads),
        );

        let ref_ = provider.open(&online_item(detail)).expect("起下载应成功");

        let expected = streams.join(stream_file_name(detail));
        assert_eq!(
            ref_.location,
            expected.to_string_lossy(),
            "open 必须返回本地缓存文件路径（不是远端直链）"
        );
        assert!(ref_.headers.is_empty(), "读本地文件不需要防盗链请求头");
        assert_eq!(
            runner.calls().len(),
            1,
            "找不到直链时只探测一次详情页，然后改为后台下载"
        );

        let spawns = runner.spawns();
        assert_eq!(spawns.len(), 1, "文件不存在时应恰好起一个分离下载");
        let args = &spawns[0];
        for flag in ["--impersonate", "--no-part", "--continue"] {
            assert!(args.iter().any(|a| a == flag), "下载参数缺少 {flag}：{args:?}");
        }
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--impersonate" && w[1] == "chrome"),
            "必须带 --impersonate chrome，否则目标站点 403：{args:?}"
        );
        assert!(
            args.windows(2)
                .any(|w| w[0] == "-o" && w[1] == expected.to_string_lossy()),
            "下载目标必须是缓存文件：{args:?}"
        );
        assert_eq!(args.last().map(String::as_str), Some(detail), "末位是详情页地址");

        assert_eq!(
            downloads.state(&expected),
            DownloadState::Running,
            "下载应已登记为运行中"
        );
    }

    #[test]
    fn open_reuses_a_running_download_instead_of_starting_a_second_one() {
        let detail = "https://site.test/movie";
        let runner = Arc::new(FakeRunner::never_called());
        let provider = provider(runner.clone(), unique_dir("reuse-running"));

        provider.open(&online_item(detail)).expect("首次起下载");
        provider.open(&online_item(detail)).expect("再次打开同一影片");

        assert_eq!(runner.spawns().len(), 1, "同一条目重复点播放不得重复起下载");

        // 下载完成后再次打开：仍复用同一份缓存文件，不得重新下载
        runner.knob(0).finish();
        provider.open(&online_item(detail)).expect("下载完成后再次打开");
        assert_eq!(runner.spawns().len(), 1, "已完成的缓存文件必须复用");
    }

    #[test]
    fn open_reuses_a_completed_cache_file_and_probe_stays_offline() {
        let detail = "https://site.test/movie";
        let streams = unique_dir("reuse-cache");
        let cached = streams.join(stream_file_name(detail));
        std::fs::write(&cached, b"mp4").expect("造一个已下载好的缓存文件");

        let runner = Arc::new(FakeRunner::never_called());
        let provider = provider_with(
            runner.clone(),
            unique_dir("reuse-cache-covers"),
            streams,
            Arc::new(DownloadRegistry::new()),
        );

        let ref_ = provider.open(&online_item(detail)).expect("复用缓存应成功");
        assert_eq!(ref_.location, cached.to_string_lossy());
        assert!(runner.spawns().is_empty(), "缓存已完整时不得再起下载");

        let facts = provider.probe(&ref_).expect("probe 不得报错");
        assert_eq!(facts.duration_ms, None, "在线源 probe 零开销，时长由播放内核读出");
        assert!(runner.calls().is_empty(), "probe 也不得联网");
    }

    #[test]
    fn open_restarts_the_download_after_a_failure() {
        let detail = "https://site.test/movie";
        let streams = unique_dir("retry");
        let runner = Arc::new(FakeRunner::never_called());
        let downloads = Arc::new(DownloadRegistry::new());
        let provider = provider_with(
            runner.clone(),
            unique_dir("retry-covers"),
            streams.clone(),
            Arc::clone(&downloads),
        );

        provider.open(&online_item(detail)).expect("首次起下载");
        runner.knob(0).fail("ERROR: 站点不可达");
        let expected = streams.join(stream_file_name(detail));
        assert_eq!(
            downloads.state(&expected),
            DownloadState::Failed("ERROR: 站点不可达".into()),
            "失败态应可被组合根读到（供错误卡显示）"
        );

        // 用户点「重试」：再次 open 必须重新起下载（`--continue` 会接着已下部分）
        provider.open(&online_item(detail)).expect("重试起下载");
        assert_eq!(runner.spawns().len(), 2, "失败后重试应真的再起一次");
        assert_eq!(downloads.state(&expected), DownloadState::Running);
    }

    #[test]
    fn stop_all_terminates_running_downloads() {
        let detail = "https://site.test/movie";
        let streams = unique_dir("stop-all");
        let runner = Arc::new(FakeRunner::never_called());
        let downloads = Arc::new(DownloadRegistry::new());
        let provider = provider_with(
            runner.clone(),
            unique_dir("stop-all-covers"),
            streams.clone(),
            Arc::clone(&downloads),
        );

        provider.open(&online_item(detail)).expect("起下载");
        let expected = streams.join(stream_file_name(detail));
        assert_eq!(downloads.state(&expected), DownloadState::Running);

        downloads.stop_all();

        assert!(runner.knob(0).killed(), "关闭播放后必须杀掉下载子进程（不得留孤儿）");
        assert_eq!(
            downloads.state(&expected),
            DownloadState::Unknown,
            "收尾后登记表应被清空"
        );
    }

    #[test]
    fn open_reports_rather_than_swallows_a_missing_ytdlp() {
        let runner = Arc::new(FakeRunner::never_called().failing_spawn());
        let provider = provider(runner.clone(), unique_dir("no-ytdlp"));

        let err = provider
            .open(&online_item("https://site.test/movie"))
            .expect_err("起下载失败必须报错，而不是给一个播不了的空引用");

        assert!(
            err.reason().contains("yt-dlp"),
            "错误应说明 yt-dlp 不可用，实际为：{}",
            err.reason()
        );
    }

    #[test]
    fn listing_parse_captures_the_card_cover_art() {
        let cards = parse_cards(LISTING_HTML, "https://site.test/search?genre=x");
        let covers: Vec<Option<&str>> = cards.iter().map(|c| c.cover.as_deref()).collect();
        assert_eq!(
            covers,
            vec![
                Some("https://cdn.test/image/cover/408297.jpg?secure=abc"),
                Some("https://cdn.test/image/cover/408310.jpg"),
            ],
            "封面必须取自卡片 <img src>，且是异站 CDN 直链（不做同站过滤）"
        );
    }

    #[test]
    fn fetch_covers_downloads_each_card_cover_and_skips_ones_already_on_disk() {
        let covers = unique_dir("fetch-covers");
        let listing = "https://site.test/search?genre=x";
        let runner = Arc::new(FakeRunner::new(vec![
            FakeOut::Dump(LISTING_HTML.into()),
            FakeOut::Image(JPEG_BYTES.to_vec()),
            FakeOut::Image(JPEG_BYTES.to_vec()),
        ]));
        let provider = provider(runner.clone(), covers.clone());

        assert_eq!(provider.fetch_covers(listing), 2, "两张站内卡片封面都应下载");
        for detail in ["https://site.test/watch?v=408297", "https://site.test/watch?v=408310"] {
            assert!(
                covers.join(cover_file_name(detail)).is_file(),
                "封面应落到 discover 阶段登记的同一文件名：{detail}"
            );
        }

        // 再抓一遍：封面文件已在，除列表页外不得再下任何封面
        runner
            .outputs
            .lock()
            .expect("锁不可中毒")
            .push_back(FakeOut::Dump(LISTING_HTML.into()));
        assert_eq!(provider.fetch_covers(listing), 0, "封面已存在时不得重复下载");
        let image_calls = runner
            .calls()
            .iter()
            .filter(|(_, args)| args.iter().any(|a| a == "-o"))
            .count();
        assert_eq!(image_calls, 2, "两轮合计只应下载过两张封面");
    }

    #[test]
    fn fetch_cover_image_writes_a_jpeg_to_the_registered_file_name() {
        let covers = unique_dir("cover-image");
        let url = "https://cdn.test/image/cover/408297.jpg?secure=abc";
        let target = covers.join("online-abcd.jpg");
        let runner = Arc::new(FakeRunner::new(vec![FakeOut::Image(JPEG_BYTES.to_vec())]));
        let provider = provider(runner.clone(), covers.clone());

        assert!(provider.fetch_cover_image(url, "online-abcd.jpg"), "落盘的 JPEG 应被接受");
        assert_eq!(
            std::fs::read(&target).expect("封面文件应存在"),
            JPEG_BYTES.to_vec(),
            "-o 指定的文件必须原样落盘（不额外补扩展名）"
        );

        let calls = runner.calls();
        assert_eq!(calls.len(), 1, "一张封面只应调一次 yt-dlp");
        let args = &calls[0].1;
        assert!(
            args.windows(2).any(|w| w[0] == "--impersonate" && w[1] == "chrome"),
            "直链图片下载同样要指纹伪装，否则站点 CDN 403：{args:?}"
        );
        assert!(
            args.windows(2).any(|w| w[0] == "-o" && w[1] == target.to_string_lossy()),
            "-o 必须是登记的文件路径：{args:?}"
        );
        assert_eq!(args.last().map(String::as_str), Some(url), "末位是封面直链");
    }

    #[test]
    fn fetch_cover_image_rejects_and_removes_a_non_jpeg_payload() {
        let covers = unique_dir("cover-bad");
        // 令牌过期 / 被挡时 CDN 会返回 HTML 错误页：那种「文件」不是封面，必须删掉
        let runner = Arc::new(FakeRunner::new(vec![FakeOut::Image(b"<html>403</html>".to_vec())]));
        let provider = provider(runner, covers.clone());

        assert!(
            !provider.fetch_cover_image("https://cdn.test/x.jpg", "online-bad.jpg"),
            "非 JPEG 的内容不得算作封面"
        );
        assert!(
            !covers.join("online-bad.jpg").exists(),
            "非 JPEG 的半成品必须被删除，避免界面出现破图"
        );
    }

    /// 真实详情页的结构（按勘察结论合成，不联网）。
    const DETAIL_HTML: &str = r#"
      <html><head>
      <meta property="og:video:duration" content="1257">
      <meta property="og:description" content="簡介：少女 &amp; 汽水 &lt;第2話&gt; &quot;特別版&quot;">
      <meta property="og:image" content="https://cdn.test/image/thumbnail/408309h.jpg?secure=xyz">
      </head><body>
      <h3 id="shareBtn-title" class="video-details-wrapper" style="margin:0">少女&nbsp;彈珠汽水 [ABC-123] [Queen Bee]</h3>
      <div class="video-details-wrapper hidden-sm hidden-md hidden-lg hidden-xl" style="margin:0">觀看次數：105.9萬次&nbsp;&nbsp;2026-10-16</div>
      <a id="video-artist-name" style="color:#fff" href="https://site.test/search?query=Queen Bee&amp;genre=x">Queen Bee</a>
      <a href="https://site.test/search?genre=x">裏番</a>
      <a href="https://site.test/search?genre=y">裏番</a>
      <a href="https://site.test/search?genre=z">3D</a>
      <div class="video-buttons-wrapper">
      <a href="https://site.test/search?genre=w">4D</a>
      </div>
      <div class="single-video-tag" style="display:inline"><a href="/search?tags%5B%5D=NTR&amp;genre=x">NTR&nbsp;<span style="color:#aaa">(1)</span></a></div>
      <div class="single-video-tag" style="display:inline"><a href="/search?tags%5B%5D=NTR&amp;genre=x">NTR&nbsp;<span style="color:#aaa">(2)</span></a></div>
      <div class="single-video-tag" style="display:inline"><a href="/search?tags%5B%5D=%E7%B4%94%E6%84%9B&amp;genre=x">純愛&nbsp;<span style="color:#aaa">(1)</span></a></div>
      <span id="tab-comments-count">60</span>
      </body></html>
    "#;

    #[test]
    fn parse_detail_reads_all_site_fields_from_the_real_page_shape() {
        let detail = parse_detail(DETAIL_HTML, "https://site.test/watch?v=408309");

        assert_eq!(
            detail.title, "少女 彈珠汽水 [ABC-123] [Queen Bee]",
            "标题应取自 shareBtn-title 并解实体、去空白"
        );
        assert_eq!(
            detail.overview.as_deref(),
            Some("簡介：少女 & 汽水 <第2話> \"特別版\""),
            "简介应取自 og:description 并解实体"
        );
        assert_eq!(detail.duration_ms, Some(1_257_000), "时长应按秒 × 1000");
        assert_eq!(detail.release_date.as_deref(), Some("2026-10-16"), "只取日期");
        assert_eq!(detail.author.as_deref(), Some("Queen Bee"));
        assert_eq!(
            detail.categories,
            vec!["裏番".to_owned(), "3D".to_owned(), "4D".to_owned()],
            "类别应取 genre 链接文本并去重、排除 query= 的作者链接"
        );
        assert_eq!(
            detail.tags,
            vec!["NTR".to_owned(), "純愛".to_owned()],
            "标签应截到 <span> 前并去重"
        );
        assert_eq!(detail.external_code.as_deref(), Some("ABC-123"));
        assert_eq!(
            detail.frame_url.as_deref(),
            Some("https://cdn.test/image/thumbnail/408309h.jpg?secure=xyz")
        );
        assert!(detail.comments.is_empty(), "parse_detail 不负责评论");
    }

    #[test]
    fn parse_detail_reads_series_and_related_works_from_the_playlist_block() {
        const PLAYLIST_HTML: &str = r#"
          <h3 id="shareBtn-title">作品 [X-1]</h3>
          <div id="playlist-top-block" class="video-playlist-top">
            <h4>
              <span>清單</span>
              <a href="https://site.test/playlist?list=755441&amp;sort=latest">系列 &amp; 名稱</a>
            </h4>
            <a href="https://site.test/user/367325">魔人</a>
            <span>2 部影片</span>
          </div>
          <div id="playlist-scroll" class="playlist-scroll-node">
            <div class="playlist-hover-wrap" data-href="https://site.test/watch?v=407596">
              <a href="https://site.test/watch?v=407596">
                <img src="a.jpg"><div class="duration">15:46</div>
              </a>
              <h4 class="video-title"><a href="https://site.test/watch?v=407596">第一話</a></h4>
            </div>
            <div class="playlist-hover-wrap clickable-row" data-href="https://site.test/watch?v=404987">
              <a href="https://site.test/watch?v=404987">
                <img src="b.jpg"><div class="duration">16:00</div>
              </a>
              <h4 class="video-title"><a href="https://site.test/watch?v=404987">第二話</a></h4>
            </div>
          </div>
          <a id="playlist-footer" href="https://site.test/playlist?list=755441">查看全部</a>
        "#;

        let detail = parse_detail(PLAYLIST_HTML, "https://site.test/watch?v=407596");

        assert_eq!(detail.series.as_deref(), Some("系列 & 名稱"));
        assert_eq!(
            detail.series_url.as_deref(),
            Some("https://site.test/playlist?list=755441&sort=latest"),
            "清单地址应解实体"
        );
        assert_eq!(detail.related.len(), 1, "当前条目自身不得出现在关联里");
        assert_eq!(detail.related[0].title, "第二話", "标题不能取缩略图锚点的时长文本");
        assert_eq!(detail.related[0].url, "https://site.test/watch?v=404987");
    }

    #[test]
    fn extract_media_url_prefers_hls_and_decodes_entities() {
        // 站点把片源写在脚本变量里，generic 提取器拿不到；这里必须能直接捞出地址
        let html = r#"<video playsinline controls></video>
<script>const source = 'https://cdn.example/a/master.m3u8?x=1&amp;y=2';</script>"#;
        assert_eq!(
            extract_media_url(html).as_deref(),
            Some("https://cdn.example/a/master.m3u8?x=1&y=2"),
            "应提取脚本里的 HLS 地址，并把 &amp; 解码成 &"
        );
    }

    #[test]
    fn extract_media_url_falls_back_to_direct_mp4() {
        let html = r#"<link rel="preload" as="video" href="https://cdn.example/b/720.mp4?t=9" />"#;
        assert_eq!(
            extract_media_url(html).as_deref(),
            Some("https://cdn.example/b/720.mp4?t=9"),
            "没有 m3u8 时应退回 mp4 直链"
        );
    }

    #[test]
    fn decode_entities_handles_named_and_numeric_references() {
        assert_eq!(
            decode_entities("A&amp;B&nbsp;&lt;x&gt;&quot;&#39;&#x4e2d;&#20320;"),
            "A&B <x>\"'中你",
            "具名实体、十进制与十六进制引用都应解码"
        );
    }

    #[test]
    fn find_date_takes_the_first_yyyy_mm_dd() {
        assert_eq!(
            find_date("觀看次數：105.9萬次  2026-10-16 18:20"),
            Some("2026-10-16".to_owned())
        );
        assert_eq!(find_date("沒有日期"), None);
    }

    #[test]
    fn parse_comments_skips_the_form_block_and_reads_two_comments() {
        // 表单块在 comment-start 之前；第三条只有时间没有正文，必须被跳过
        const COMMENTS_HTML: &str = r#"
          <div class="comment-form"><a href="/login">登入以發表評論</a><textarea></textarea></div>
          <div class="report-btn-wrapper" data-reportable-id="1001">
            <div class="comment-index-text"><a href="/user/1">Alice&nbsp;&nbsp;<span style="color: darkgray;">2026-10-17 12:00</span></a></div>
            <div class="comment-index-text">第一行&nbsp;內容 &lt;測試&gt;</div>
          </div>
          <div class="report-btn-wrapper" data-reportable-id="1002">
            <div class="comment-index-text"><a href="/user/2">Bob&nbsp;&nbsp;<span style="color: darkgray;">2026-10-18 09:30</span></a></div>
            <div class="comment-index-text">第二行<br>換行</div>
          </div>
          <div class="report-btn-wrapper" data-reportable-id="1003">
            <div class="comment-index-text"><span style="color: darkgray;">2026-10-19 10:00</span></div>
          </div>
        "#;

        let comments = parse_comments(COMMENTS_HTML);
        assert_eq!(comments.len(), 2, "表单块与无正文块都不得计入评论");
        assert_eq!(comments[0].author.as_deref(), Some("Alice"));
        assert_eq!(comments[0].content, "第一行 內容 <測試>");
        assert_eq!(comments[0].posted_at.as_deref(), Some("2026-10-17 12:00"));
        assert_eq!(comments[0].likes, 0);
        assert_eq!(comments[0].score, None);
        assert_eq!(comments[1].author.as_deref(), Some("Bob"));
        assert_eq!(comments[1].content, "第二行換行");
        assert_eq!(comments[1].posted_at.as_deref(), Some("2026-10-18 09:30"));
    }

    #[test]
    fn fetch_image_bytes_reads_a_jpeg_and_rejects_other_payloads() {
        let covers = unique_dir("image-bytes");
        let runner = Arc::new(FakeRunner::new(vec![
            FakeOut::Image(JPEG_BYTES.to_vec()),
            FakeOut::Image(b"<html>403</html>".to_vec()),
        ]));
        let provider = provider(runner, covers);

        let bytes = provider
            .fetch_image_bytes("https://cdn.test/image/thumbnail/1h.jpg")
            .expect("落盘的 JPEG 应被接受");
        assert_eq!(bytes, JPEG_BYTES.to_vec());

        assert!(
            provider
                .fetch_image_bytes("https://cdn.test/image/thumbnail/2h.jpg")
                .is_err(),
            "非 JPEG 内容（如 403 错误页）必须返回错误"
        );
    }
}
