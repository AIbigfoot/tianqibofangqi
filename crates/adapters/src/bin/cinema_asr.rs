//! 本地实时字幕子进程（`cinema-asr`）：真实 GPU 语音识别 + 语境感知 LLM 双语翻译。
//!
//! 推理链路：
//! 1. 接收主进程 stdin 喂入的 16kHz 单声道 16-bit PCM 二进制帧（`subtitle_proto`）；
//! 2. 自适应能量 VAD 切句（含 200ms 前置缓冲与 12s 最长句强切，防长独白卡住不出字）；
//! 3. 调用本地 GPU 推理引擎（彻底移除旧版 `"[识别结果]"` 占位符）：
//!    - 优先热启动常驻 `whisper-server.exe`（模型常驻 RTX 显存，单句延迟 <150ms）；
//!    - 其次调用 `whisper-cli.exe` / `main.exe`（Vulkan/CUDA 加速）或用户指定的 `CINEMA_ASR_SERVER_URL`；
//!    - 支持 `sensevoice` 后端调用 `sherpa-onnx-offline.exe`；
//! 4. 识别成句后发射 `CueEvent::Final`，若开启翻译且配置了 LLM（经子进程环境变量传入），
//!    携带影片词典（标题/演员/标签）与前 3 句滑动上下文实时翻译并发射 `CueEvent::Translated`。
//! 5. 保留 `--backend scripted` 供离线契约测试确定性回归。

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child as ProcChild, Command, Stdio};
use std::time::{Duration, Instant};

use cinema_adapters::llm::{translate_subtitle_line, LlmConfig};
use cinema_adapters::subtitle_proto::{encode_record, read_cmd, Cmd};
use cinema_domain::model::{CueEvent, QualityLevel, SubtitleCue};
use serde_json::Value;

/// 采样率（固定 16kHz 单声道 s16le）。
const SAMPLE_RATE: usize = 16_000;
/// VAD 判定窗口：1600 样本 = 100ms。
const VAD_WINDOW: usize = 1600;
/// 静音切句阈值：连续 5 个静音窗（500ms）收句。
const VAD_SILENT_WINDOWS: usize = 5;
/// 前置缓冲窗口数（200ms），避免吃掉句首辅音。
const PRE_ROLL_WINDOWS: usize = 2;
/// 单句最短有效语音（300ms），过滤按键/咳嗽噪声。
const MIN_SENTENCE_MS: i64 = 300;
/// 单句最长语音（12s），超过后强制切分立刻出字。
const MAX_SENTENCE_MS: i64 = 12_000;
/// 能量阈值（RMS，s16 范围 0..32768）。
const VAD_RMS: f64 = 420.0;
/// 脚本模式每句占用的时间窗（毫秒）。
const SEGMENT_MS: i64 = 1500;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut worker = Worker::new(&args);
    let mut stdin = io::stdin().lock();

    while let Ok(Some(cmd)) = read_cmd(&mut stdin) {
        if !worker.handle(cmd) {
            break;
        }
    }
    worker.flush_if_needed();
}

enum AsrEngine {
    Scripted,
    /// 常驻 `whisper-server.exe`（模型热驻显存，毫秒级 HTTP 推理）。
    WhisperServer {
        url: String,
        proc: Option<ProcChild>,
    },
    /// 单次调用 `whisper-cli.exe` / `main.exe`。
    WhisperCli {
        bin: PathBuf,
        model: PathBuf,
    },
    /// `sherpa-onnx-offline.exe`（SenseVoiceSmall ONNX）。
    SenseVoiceCli {
        bin: PathBuf,
        model_dir: PathBuf,
    },
    /// 未安装模型或推理内核。
    Unavailable,
}

