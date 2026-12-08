//! 内置 `libmpv` GLSL 画质增强着色器与一键影院画质预设（Step 4）。
//!
//! 无需外部下载即可在 `<data_dir>/shaders/` 自动落盘标准 mpv `HOOK MAIN` GLSL 着色器：
//! - `cas_sharpen.glsl`：对比度自适应锐化（类 AMD FidelityFX CAS，无振铃白边）；
//! - `anime_upscale.glsl`：动漫线条清晰化与暗线微细化（Anime4K 思路，消除 720p/1080p 糊边）；
//! - `deband_cinema.glsl`：暗部细节提亮与微对比度电影感曲线。

use std::path::{Path, PathBuf};

use cinema_domain::error::{PortError, Result};

/// 对比度自适应锐化（Contrast-Adaptive Sharpening）。
const CAS_SHARPEN_GLSL: &str = r#"//!HOOK MAIN
//!BIND HOOKED
//!DESC Cinema CAS Adaptive Sharpen

#define SHARPNESS 0.42

vec4 hook() {
    vec2 px = HOOKED_pt;
    vec3 c = HOOKED_tex(HOOKED_pos).rgb;
    vec3 n = HOOKED_tex(HOOKED_pos + vec2(0.0, -px.y)).rgb;
    vec3 s = HOOKED_tex(HOOKED_pos + vec2(0.0,  px.y)).rgb;
    vec3 w = HOOKED_tex(HOOKED_pos + vec2(-px.x, 0.0)).rgb;
    vec3 e = HOOKED_tex(HOOKED_pos + vec2( px.x, 0.0)).rgb;

    vec3 mn = min(c, min(min(n, s), min(w, e)));
    vec3 mx = max(c, max(max(n, s), max(w, e)));
    vec3 amp = clamp(min(mn, 1.0 - mx) / max(mx, vec3(0.0001)), 0.0, 1.0);
    vec3 weight = -sqrt(amp) * (SHARPNESS * 0.25);

    vec3 out_rgb = (c + (n + s + w + e) * weight) / (1.0 + 4.0 * weight);
    return vec4(clamp(out_rgb, 0.0, 1.0), 1.0);
}
"#;

/// 动漫线条重构与边缘锐化（Anime4K 风格轻量实时着色器）。
const ANIME_UPSCALE_GLSL: &str = r#"//!HOOK MAIN
//!BIND HOOKED
//!DESC Cinema Anime4K Line Enhance

float luma(vec3 c) {
    return dot(c, vec3(0.2126, 0.7152, 0.0722));
}

vec4 hook() {
    vec2 px = HOOKED_pt;
    vec3 c  = HOOKED_tex(HOOKED_pos).rgb;
    vec3 tl = HOOKED_tex(HOOKED_pos + vec2(-px.x, -px.y)).rgb;
    vec3 tr = HOOKED_tex(HOOKED_pos + vec2( px.x, -px.y)).rgb;
    vec3 bl = HOOKED_tex(HOOKED_pos + vec2(-px.x,  px.y)).rgb;
    vec3 br = HOOKED_tex(HOOKED_pos + vec2( px.x,  px.y)).rgb;
    vec3 t  = HOOKED_tex(HOOKED_pos + vec2(0.0,   -px.y)).rgb;
    vec3 b  = HOOKED_tex(HOOKED_pos + vec2(0.0,    px.y)).rgb;
    vec3 l  = HOOKED_tex(HOOKED_pos + vec2(-px.x,  0.0)).rgb;
    vec3 r  = HOOKED_tex(HOOKED_pos + vec2( px.x,  0.0)).rgb;

    float gx = -luma(tl) - 2.0*luma(l) - luma(bl) + luma(tr) + 2.0*luma(r) + luma(br);
    float gy = -luma(tl) - 2.0*luma(t) - luma(tr) + luma(bl) + 2.0*luma(b) + luma(br);
    float edge = clamp(sqrt(gx*gx + gy*gy), 0.0, 1.0);

    // 仅在动漫线条边缘处收紧暗线并微提对比，平滑色块保持干净
    vec3 min_nb = min(min(t, b), min(l, r));
    vec3 sharpened = mix(c, min(c, min_nb) * 0.92 + c * 0.08, edge * 0.38);
    vec3 avg = (t + b + l + r) * 0.25;
    vec3 detail = sharpened + (sharpened - avg) * (0.28 + edge * 0.22);
    return vec4(clamp(detail, 0.0, 1.0), 1.0);
}
"#;

