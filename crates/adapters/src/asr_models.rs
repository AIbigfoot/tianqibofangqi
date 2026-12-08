//! 端侧 GPU 实时字幕模型与推理内核管理器 + 双语 `.srt` / `.ass` 字幕导出器。
//!
//! 为 Windows（含 RTX Vulkan/CUDA GPU）提供开箱即用的模型目录、国内镜像自动回退下载、
//! 进度回调与标准字幕文件导出。

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use cinema_domain::error::{PortError, Result};
use cinema_domain::model::SubtitleCue;

/// 预置可下载组件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    /// GGML Whisper 语音模型文件（`.bin`）。
    Model,
    /// Whisper.cpp Windows x64 GPU 推理内核压缩包（含 `whisper-server.exe` / `whisper-cli.exe`）。
    Runtime,
}

/// 一条模型或推理内核清单项。
#[derive(Debug, Clone)]
pub struct AsrArtifactSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: ArtifactKind,
    pub file_name: &'static str,
    pub size_mb: u32,
    pub recommended: bool,
    pub description: &'static str,
    pub urls: &'static [&'static str],
}

/// 内置模型与 GPU 内核目录（优先国内可达镜像 + 官方源双冗余）。
pub const ASR_CATALOG: &[AsrArtifactSpec] = &[
    AsrArtifactSpec {
        id: "ggml-base",
        name: "Whisper Base（极速轻量 · 148 MB）",
        kind: ArtifactKind::Model,
        file_name: "ggml-base.bin",
        size_mb: 148,
        recommended: false,
        description: "低占用快速体验，适合普通 CPU / 轻度英语日语听写。",
        urls: &[
            "https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main/ggml-base.bin",
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin",
        ],
    },
    AsrArtifactSpec {
        id: "ggml-small",
        name: "Whisper Small（日语/英语均衡 · 488 MB）",
        kind: ArtifactKind::Model,
        file_name: "ggml-small.bin",
        size_mb: 488,
        recommended: false,
        description: "准确度与速度极佳平衡，覆盖 99 种语言自动识别。",
        urls: &[
            "https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main/ggml-small.bin",
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin",
        ],
    },
    AsrArtifactSpec {
        id: "ggml-large-v3-turbo-q5",
        name: "Whisper Large-v3-Turbo Q5（RTX GPU 旗舰推荐 · 574 MB）",
        kind: ArtifactKind::Model,
        file_name: "ggml-large-v3-turbo-q5_0.bin",
        size_mb: 574,
        recommended: true,
        description: "RTX 显卡黄金搭档：接近 Large-v3 的日语/外语识别精度，显存占用低且实时延迟 <150ms。",
        urls: &[
            "https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
        ],
    },
    AsrArtifactSpec {
        id: "whisper-cpp-win64-bin",
        name: "Whisper.cpp Windows x64 推理内核（含 server + cli）",
        kind: ArtifactKind::Runtime,
        file_name: "whisper-bin-x64.zip",
        size_mb: 18,
        recommended: true,
        description: "官方预编译 Windows x64 推理引擎（含 whisper-server.exe 热驻显存服务与 whisper-cli.exe）。",
        urls: &[
            "https://github.com/ggml-org/whisper.cpp/releases/latest/download/whisper-bin-x64.zip",
        ],
    },
];

pub fn find_spec(id: &str) -> Option<&'static AsrArtifactSpec> {
    ASR_CATALOG.iter().find(|s| s.id == id)
}

/// 扫描本地模型目录与推理内核目录，判断某组件是否已安装及其磁盘路径。
pub fn installed_path(spec: &AsrArtifactSpec, models_dir: &Path, engine_dir: &Path) -> Option<PathBuf> {
    match spec.kind {
        ArtifactKind::Model => {
            let p = models_dir.join(spec.file_name);
            p.is_file().then_some(p)
        }
        ArtifactKind::Runtime => {
            for bin in ["whisper-server.exe", "whisper-cli.exe", "main.exe"] {
                let p = engine_dir.join(bin);
                if p.is_file() {
                    return Some(p);
                }
            }
            None
        }
    }
}

