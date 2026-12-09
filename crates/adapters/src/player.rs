//! P-04 实现：无渲染的 `NullPlayerCore`（单测 / 契约 / 无内核时的降级），
//! 以及真实的 libmpv 播放核心 [`MpvPlayerCore`]。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use cinema_domain::error::{PortError, Result};
use cinema_domain::model::{PlayableRef, PlayerCmd, PlayerEvent, Progress, TapMode, TrackSelection, Watermark};
use cinema_domain::ports::player::PlayerCore;
use cinema_domain::ports::subtitle::AudioTap;
use cinema_domain::ports::{EmptyEvents, EventSource, EventStream};

use crate::mpv::{apply_common_options, observe_playback_properties, MpvInstance, MpvLib};

/// 空实现：接受一切指令但不产生任何音画与事件。
///
/// 用途：L1/L2 单测、契约测试、以及 libmpv 不可用时的降级实现。
/// 它真实记录了 `set_muted` 状态，便于验收「预览实例常驻静音」。
#[derive(Debug, Default)]
pub struct NullPlayerCore {
    muted: AtomicBool,
}

impl NullPlayerCore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前静音态。契约测试用它验证「预览实例常驻 `set_muted(true)`」。
    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::SeqCst)
    }
}

impl PlayerCore for NullPlayerCore {
    fn load(&self, _ref_: PlayableRef, _start_at: Option<Progress>) -> Result<()> {
        Ok(())
    }

    fn command(&self, _cmd: PlayerCmd) {}

    fn events(&self) -> EventStream<PlayerEvent> {
        Box::new(EmptyEvents::new())
    }

    fn audio_tap(&self, _mode: TapMode) -> Option<Box<dyn AudioTap>> {
        None
    }

    fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::SeqCst);
    }
}

/// libmpv 播放核心：一路实例对应一格画面。
///
/// 关键约定（架构文档 §4 P-04 / §7）：
/// - `render` 为 `None` 时走 headless（`vo=null`），这是单测与无窗口环境的形态；
/// - 预览实例由 L1 创建后立即 `set_muted(true)`，本实现把静音下发到 mpv 的 `mute` 属性；
/// - 「续播」起点通过 `load` 的 `start_at` 传入，落为一次 seek（见 [`PlaybackEvents`]）。
pub struct MpvPlayerCore {
    inst: Arc<MpvInstance>,
    muted: AtomicBool,
    /// 待执行的续播 seek（秒）；由事件流在文件真正开始播放后消费一次。
    pending_seek: Arc<Mutex<Option<f64>>>,
    /// 是否允许抽取音频（架构 §7：预览实例恒为 false）。
    tap_allowed: AtomicBool,
    /// 纯音频抽取实例（惰性创建），与主实例镜像播放状态。
    tap: Mutex<Option<Arc<TapState>>>,
    /// 最近一次 `load` 的位置，供抽取实例事后补加载。
    last_location: Mutex<Option<String>>,
}

static CUSTOM_MPV_CONF: OnceLock<Mutex<String>> = OnceLock::new();

/// 设置全局自定义 `mpv.conf` 文本（下次创建 `MpvPlayerCore` 时生效）。
pub fn set_custom_mpv_conf(raw: String) {
    let lock = CUSTOM_MPV_CONF.get_or_init(|| Mutex::new(String::new()));
    if let Ok(mut guard) = lock.lock() {
        *guard = raw;
    }
}