impl Drop for AsrEngine {
    fn drop(&mut self) {
        if let AsrEngine::WhisperServer { proc: Some(child), .. } = self {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct Worker {
    backend: String,
    origin_lang: Option<String>,
    target_lang: Option<String>,
    translate: bool,
    paused: bool,
    failed: bool,
    clock_ms: i64,
    // 脚本后端状态
    script: Vec<(String, String)>,
    script_idx: usize,
    // 真实 VAD 与语音片段缓冲
    pcm_queue: Vec<i16>,
    pre_roll: VecDeque<Vec<i16>>,
    sentence_pcm: Vec<i16>,
    sentence_start_ms: i64,
    sentence_ms: i64,
    silent_windows: usize,
    // 推理引擎与语境翻译
    engine: AsrEngine,
    llm: Option<LlmConfig>,
    glossary: String,
    recent_context: VecDeque<(String, String)>,
    seg_seq: u64,
}

impl Worker {
    fn new(args: &[String]) -> Self {
        let backend = arg_value(args, "--backend").unwrap_or_else(|| "whisper".into());
        let origin_lang = arg_value(args, "--origin").filter(|s| !s.is_empty() && s != "auto");
        let target_lang = arg_value(args, "--target")
            .filter(|s| !s.is_empty())
            .or_else(|| Some("zh".to_owned()));
        let translate = arg_value(args, "--translate").as_deref() == Some("yes");
        let script = parse_script(arg_value(args, "--script").as_deref());

        let llm = read_llm_from_env();
        let glossary = std::env::var("CINEMA_ASR_GLOSSARY").unwrap_or_default();

        let mut worker = Self {
            backend: backend.clone(),
            origin_lang,
            target_lang,
            translate,
            paused: false,
            failed: false,
            clock_ms: 0,
            script,
            script_idx: 0,
            pcm_queue: Vec::new(),
            pre_roll: VecDeque::with_capacity(PRE_ROLL_WINDOWS + 1),
            sentence_pcm: Vec::new(),
            sentence_start_ms: 0,
            sentence_ms: 0,
            silent_windows: 0,
            engine: if backend == "scripted" {
                AsrEngine::Scripted
            } else {
                AsrEngine::Unavailable
            },
            llm,
            glossary,
            recent_context: VecDeque::with_capacity(4),
            seg_seq: 0,
        };

        if backend != "scripted" {
            worker.init_real_engine(args);
        }
        worker
    }

    fn init_real_engine(&mut self, args: &[String]) {
        // 优先支持用户显式配置的本地 Whisper/Faster-Whisper HTTP 服务
        if let Ok(url) = std::env::var("CINEMA_ASR_SERVER_URL") {
            let trimmed = url.trim().to_owned();
            if !trimmed.is_empty() {
                self.engine = AsrEngine::WhisperServer {
                    url: trimmed,
                    proc: None,
                };
                emit(&CueEvent::Quality {
                    level: QualityLevel::Ok,
                });
                return;
            }
        }

        let model_raw = arg_value(args, "--model")
            .or_else(|| std::env::var("CINEMA_ASR_MODEL").ok())
            .filter(|s| !s.trim().is_empty());
        let Some(model_str) = model_raw else {
            self.fail("未配置本地识别模型，请在「AI 大脑 → GPU 实时字幕」中一键下载模型");
            return;
        };
        let model_path = PathBuf::from(&model_str);
        if !model_path.exists() {
            self.fail(&format!("本地识别模型不可用：{model_str}"));
            return;
        }

        let engine_dir = arg_value(args, "--engine-dir")
            .or_else(|| std::env::var("CINEMA_ASR_ENGINE_DIR").ok())
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);

        if self.backend == "sensevoice" {
            if let Some(bin) = find_binary(engine_dir.as_deref(), &["sherpa-onnx-offline.exe", "sherpa-onnx-offline"]) {
                self.engine = AsrEngine::SenseVoiceCli {
                    bin,
                    model_dir: model_path,
                };
                emit(&CueEvent::Quality {
                    level: QualityLevel::Ok,
                });
                return;
            }
            self.fail("未找到 sherpa-onnx-offline 推理内核，请安装 SenseVoice 运行时或切换 Whisper 后端");
            return;
        }

        // Whisper 后端：优先尝试常驻 whisper-server（模型热驻 GPU 显存，单句延迟最低）
        if let Some(server_bin) = find_binary(engine_dir.as_deref(), &["whisper-server.exe", "whisper-server"]) {
            if let Some(server) = spawn_whisper_server(&server_bin, &model_path, self.origin_lang.as_deref()) {
                self.engine = server;
                emit(&CueEvent::Quality {
                    level: QualityLevel::Ok,
                });
                return;
            }
        }

        // 兜底：单次调用 whisper-cli.exe / main.exe
        if let Some(cli_bin) = find_binary(
            engine_dir.as_deref(),
            &["whisper-cli.exe", "whisper-cli", "main.exe"],
        ) {
            self.engine = AsrEngine::WhisperCli {
                bin: cli_bin,
                model: model_path,
            };
            emit(&CueEvent::Quality {
                level: QualityLevel::Ok,
            });
            return;
        }

        self.fail("已找到语音模型，但尚未安装 Whisper GPU 推理内核（whisper-server.exe / whisper-cli.exe），请在「AI 大脑」中一键下载");
    }

    fn handle(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Stop => return false,
            Cmd::Pause => self.paused = true,
            Cmd::Resume => self.paused = false,
            Cmd::Seek(pos) => self.seek(pos),
            Cmd::Audio(pcm) => self.feed(&pcm),
        }
        true
    }

    fn fail(&mut self, reason: &str) {
        self.failed = true;
        emit(&CueEvent::Failed {
            reason: reason.to_owned(),
        });
    }

    fn feed(&mut self, pcm: &[i16]) {
        if self.paused || self.failed {
            return;
        }
        if matches!(self.engine, AsrEngine::Scripted) {
            self.emit_scripted();
        } else {
            self.feed_vad(pcm);
        }
    }

    fn seek(&mut self, position_ms: i64) {
        self.pcm_queue.clear();
        self.pre_roll.clear();
        self.sentence_pcm.clear();
        self.silent_windows = 0;
        self.sentence_ms = 0;
        self.clock_ms = position_ms;
    }

    fn flush_if_needed(&mut self) {
        if !self.failed && self.sentence_ms >= MIN_SENTENCE_MS {
            self.close_sentence();
        }
    }

    fn cue(&self, start_ms: i64, end_ms: i64, text: String, lang: Option<String>) -> SubtitleCue {
        SubtitleCue {
            start_ms,
            end_ms,
            text,
            lang,
        }
    }

    /// 脚本化后端（离线契约测试用）。
    fn emit_scripted(&mut self) {
        let (origin, translation) = self.script[self.script_idx % self.script.len()].clone();
        self.script_idx += 1;
        let start = self.clock_ms;
        let end = start + SEGMENT_MS;
        self.clock_ms = end;

        emit(&CueEvent::Final {
            cue: self.cue(start, end, origin, self.origin_lang.clone()),
        });
        if self.translate {
            emit(&CueEvent::Translated {
                cue: self.cue(start, end, translation, self.target_lang.clone()),
            });
        }
    }

    /// 真实音频流能量 VAD 分段（含前置缓冲 + 最长句保护）。
    fn feed_vad(&mut self, pcm: &[i16]) {
        self.pcm_queue.extend_from_slice(pcm);
        while self.pcm_queue.len() >= VAD_WINDOW {
            let window: Vec<i16> = self.pcm_queue.drain(..VAD_WINDOW).collect();
            let rms = (window
                .iter()
                .map(|s| (*s as f64) * (*s as f64))
                .sum::<f64>()
                / window.len() as f64)
                .sqrt();
            let voiced = rms >= VAD_RMS;
            let win_ms = (VAD_WINDOW as i64 * 1000) / (SAMPLE_RATE as i64);

            if voiced {
                if self.sentence_ms == 0 {
                    let pre_ms = (self.pre_roll.len() as i64) * win_ms;
                    self.sentence_start_ms = (self.clock_ms - pre_ms).max(0);
                    for prev in self.pre_roll.drain(..) {
                        self.sentence_pcm.extend_from_slice(&prev);
                    }
                }
                self.sentence_pcm.extend_from_slice(&window);
                self.sentence_ms += win_ms;
                self.silent_windows = 0;

                if self.sentence_ms >= MAX_SENTENCE_MS {
                    self.close_sentence();
                }
            } else if self.sentence_ms > 0 {
                self.sentence_pcm.extend_from_slice(&window);
                self.silent_windows += 1;
                if self.silent_windows >= VAD_SILENT_WINDOWS {
                    self.close_sentence();
                }
            } else {
                if self.pre_roll.len() >= PRE_ROLL_WINDOWS {
                    self.pre_roll.pop_front();
                }
                self.pre_roll.push_back(window);
            }
            self.clock_ms += win_ms;
        }
    }

    /// 将当前语音片段送入真实 GPU ASR 推理，并按需触发语境 LLM 实时翻译。
    fn close_sentence(&mut self) {
        let start = self.sentence_start_ms;
        let end = start + self.sentence_ms.max(MIN_SENTENCE_MS);
        let dur_ms = self.sentence_ms;
        let pcm = std::mem::take(&mut self.sentence_pcm);
        self.sentence_ms = 0;
        self.silent_windows = 0;

        if dur_ms < MIN_SENTENCE_MS || pcm.len() < SAMPLE_RATE / 4 {
            return;
        }

        self.seg_seq += 1;
        let wav_bytes = encode_wav_pcm16(&pcm, SAMPLE_RATE as u32);
        let recognized = match self.transcribe_wav(&wav_bytes) {
            Ok(text) => clean_asr_text(&text),
            Err(err) => {
                eprintln!("[cinema-asr] 片段推理失败：{err}");
                emit(&CueEvent::Quality {
                    level: QualityLevel::Degraded,
                });
                return;
            }
        };

        if recognized.is_empty() {
            return;
        }

        emit(&CueEvent::Final {
            cue: self.cue(start, end, recognized.clone(), self.origin_lang.clone()),
        });

        if self.translate {
            let translated = self.translate_with_context(&recognized);
            if let Some(zh) = translated {
                if self.recent_context.len() >= 3 {
                    self.recent_context.pop_front();
                }
                self.recent_context.push_back((recognized, zh.clone()));
                emit(&CueEvent::Translated {
                    cue: self.cue(start, end, zh, self.target_lang.clone()),
                });
            }
        }
    }

    fn transcribe_wav(&self, wav_bytes: &[u8]) -> Result<String, String> {
        match &self.engine {
            AsrEngine::WhisperServer { url, .. } => {
                post_wav_to_whisper_server(url, wav_bytes, self.origin_lang.as_deref())
            }
            AsrEngine::WhisperCli { bin, model } => {
                run_whisper_cli(bin, model, wav_bytes, self.origin_lang.as_deref(), self.seg_seq)
            }
            AsrEngine::SenseVoiceCli { bin, model_dir } => {
                run_sensevoice_cli(bin, model_dir, wav_bytes, self.seg_seq)
            }
            AsrEngine::Scripted | AsrEngine::Unavailable => Err("识别引擎未就绪".into()),
        }
    }

    fn translate_with_context(&self, text: &str) -> Option<String> {
        let llm = self.llm.as_ref()?;
        if !llm.ready() {
            return None;
        }
        let target = self.target_lang.as_deref().unwrap_or("zh");
        let ctx: Vec<(String, String)> = self.recent_context.iter().cloned().collect();
        translate_subtitle_line(llm, text, target, &self.glossary, &ctx)
    }
}

fn spawn_whisper_server(
    bin: &Path,
    model: &Path,
    lang: Option<&str>,
) -> Option<AsrEngine> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    drop(listener);