/// 下载指定模型或推理内核到目标目录（支持系统代理与多镜像回退）。
///
/// `on_progress(downloaded_bytes, total_bytes)` 用于向前端推送实时进度条。
pub fn download_artifact<F>(
    spec: &AsrArtifactSpec,
    models_dir: &Path,
    engine_dir: &Path,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>),
{
    std::fs::create_dir_all(models_dir)
        .map_err(|e| PortError::Backend(format!("创建模型目录失败：{e}")))?;
    std::fs::create_dir_all(engine_dir)
        .map_err(|e| PortError::Backend(format!("创建推理引擎目录失败：{e}")))?;

    let target_file = match spec.kind {
        ArtifactKind::Model => models_dir.join(spec.file_name),
        ArtifactKind::Runtime => engine_dir.join(spec.file_name),
    };
    let tmp_file = target_file.with_extension("part");

    let agent = build_proxy_agent(Duration::from_secs(30));
    let mut last_err = String::new();
    let mut downloaded_ok = false;

    for &url in spec.urls {
        let resp = match agent
            .get(url)
            .set("User-Agent", "AI-Cinema/0.4.0")
            .call()
        {
            Ok(r) => r,
            Err(err) => {
                last_err = format!("{url}: {err}");
                continue;
            }
        };

        let total = resp
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok());
        let mut reader = resp.into_reader();
        let mut out = File::create(&tmp_file)
            .map_err(|e| PortError::Backend(format!("创建临时文件失败：{e}")))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        let mut last_report = 0u64;

        let copy_res: std::io::Result<()> = loop {
            match reader.read(&mut buf) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    if let Err(e) = out.write_all(&buf[..n]) {
                        break Err(e);
                    }
                    done += n as u64;
                    if done - last_report >= 256 * 1024 || total == Some(done) {
                        last_report = done;
                        on_progress(done, total);
                    }
                }
                Err(e) => break Err(e),
            }
        };
        drop(out);

        if let Err(err) = copy_res {
            let _ = std::fs::remove_file(&tmp_file);
            last_err = format!("{url}: {err}");
            continue;
        }
        if done < 64 * 1024 {
            let _ = std::fs::remove_file(&tmp_file);
            last_err = format!("{url}: 下载文件异常过小（{done} 字节）");
            continue;
        }

        let _ = std::fs::remove_file(&target_file);
        std::fs::rename(&tmp_file, &target_file)
            .map_err(|e| PortError::Backend(format!("保存文件失败：{e}")))?;
        on_progress(done, Some(done));
        downloaded_ok = true;
        break;
    }

    if !downloaded_ok {
        return Err(PortError::Backend(format!(
            "下载 {} 失败（{}）",
            spec.name, last_err
        )));
    }

    if spec.kind == ArtifactKind::Runtime {
        extract_zip_to(&target_file, engine_dir)?;
        let _ = std::fs::remove_file(&target_file);
        return installed_path(spec, models_dir, engine_dir).ok_or_else(|| {
            PortError::Backend("压缩包解压完成，但未在其中找到 whisper-server.exe / whisper-cli.exe".into())
        });
    }

    Ok(target_file)
}

fn extract_zip_to(zip_path: &Path, dest_dir: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = format!(
            "Expand-Archive -Path '{}' -DestinationPath '{}' -Force; \
             Get-ChildItem -Path '{}' -Recurse -File | Where-Object {{ $_.Extension -in '.exe','.dll' }} | \
             ForEach-Object {{ Copy-Item $_.FullName -Destination '{}' -Force }}",
            zip_path.display().to_string().replace('\'', "''"),
            dest_dir.display().to_string().replace('\'', "''"),
            dest_dir.display().to_string().replace('\'', "''"),
            dest_dir.display().to_string().replace('\'', "''"),
        );
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| PortError::Backend(format!("解压推理内核失败：{e}")))?;
        if !status.success() {
            return Err(PortError::Backend("解压 Whisper 推理内核压缩包失败".into()));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (zip_path, dest_dir);
        Err(PortError::Unsupported("当前仅支持 Windows 自动解压推理内核".into()))
    }
}

fn build_proxy_agent(timeout: Duration) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new().timeout_connect(timeout);
    if let Some(proxy_url) = crate::websearch::detect_system_proxy() {
        if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build()
}

// ---------------------------------------------------------------------------
// 双语字幕导出（标准 .srt 与 .ass）
// ---------------------------------------------------------------------------