/// 读取当前内存中的自定义 `mpv.conf` 文本。
pub fn custom_mpv_conf() -> String {
    CUSTOM_MPV_CONF
        .get_or_init(|| Mutex::new(String::new()))
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// 将用户编写的 `mpv.conf` 文本解析为 `(key, value)` 列表。
///
/// 规则：
/// - 跳过空行、`#` 注释行与 `[profile]` 分节头；
/// - 屏蔽 `wid` 等会破坏宿主窗口嵌入的保留选项；
/// - 支持 `key=value`（自动去掉首尾引号）与无等号布尔标志（映射为 `yes`）。
pub fn parse_mpv_conf_lines(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        // 去掉行尾注释（要求 `#` 前有空白，避免误伤颜色值 `#RRGGBB`）
        let clean = match line.find(" #") {
            Some(idx) => line[..idx].trim(),
            None => line,
        };
        if clean.is_empty() {
            continue;
        }
        let (key, val) = match clean.split_once('=') {
            Some((k, v)) => {
                let k = k.trim();
                let v = v.trim();
                let unquoted = if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
                    || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2)
                {
                    &v[1..v.len() - 1]
                } else {
                    v
                };
                (k, unquoted)
            }
            None => (clean, "yes"),
        };
        if key.is_empty() || key.eq_ignore_ascii_case("wid") || key.contains(char::is_whitespace) {
            continue;
        }
        out.push((key.to_owned(), val.to_owned()));
    }
    out
}

fn apply_custom_mpv_options(inst: &MpvInstance, render: Option<i64>) {
    // headless 探测/单测模式不应用用户视觉渲染选项
    if render.is_none() {
        return;
    }
    let raw = custom_mpv_conf();
    if raw.trim().is_empty() {
        return;
    }
    for (k, v) in parse_mpv_conf_lines(&raw) {
        if let Err(err) = inst.set_option(&k, &v) {
            eprintln!("[mpv.conf] 忽略无效选项 {k}={v}：{err}");
        }
    }
}

impl MpvPlayerCore {
    /// 创建一路播放实例。`render` 为目标窗口句柄（mpv `wid`）。
    pub fn new(render: Option<i64>) -> Result<Self> {
        let lib = MpvLib::shared()?;
        let inst = Arc::new(MpvInstance::new(lib)?);
        apply_common_options(&inst, render)?;
        apply_custom_mpv_options(&inst, render);
        inst.initialize()?;
        // 运行时再兜底一次：`config=no` 可能让 `input-conf` 不生效，而 mpv 自带的
        // UP/DOWN 是 seek ±60 秒 —— 正是「上下键变成快进快退」的来源。这里把方向键
        // 直接绑成空操作，键盘统一交给前端处理。
        for key in ["LEFT", "RIGHT", "UP", "DOWN"] {
            let _ = inst.command(&["keybind", key, "ignore"]);
        }
        observe_playback_properties(&inst)?;
        Ok(Self {
            inst,
            muted: AtomicBool::new(false),
            pending_seek: Arc::new(Mutex::new(None)),
            tap_allowed: AtomicBool::new(true),
            tap: Mutex::new(None),
            last_location: Mutex::new(None),
        })
    }

    /// 是否允许抽取音频。预览实例由 L1 置为 false，此时 [`PlayerCore::audio_tap`] 恒为 `None`。
    pub fn set_tap_allowed(&self, allowed: bool) {
        self.tap_allowed.store(allowed, Ordering::SeqCst);
        if !allowed {
            // 释放已创建的抽取实例，避免预览实例悄悄占着解码资源
            if let Ok(mut slot) = self.tap.lock() {
                *slot = None;
            }
        }
    }