    let mut cmd = Command::new(bin);
    cmd.arg("-m")
        .arg(model)
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string());
    if let Some(l) = lang {
        cmd.arg("-l").arg(l);
    } else {
        cmd.arg("-l").arg("auto");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut proc = cmd.spawn().ok()?;
    let health_url = format!("http://127.0.0.1:{port}/");
    let infer_url = format!("http://127.0.0.1:{port}/inference");
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(500))
        .build();

    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(Some(_)) = proc.try_wait() {
            return None;
        }
        if agent.get(&health_url).call().is_ok() {
            return Some(AsrEngine::WhisperServer {
                url: infer_url,
                proc: Some(proc),
            });
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    let _ = proc.kill();
    let _ = proc.wait();
    None
}

fn post_wav_to_whisper_server(
    url: &str,
    wav_bytes: &[u8],
    lang: Option<&str>,
) -> Result<String, String> {
    let boundary = "----CinemaAsrBoundary9f3a2c";
    let mut body: Vec<u8> = Vec::with_capacity(wav_bytes.len() + 512);
    let push_field = |buf: &mut Vec<u8>, name: &str, val: &str| {
        buf.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n"
            )
            .as_bytes(),
        );
    };
    push_field(&mut body, "response_format", "json");
    push_field(&mut body, "temperature", "0.0");
    if let Some(l) = lang {
        push_field(&mut body, "language", l);
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"seg.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(25))
        .build();
    let resp = agent
        .post(url)
        .set(
            "Content-Type",
            &format!("multipart/form-data; boundary={boundary}"),
        )
        .send_bytes(&body)
        .map_err(|e| format!("Whisper 服务请求失败：{e}"))?;

    let mut raw = String::new();
    resp.into_reader()
        .take(512 * 1024)
        .read_to_string(&mut raw)
        .map_err(|e| format!("读取 Whisper 响应失败：{e}"))?;

    if let Ok(json) = serde_json::from_str::<Value>(&raw) {
        if let Some(text) = json.get("text").and_then(Value::as_str) {
            return Ok(text.to_owned());
        }
    }
    Ok(raw)
}