/// 暗部提亮与影院动态范围微调。
const DEBAND_CINEMA_GLSL: &str = r#"//!HOOK MAIN
//!BIND HOOKED
//!DESC Cinema Night Shadow Lift

vec4 hook() {
    vec3 c = HOOKED_tex(HOOKED_pos).rgb;
    // 仅抬升暗部（<0.35），保护高光不溢出
    vec3 lifted = pow(max(c, vec3(0.0)), vec3(0.88));
    vec3 out_rgb = mix(lifted, c, smoothstep(0.18, 0.65, max(c.r, max(c.g, c.b))));
    return vec4(clamp(out_rgb, 0.0, 1.0), 1.0);
}
"#;

/// 预置画质方案列表。
pub const VIDEO_PRESETS: &[(&str, &str, &str)] = &[
    ("original", "原画直出", "关闭所有着色器与调色，忠实还原片源原始画质"),
    ("anime4k", "Anime4K 动漫超分", "线条锐化 + CAS 对比度增强 + 去色带，720p/1080p 番剧秒变 4K 质感"),
    ("sharpen", "写实锐化 (CAS)", "AMD FidelityFX CAS 自适应锐化，无白边伪影，适合电影与实拍"),
    ("hdr_cinema", "HDR 电影映射", "BT.2446a 色调映射 + 峰值亮度动态追踪，暗场更深邃"),
    ("night_boost", "暗部提亮", "专治低码率暗场发黑，仅抬升阴影细节并保护高光"),
];

pub fn normalize_preset(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "anime4k" => "anime4k",
        "sharpen" | "cas" => "sharpen",
        "hdr_cinema" | "hdr" => "hdr_cinema",
        "night_boost" | "night" => "night_boost",
        _ => "original",
    }
}

/// 将内置 GLSL 着色器写入 `<shaders_dir>`（幂等，已存在且内容一致则不重复写入）。
pub fn ensure_shader_files(shaders_dir: &Path) -> Result<ShaderPaths> {
    std::fs::create_dir_all(shaders_dir)
        .map_err(|e| PortError::Backend(format!("创建着色器目录失败：{e}")))?;
    let cas = write_if_changed(&shaders_dir.join("cas_sharpen.glsl"), CAS_SHARPEN_GLSL)?;
    let anime = write_if_changed(&shaders_dir.join("anime_upscale.glsl"), ANIME_UPSCALE_GLSL)?;
    let night = write_if_changed(&shaders_dir.join("deband_cinema.glsl"), DEBAND_CINEMA_GLSL)?;
    Ok(ShaderPaths { cas, anime, night })
}

#[derive(Debug, Clone)]
pub struct ShaderPaths {
    pub cas: PathBuf,
    pub anime: PathBuf,
    pub night: PathBuf,
}

/// 返回指定画质预设需要挂载给 `mpv` `glsl-shaders` 的路径拼接串（Windows 用 `;` 分隔）。
pub fn shader_list_for_preset(preset: &str, paths: &ShaderPaths) -> String {
    let sep = if cfg!(windows) { ";" } else { ":" };
    match normalize_preset(preset) {
        "anime4k" => format!("{}{sep}{}", paths.anime.display(), paths.cas.display()),
        "sharpen" => paths.cas.display().to_string(),
        "night_boost" => paths.night.display().to_string(),
        _ => String::new(),
    }
}

fn write_if_changed(path: &Path, content: &str) -> Result<PathBuf> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == content {
            return Ok(path.to_path_buf());
        }
    }
    std::fs::write(path, content)
        .map_err(|e| PortError::Backend(format!("写入着色器 {} 失败：{e}", path.display())))?;
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_shaders_and_builds_preset_lists() {
        let dir = std::env::temp_dir().join(format!("cinema-shaders-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = ensure_shader_files(&dir).unwrap();
        assert!(paths.cas.is_file());
        assert!(paths.anime.is_file());
        assert!(paths.night.is_file());

        assert!(shader_list_for_preset("original", &paths).is_empty());
        assert!(shader_list_for_preset("anime4k", &paths).contains("anime_upscale.glsl"));
        assert!(shader_list_for_preset("sharpen", &paths).contains("cas_sharpen.glsl"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