/// 将字幕分句列表格式化为标准 `.srt` 文本（同时间窗原语+译文自动合并为双行）。
pub fn format_srt(cues: &[SubtitleCue]) -> String {
    let grouped = group_bilingual_cues(cues);
    let mut out = String::new();
    for (idx, (start, end, lines)) in grouped.iter().enumerate() {
        out.push_str(&format!(
            "{}\r\n{} --> {}\r\n{}\r\n\r\n",
            idx + 1,
            srt_time(*start),
            srt_time(*end),
            lines.join("\r\n")
        ));
    }
    out
}

/// 将字幕分句列表格式化为精致样式的 `.ass` 双语字幕文件。
pub fn format_ass(cues: &[SubtitleCue], title: &str) -> String {
    let grouped = group_bilingual_cues(cues);
    let safe_title = title.replace(['\r', '\n'], " ");
    let mut out = format!(
        "[Script Info]\r\n\
         Title: {safe_title}\r\n\
         ScriptType: v4.00+\r\n\
         PlayResX: 1920\r\n\
         PlayResY: 1080\r\n\
         WrapStyle: 0\r\n\
         ScaledBorderAndShadow: yes\r\n\r\n\
         [V4+ Styles]\r\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\r\n\
         Style: Default,Microsoft YaHei,54,&H00FFFFFF,&H0000FFFF,&H00141414,&H64000000,-1,0,0,0,100,100,0,0,1,2.5,1,2,40,40,36,1\r\n\r\n\
         [Events]\r\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n"
    );
    for (start, end, lines) in grouped {
        let escaped: Vec<String> = lines
            .into_iter()
            .map(|l| l.replace('\r', "").replace('\n', "\\N"))
            .collect();
        let text = if escaped.len() >= 2 {
            // 中文译文置上（大字），原语置下（略小淡灰），典型影院双语排版
            format!(
                "{}\\N{{\\fs38\\c&H00D8E2F0&}}{}",
                escaped[1], escaped[0]
            )
        } else {
            escaped.join("\\N")
        };
        out.push_str(&format!(
            "Dialogue: 0,{},{},Default,,0,0,0,,{}\r\n",
            ass_time(start),
            ass_time(end),
            text
        ));
    }
    out
}

fn group_bilingual_cues(cues: &[SubtitleCue]) -> Vec<(i64, i64, Vec<String>)> {
    let mut sorted = cues.to_vec();
    sorted.sort_by_key(|c| (c.start_ms, c.end_ms));
    let mut groups: Vec<(i64, i64, Vec<String>)> = Vec::new();
    for cue in sorted {
        let text = cue.text.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(last) = groups.last_mut() {
            if (last.0 - cue.start_ms).abs() <= 150 {
                last.1 = last.1.max(cue.end_ms);
                if !last.2.iter().any(|existing| existing == text) {
                    last.2.push(text.to_owned());
                }
                continue;
            }
        }
        groups.push((
            cue.start_ms.max(0),
            cue.end_ms.max(cue.start_ms + 200),
            vec![text.to_owned()],
        ));
    }
    groups
}

fn srt_time(ms: i64) -> String {
    let total = ms.max(0);
    let h = total / 3_600_000;
    let m = (total % 3_600_000) / 60_000;
    let s = (total % 60_000) / 1000;
    let rem = total % 1000;
    format!("{h:02}:{m:02}:{s:02},{rem:03}")
}

fn ass_time(ms: i64) -> String {
    let total = ms.max(0);
    let h = total / 3_600_000;
    let m = (total % 3_600_000) / 60_000;
    let s = (total % 60_000) / 1000;
    let cs = (total % 1000) / 10;
    format!("{h}:{m:02}:{s:02}.{cs:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_bilingual_srt_and_ass_cleanly() {
        let cues = vec![
            SubtitleCue {
                start_ms: 1200,
                end_ms: 3500,
                text: "おはようございます".into(),
                lang: Some("ja".into()),
            },
            SubtitleCue {
                start_ms: 1200,
                end_ms: 3500,
                text: "早上好".into(),
                lang: Some("zh".into()),
            },
        ];
        let srt = format_srt(&cues);
        assert!(srt.contains("00:00:01,200 --> 00:00:03,500"));
        assert!(srt.contains("おはようございます"));
        assert!(srt.contains("早上好"));

        let ass = format_ass(&cues, "测试影片");
        assert!(ass.contains("[Events]"));
        assert!(ass.contains("Dialogue: 0,0:00:01.20,0:00:03.50,Default"));
        assert!(ass.contains("早上好"));
    }
}