    /// 当前静音态（验收「预览实例常驻静音」的可观测落点）。
    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::SeqCst)
    }

    /// 画面的显示宽高比（宽 / 高）；尚未解码出画面时返回 `None`。
    ///
    /// 宿主窗口恒为矩形，mpv 按视频比例居中留黑边；前端据此把字幕放进**画面内**底部，
    /// 而不是窗口底部（否则字幕会落在下方黑边上）。
    pub fn video_aspect(&self) -> Option<f64> {
        if let Some(aspect) = self
            .inst
            .get_string("video-params/aspect")
            .and_then(|raw| raw.parse::<f64>().ok())
            .filter(|aspect| *aspect > 0.0)
        {
            return Some(aspect);
        }
        let width = self.inst.get_string("width")?.parse::<f64>().ok()?;
        let height = self.inst.get_string("height")?.parse::<f64>().ok()?;
        (width > 0.0 && height > 0.0).then_some(width / height)
    }

    /// 热切换内置 GLSL 画质预设（原画 / Anime4K / CAS 锐化 / HDR 电影 / 暗部增强），无需重载视频。
    pub fn apply_video_preset(&self, preset: &str, shaders_dir: &std::path::Path) -> Result<String> {
        let norm = crate::shaders::normalize_preset(preset);
        let paths = crate::shaders::ensure_shader_files(shaders_dir)?;
        let shaders = crate::shaders::shader_list_for_preset(norm, &paths);
        let _ = self.inst.set_string("glsl-shaders", &shaders);
        match norm {
            "anime4k" => {
                let _ = self.inst.set_string("deband", "yes");
                let _ = self.inst.set_string("scale", "ewa_lanczossharp");
                self.set_video_eq(0, 4, 6, 0);
            }
            "sharpen" => {
                let _ = self.inst.set_string("deband", "no");
                let _ = self.inst.set_string("scale", "ewa_lanczossharp");
                self.set_video_eq(0, 2, 0, 0);
            }
            "hdr_cinema" => {
                let _ = self.inst.set_string("tone-mapping", "bt.2446a");
                let _ = self.inst.set_string("hdr-compute-peak", "yes");
                let _ = self.inst.set_string("deband", "yes");
                self.set_video_eq(0, 6, 4, -2);
            }
            "night_boost" => {
                let _ = self.inst.set_string("deband", "yes");
                self.set_video_eq(4, 5, 2, 10);
            }
            _ => {
                let _ = self.inst.set_string("deband", "no");
                let _ = self.inst.set_string("tone-mapping", "auto");
                self.set_video_eq(0, 0, 0, 0);
            }
        }
        Ok(norm.to_owned())
    }

    /// 实时调节亮度 / 对比度 / 饱和度 / 伽马（范围 -50..=50）。
    pub fn set_video_eq(&self, brightness: i32, contrast: i32, saturation: i32, gamma: i32) {
        let _ = self
            .inst
            .set_double("brightness", brightness.clamp(-50, 50) as f64);
        let _ = self
            .inst
            .set_double("contrast", contrast.clamp(-50, 50) as f64);
        let _ = self
            .inst
            .set_double("saturation", saturation.clamp(-50, 50) as f64);
        let _ = self.inst.set_double("gamma", gamma.clamp(-50, 50) as f64);
    }

    /// 实时设置画面旋转（0 / 90 / 180 / 270）与水平镜像翻转。
    pub fn set_video_geometry(&self, rotate: i32, hflip: bool) {
        let deg = match rotate.rem_euclid(360) {
            90 => "90",
            180 => "180",
            270 => "270",
            _ => "0",
        };
        let _ = self.inst.set_string("video-rotate", deg);
        let _ = self.inst.set_string("vf", if hflip { "hflip" } else { "" });
    }

    /// 设置或清除 A-B 片段循环（毫秒）。
    pub fn set_ab_loop(&self, a_ms: Option<i64>, b_ms: Option<i64>) {
        match a_ms {
            Some(ms) => {
                let _ = self
                    .inst
                    .set_string("ab-loop-a", &format!("{:.3}", ms.max(0) as f64 / 1000.0));
            }
            None => {
                let _ = self.inst.set_string("ab-loop-a", "no");
            }
        }
        match b_ms {
            Some(ms) => {
                let _ = self
                    .inst
                    .set_string("ab-loop-b", &format!("{:.3}", ms.max(0) as f64 / 1000.0));
            }
            None => {
                let _ = self.inst.set_string("ab-loop-b", "no");
            }
        }
    }

    /// 将当前播放画面高清无损截图保存至目标路径。
    pub fn screenshot_to_file(&self, dest: &std::path::Path) -> Result<()> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| PortError::Backend(format!("创建截图目录失败：{e}")))?;
        }
        let path_str = dest.to_string_lossy();
        self.inst
            .command(&["screenshot-to-file", &path_str, "video"])
    }

    /// 实时调节 mpv 内嵌/外挂字幕外观（字号倍率 0.5–2.0、垂直位置 60–100）。
    pub fn set_subtitle_style(&self, scale: f64, pos_pct: i64) {
        let clamped_scale = scale.clamp(0.5, 2.0);
        let clamped_pos = pos_pct.clamp(60, 100);
        let _ = self.inst.set_double("sub-scale", clamped_scale);
        let _ = self.inst.set_string("sub-pos", &clamped_pos.to_string());
    }

    /// 字幕句级跳转（nPlayer 精听复读：`-1` 上一句 / `1` 下一句）。
    pub fn step_subtitle(&self, dir: i32) {
        let arg = if dir < 0 { "-1" } else { "1" };
        let _ = self.inst.command(&["sub-seek", arg]);
    }

    /// 读取当前正在播放的音轨与字幕轨语言标签（供按目录自动记忆偏好使用）。
    pub fn active_track_langs(&self) -> (Option<String>, Option<String>) {
        let alang = self
            .inst
            .get_string("current-tracks/audio/lang")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let slang = self
            .inst
            .get_string("current-tracks/sub/lang")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        (alang, slang)
    }

    /// 按目录偏好下发首选音轨与字幕语言标签（Frame Player 风格：按语言匹配而非脆弱轨道号）。
    pub fn apply_preferred_langs(&self, audio_lang: Option<&str>, sub_lang: Option<&str>) {
        if let Some(a) = audio_lang.filter(|s| !s.trim().is_empty()) {
            let _ = self.inst.set_string("alang", a.trim());
        }
        if let Some(s) = sub_lang.filter(|s| !s.trim().is_empty()) {
            let _ = self.inst.set_string("slang", s.trim());
        }
    }

    /// 读取当前媒体文件内嵌章节列表（供进度条章节刻度与自动跳过片头使用）。
    pub fn chapters(&self) -> Vec<(String, i64)> {
        let count = self
            .inst
            .get_double("chapter-list/count")
            .map(|n| n.max(0.0) as usize)
            .unwrap_or(0)
            .min(80);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let title = self
                .inst
                .get_string(&format!("chapter-list/{i}/title"))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("章节 {}", i + 1));
            let time_ms = self
                .inst
                .get_double(&format!("chapter-list/{i}/time"))
                .map(|s| (s.max(0.0) * 1000.0).round() as i64)
                .unwrap_or(0);
            out.push((title, time_ms));
        }
        out
    }

    /// 取当前抽取实例（若已创建），用于镜像播放状态。
    fn tap_instance(&self) -> Option<Arc<MpvInstance>> {
        self.tap
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .and_then(|state| state.inst.as_ref().map(Arc::clone))
            })
    }

    /// 取或惰性创建抽取实例；任一步失败返回 `None`（不 panic）。
    fn ensure_tap(&self) -> Option<Arc<TapState>> {
        let mut guard = self.tap.lock().ok()?;
        if let Some(state) = guard.as_ref() {
            return Some(Arc::clone(state));
        }
        let state = Arc::new(self.create_tap_state()?);
        *guard = Some(Arc::clone(&state));
        Some(state)
    }

    /// 创建只解码音频的 headless 实例，输出 16k 单声道 s16 到临时 PCM 文件。
    fn create_tap_state(&self) -> Option<TapState> {
        let lib = MpvLib::shared().ok()?;
        let inst = MpvInstance::new(lib).ok()?;
        let file = unique_tap_path();

        // 只解码音频、极省 CPU；`ao=pcm` 把样本写进裸 PCM 文件（无 WAV 头）
        for (name, value) in [
            ("config", "no"),
            ("idle", "yes"),
            ("vo", "null"),
            ("vid", "no"),
            ("ao", "pcm"),
            ("ao-pcm-waveheader", "no"),
            ("audio-format", "s16"),
            ("audio-samplerate", "16000"),
            ("audio-channels", "mono"),
        ] {
            inst.set_option(name, value).ok()?;
        }
        inst.set_option("ao-pcm-file", file.to_str()?).ok()?;
        inst.initialize().ok()?;

        // 若主实例已经加载过，抽取实例立即跟上（后续由 load/command 镜像）
        if let Some(location) = self.last_location.lock().ok().and_then(|g| g.clone()) {
            let _ = inst.command(&["loadfile", &location, "replace"]);
        }

        Some(TapState {
            inst: Some(Arc::new(inst)),
            file,
            cursor: Arc::new(AtomicU64::new(0)),
            pending: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// 当前位置（毫秒）；未播放时为 `None`。供组合根落库进度。
    pub fn position_ms(&self) -> Option<i64> {
        self.inst
            .get_double("time-pos")
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(|s| (s * 1000.0).round() as i64)
    }

    /// 当前媒体总时长（毫秒）。
    pub fn duration_ms(&self) -> Option<i64> {
        self.inst
            .get_double("duration")
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| (s * 1000.0).round() as i64)
    }

    /// 当前音量（0–100）；音量属性不可读时返回 `None`。
    pub fn volume(&self) -> Option<f64> {
        self.inst.get_double("volume")
    }

    /// 在画面上短暂显示一行提示。
    ///
    /// 用 mpv 自带的 OSD 而不是页面层：原生画面窗口压在 WebView 之上，
    /// HTML 的任何提示都会被影片画面盖住。
    pub fn show_osd(&self, text: &str, duration_ms: i64) {
        let _ = self
            .inst
            .command(&["show-text", text, &duration_ms.to_string()]);
    }

    /// 是否已播到结尾（mpv `eof-reached`）。
    ///
    /// 实例以 `keep-open=yes` 创建，因此播完后该属性会稳定保持为真，
    /// 组合根据此自动收起播放页并登记「已看」。
    pub fn at_end(&self) -> bool {
        self.inst.get_flag("eof-reached").unwrap_or(false)
    }
}

impl PlayerCore for MpvPlayerCore {
    fn load(&self, ref_: PlayableRef, start_at: Option<Progress>) -> Result<()> {
        if ref_.headers.is_empty() {
            let _ = self.inst.set_string("http-header-fields", "");
        } else {
            // mpv 期望 "K: V,K2: V2" 形式
            let joined = ref_
                .headers
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(",");
            self.inst.set_string("http-header-fields", &joined)?;
        }

        // 续播起点先记下，等文件真正开始播放再 seek：
        // 紧随 loadfile 的 seek 会被异步加载吞掉，这是 mpv 的已知时序特性。
        *self
            .pending_seek
            .lock()
            .map_err(|_| PortError::Backend("续播位锁不可用".into()))? =
            start_at.map(|p| p.position_ms as f64 / 1000.0);

        // 记下最近一次位置，供音频抽取实例事后补加载 / 镜像
        if let Ok(mut slot) = self.last_location.lock() {
            *slot = Some(ref_.location.clone());
        }

        // replace：每次打开条目都从头开始，绝不复用上一条的播放列表
        let result = self.inst.command(&["loadfile", &ref_.location, "replace"]);
        // 抽取实例与主实例同步加载（这样 pause/seek 才能对得上）
        if let Some(tap) = self.tap_instance() {
            let _ = tap.command(&["loadfile", &ref_.location, "replace"]);
        }
        result
    }

    fn command(&self, cmd: PlayerCmd) {
        let tap = self.tap_instance();
        match cmd {
            PlayerCmd::Play => {
                let _ = self.inst.command(&["set", "pause", "no"]);
                if let Some(tap) = tap {
                    let _ = tap.command(&["set", "pause", "no"]);
                }
            }
            PlayerCmd::Pause => {
                let _ = self.inst.command(&["set", "pause", "yes"]);
                if let Some(tap) = tap {
                    let _ = tap.command(&["set", "pause", "yes"]);
                }
            }
            PlayerCmd::Seek { position_ms } => {
                let secs = (position_ms as f64 / 1000.0).to_string();
                let _ = self.inst.command(&["seek", &secs, "absolute"]);
                if let Some(tap) = tap {
                    let _ = tap.command(&["seek", &secs, "absolute"]);
                }
            }
            PlayerCmd::SetRate(rate) => {
                let _ = self.inst.command(&["set", "speed", &rate.to_string()]);
                if let Some(tap) = tap {
                    let _ = tap.command(&["set", "speed", &rate.to_string()]);
                }
            }
            PlayerCmd::SetVolume(volume) => {
                let _ = self.inst.command(&["set", "volume", &volume.to_string()]);
            }
            PlayerCmd::SelectTrack(TrackSelection::Audio(index)) => {
                let _ = self.inst.set_string("aid", &index.to_string());
            }
            PlayerCmd::SelectTrack(TrackSelection::Subtitle(index)) => {
                let _ = self.inst.set_string("sid", &index.to_string());
            }
            PlayerCmd::SelectTrack(TrackSelection::SubtitleOff) => {
                let _ = self.inst.set_string("sid", "no");
            }
            // 字幕由 L0 统一渲染（PRD FR-05），不交给 mpv 内嵌字幕渲染器
            PlayerCmd::SetSubtitleStyle(_) => {}
            PlayerCmd::SetSubtitleDelay(delay_ms) => {
                let _ = self.inst.set_double("sub-delay", delay_ms as f64 / 1000.0);
            }
        }
    }

    fn events(&self) -> EventStream<PlayerEvent> {
        Box::new(PlaybackEvents {
            inst: Arc::clone(&self.inst),
            pending_seek: Arc::clone(&self.pending_seek),
        })
    }

    fn audio_tap(&self, mode: TapMode) -> Option<Box<dyn AudioTap>> {
        // 关闭态零开销；预览实例（tap 被禁止）恒为 None
        if mode == TapMode::Off || !self.tap_allowed.load(Ordering::SeqCst) {
            return None;
        }
        // libmpv 不可用时不 panic，返回 None 让上层降级
        let state = self.ensure_tap()?;
        Some(Box::new(MpvPcmTap {
            file: state.file.clone(),
            reader: Mutex::new(None),
            cursor: Arc::clone(&state.cursor),
            pending: Arc::clone(&state.pending),
            _state: state,
        }))
    }

    fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::SeqCst);
        let _ = self.inst.set_flag("mute", muted);
        // 预览实例不参与音频焦点，所以只需静音，不需要降低音量曲线
    }
}