fn run_whisper_cli(
    bin: &Path,
    model: &Path,
    wav_bytes: &[u8],
    lang: Option<&str>,
    seq: u64,
) -> Result<String, String> {
    let tmp = std::env::temp_dir().join(format!("cinema-asr-{}-{seq}.wav", std::process::id()));
    std::fs::write(&tmp, wav_bytes).map_err(|e| format!("写入临时音频失败：{e}"))?;

    let mut cmd = Command::new(bin);
    cmd.arg("-m")
        .arg(model)
        .arg("-f")
        .arg(&tmp)
        .arg("-nt")
        .arg("-np");
    if let Some(l) = lang {
        cmd.arg("-l").arg(l);
    } else {
        cmd.arg("-l").arg("auto");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output();
    let _ = std::fs::remove_file(&tmp);

    let output = output.map_err(|e| format!("执行 whisper-cli 失败：{e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("whisper-cli 退出异常：{}", stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn run_sensevoice_cli(
    bin: &Path,
    model_dir: &Path,
    wav_bytes: &[u8],
    seq: u64,
) -> Result<String, String> {
    let tmp = std::env::temp_dir().join(format!("cinema-sv-{}-{seq}.wav", std::process::id()));
    std::fs::write(&tmp, wav_bytes).map_err(|e| format!("写入临时音频失败：{e}"))?;

    let model_file = if model_dir.is_file() {
        model_dir.to_path_buf()
    } else {
        let int8 = model_dir.join("model.int8.onnx");
        if int8.is_file() {
            int8
        } else {
            model_dir.join("model.onnx")
        }
    };
    let tokens_file = model_file
        .parent()
        .unwrap_or(model_dir)
        .join("tokens.txt");

    let mut cmd = Command::new(bin);
    cmd.arg(format!("--sense-voice-model={}", model_file.display()))
        .arg(format!("--tokens={}", tokens_file.display()))
        .arg("--sense-voice-use-itn=1")
        .arg(&tmp);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output();
    let _ = std::fs::remove_file(&tmp);

    let output = output.map_err(|e| format!("执行 sherpa-onnx 失败：{e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // sherpa-onnx-offline 会在日志末尾输出 JSON 行 {"text": "..."}
    for line in combined.lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                if let Some(t) = val.get("text").and_then(Value::as_str) {
                    return Ok(t.to_owned());
                }
            }
        }
    }
    Ok(String::new())
}

fn find_binary(engine_dir: Option<&Path>, names: &[&str]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = engine_dir {
        dirs.push(d.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for p in std::env::split_paths(&path_var) {
            dirs.push(p);
        }
    }
    for dir in dirs {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn read_llm_from_env() -> Option<LlmConfig> {
    let base_url = std::env::var("CINEMA_ASR_LLM_BASE").ok()?;
    let api_key = std::env::var("CINEMA_ASR_LLM_KEY").ok()?;
    let model = std::env::var("CINEMA_ASR_LLM_MODEL").ok()?;
    let cfg = LlmConfig {
        base_url,
        api_key,
        model,
    };
    cfg.ready().then_some(cfg)
}

/// 编码 16kHz 单声道 16-bit PCM 为标准 WAV 字节流。
fn encode_wav_pcm16(pcm: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let riff_len = 36 + data_len;
    let byte_rate = sample_rate * 2;
    let mut buf = Vec::with_capacity(44 + data_len as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_len.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&1u16.to_le_bytes()); // Mono
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_len.to_le_bytes());
    for &sample in pcm {
        buf.extend_from_slice(&sample.to_le_bytes());
    }
    buf
}

/// 清理 Whisper / SenseVoice 常见的静音幻觉标签（如 `[BLANK_AUDIO]`、`(music)`）。
fn clean_asr_text(raw: &str) -> String {
    let cleaned = raw
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.eq_ignore_ascii_case("[BLANK_AUDIO]")
                && !line.eq_ignore_ascii_case("(music)")
                && !line.eq_ignore_ascii_case("[MUSIC]")
                && !line.starts_with("whisper_")
        })
        .collect::<Vec<_>>()
        .join(" ");
    cleaned.trim().to_owned()
}

fn emit(ev: &CueEvent) {
    let line = encode_record(ev);
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn parse_script(raw: Option<&str>) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if let Some(text) = raw {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed.split_once('|') {
                Some((a, b)) => rows.push((a.trim().to_owned(), b.trim().to_owned())),
                None => rows.push((trimmed.to_owned(), trimmed.to_owned())),
            }
        }
    }
    if rows.is_empty() {
        rows.push(("Hello world".to_owned(), "你好，世界".to_owned()));
        rows.push(("Let us begin".to_owned(), "我们开始吧".to_owned()));
    }
    rows
}