/// 把 mpv 事件流接到端口事件流上，并兑现延迟的续播 seek。
struct PlaybackEvents {
    inst: Arc<MpvInstance>,
    pending_seek: Arc<Mutex<Option<f64>>>,
}

impl EventSource<PlayerEvent> for PlaybackEvents {
    fn try_next(&self) -> Option<PlayerEvent> {
        let event = self.inst.poll_event()?;

        // 收到第一条事件说明文件已经开始播放，此时 seek 才会被 mpv 接受
        let pending = self
            .pending_seek
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(secs) = pending {
            let secs = secs.to_string();
            let _ = self.inst.command(&["seek", &secs, "absolute"]);
        }

        Some(event)
    }
}

// ---------------------------------------------------------------------------
// 音频抽取（P-04 `audio_tap`）
// ---------------------------------------------------------------------------

/// 抽取实例的临时文件名唯一化计数器。
static TAP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_tap_path() -> PathBuf {
    let n = TAP_FILE_COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("cinema-tap-{}-{n}.pcm", std::process::id()))
}

/// 抽取实例的共享状态：实例、PCM 文件、读取游标与遗留的奇数尾字节。
struct TapState {
    inst: Option<Arc<MpvInstance>>,
    file: PathBuf,
    cursor: Arc<AtomicU64>,
    pending: Arc<Mutex<Vec<u8>>>,
}

impl Drop for TapState {
    fn drop(&mut self) {
        // Windows 上必须先销毁 mpv 实例释放 PCM 文件句柄，才能成功删除临时文件
        if let Some(inst) = self.inst.take() {
            let _ = inst.command(&["stop"]);
            drop(inst);
        }
        let _ = std::fs::remove_file(&self.file);
    }
}

/// 从 `ao=pcm` 写出的裸 PCM 文件读取新样本。
///
/// 说明：真实 libmpv 抽取路径依赖 `ao=pcm` / `ao-pcm-file` 选项与实际解码，
/// 在本开发沙箱（无 GUI、无真实媒体文件）**无法实机验证**，需人工确认。
struct MpvPcmTap {
    file: PathBuf,
    /// 复用的持久文件句柄，避免每次轮询重复 `File::open`。
    reader: Mutex<Option<File>>,
    /// 已读取的字节偏移。
    cursor: Arc<AtomicU64>,
    /// 上次遗留的奇数尾字节（最多 1 字节），凑够 2 字节才算一个样本。
    pending: Arc<Mutex<Vec<u8>>>,
    /// 保持抽取状态存活，最后一份释放时触发 `TapState::drop` 清理临时文件。
    _state: Arc<TapState>,
}

impl AudioTap for MpvPcmTap {
    fn read_pcm(&self, out: &mut [i16]) -> Result<usize> {
        let cursor = self.cursor.load(Ordering::SeqCst);
        let file_len = std::fs::metadata(&self.file).map(|m| m.len()).unwrap_or(0);
        if file_len <= cursor {
            return Ok(0);
        }

        let want = (out.len() * 2) as u64;
        let read_len = (file_len - cursor).min(want) as usize;

        let mut raw = vec![0u8; read_len];
        {
            let mut guard = self
                .reader
                .lock()
                .map_err(|_| PortError::Backend("音频抽取文件句柄锁不可用".into()))?;
            if guard.is_none() {
                *guard = Some(
                    File::open(&self.file)
                        .map_err(|e| PortError::Backend(format!("打开音频抽取文件失败：{e}")))?,
                );
            }
            let file = guard.as_mut().unwrap();
            file.seek(SeekFrom::Start(cursor))
                .map_err(|e| PortError::Backend(format!("定位音频抽取游标失败：{e}")))?;
            file.read_exact(&mut raw)
                .map_err(|e| PortError::Backend(format!("读取音频抽取数据失败：{e}")))?;
        }
        self.cursor.store(cursor + read_len as u64, Ordering::SeqCst);

        let mut pending = self
            .pending
            .lock()
            .map_err(|_| PortError::Backend("音频抽取尾字节锁不可用".into()))?;
        let mut bytes = Vec::with_capacity(pending.len() + raw.len());
        bytes.extend_from_slice(&pending);
        bytes.extend_from_slice(&raw);
        pending.clear();

        let samples = bytes.len() / 2;
        for i in 0..samples {
            out[i] = i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]);
        }
        // 奇数尾字节保留到下次，避免样本错位
        if bytes.len() % 2 == 1 {
            pending.push(bytes[bytes.len() - 1]);
        }
        Ok(samples)
    }

    fn watermark(&self) -> Watermark {
        let cursor = self.cursor.load(Ordering::SeqCst);
        let file_len = std::fs::metadata(&self.file).map(|m| m.len()).unwrap_or(0);
        let unread = file_len.saturating_sub(cursor);
        if unread > 128 * 1024 {
            Watermark::Critical
        } else if unread > 32 * 1024 {
            Watermark::High
        } else {
            Watermark::Ok
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_mpv_conf_lines;

    #[test]
    fn parses_custom_mpv_conf_safely() {
        let raw = r#"
            # HDR 影院映射
            vo=gpu-next
            tone-mapping = "bt.2446a"
            sub-color='#FFE082' # 暖色字幕
            [high-quality]
            wid=12345
            deband
        "#;
        let parsed = parse_mpv_conf_lines(raw);
        assert_eq!(
            parsed,
            vec![
                ("vo".to_string(), "gpu-next".to_string()),
                ("tone-mapping".to_string(), "bt.2446a".to_string()),
                ("sub-color".to_string(), "#FFE082".to_string()),
                ("deband".to_string(), "yes".to_string()),
            ]
        );
    }
}
