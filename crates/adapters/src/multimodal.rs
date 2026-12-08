//! 多模态 AI 向量检索与时间轴高能曲线引擎（Step 6 · v1.0.0）。
//!
//! 1. **语义向量（Text Semantic Embedding）**：
//!    - 零依赖、毫秒级本地 128 维语义特征哈希向量（CJK 二元组 + 拉丁/番号词元 + 演员/分类/厂商加权 + 年代/时长特征），
//!      可瞬间为万级片库建索引并支持「找风格类似这部片」的余弦相似度检索；
//!    - 同时可选升级到外部 OpenAI 兼容 `/v1/embeddings` 或 Ollama `/api/embeddings` 接口。
//! 2. **视觉特征向量（Visual Perceptual Embedding / 以图搜片）**：
//!    - 纯 Rust `image` 解码，提取 64 维 L2 归一化视觉指纹（16 维 HSV 色相分布 + 16 维亮度/饱和度分布 + 32 维 4×4 空间结构与边缘梯度），
//!      对全部海报与截图建立视觉库，支持「上传任意截图/海报 → 秒找最相似影片」。
//! 3. **时间轴高能曲线（High-Energy Timeline Curve）**：
//!    - 基于进度条雪碧图（WebP Sprite）逐格帧间视觉变化 + 饱和度/对比度活跃度 + 用户书签权重，
//!      生成 48 桶平滑高能曲线与 `peak_ms` 最高能瞬间，用于播放条上方悬浮曲线与一键空降高能片段。

use std::path::Path;
use std::time::Duration;

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};

pub const LOCAL_TEXT_DIM: usize = 128;
pub const LOCAL_VISUAL_DIM: usize = 64;
pub const ENERGY_BUCKETS: usize = 48;

/// 参与语义向量编码的影片摘要输入。
#[derive(Debug, Clone)]
pub struct SemanticItemInput<'a> {
    pub title: &'a str,
    pub original_title: Option<&'a str>,
    pub external_code: Option<&'a str>,
    pub overview: Option<&'a str>,
    pub year: Option<i32>,
    pub duration_ms: Option<i64>,
    /// `(dimension_id, tag_name)`，例如 `("actor", "...")`, `("category", "...")`
    pub tags: Vec<(&'a str, &'a str)>,
}

/// 相似度检索命中项。
#[derive(Debug, Clone)]
pub struct SimilarityHit {
    pub item_id: String,
    pub score: f32,
}

/// L2 归一化向量（零向量保持不变）。
pub fn l2_normalize(v: &mut [f32]) {
    let norm_sq: f32 = v.iter().map(|&x| x * x).sum();
    if norm_sq > 1e-12 {
        let inv = norm_sq.sqrt().recip();
        for x in v.iter_mut() {
            *x *= inv;
        }
    }
}

/// 余弦相似度（若两者均已 L2 归一化，等价于点积；这里仍做维度对齐安全检查）。
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = (na * nb).sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0)
    }
}

/// 在已建库向量集中检索余弦相似度最高的 Top-K 条目。
pub fn find_top_similar(
    query: &[f32],
    corpus: &[(String, Vec<f32>)],
    exclude_id: Option<&str>,
    top_k: usize,
) -> Vec<SimilarityHit> {
    let mut scored: Vec<SimilarityHit> = corpus
        .iter()
        .filter(|(id, vec)| {
            exclude_id.map(|ex| ex != id.as_str()).unwrap_or(true) && vec.len() == query.len()
        })
        .map(|(id, vec)| SimilarityHit {
            item_id: id.clone(),
            score: cosine_similarity(query, vec),
        })
        .filter(|h| h.score > 0.05)
        .collect();
    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    scored.truncate(top_k.max(1));
    scored
}

// ---------------------------------------------------------------------------
// 1. 语义向量编码（本地极速 + 可选外部 Embeddings API）
// ---------------------------------------------------------------------------

fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn add_hashed_feature(vec: &mut [f32], feature: &str, weight: f32) {
    if feature.is_empty() || vec.is_empty() {
        return;
    }
    let h = fnv1a_hash(feature.as_bytes());
    let idx = (h as usize) % vec.len();
    let sign = if ((h >> 63) & 1) == 0 { 1.0 } else { -1.0 };
    vec[idx] += sign * weight;
}

fn feed_text_tokens(vec: &mut [f32], text: &str, weight: f32) {
    let lower = text.to_lowercase();
    // 1) 英文/数字词元
    let mut latin = String::new();
    let mut cjk_chars: Vec<char> = Vec::new();
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            latin.push(ch);
            if !cjk_chars.is_empty() {
                feed_cjk(vec, &cjk_chars, weight);
                cjk_chars.clear();
            }
        } else {
            if latin.len() >= 2 {
                add_hashed_feature(vec, &format!("w:{latin}"), weight);
            }
            latin.clear();
            if is_cjk_or_kana(ch) {
                cjk_chars.push(ch);
            } else if !cjk_chars.is_empty() {
                feed_cjk(vec, &cjk_chars, weight);
                cjk_chars.clear();
            }
        }
    }
    if latin.len() >= 2 {
        add_hashed_feature(vec, &format!("w:{latin}"), weight);
    }
    if !cjk_chars.is_empty() {
        feed_cjk(vec, &cjk_chars, weight);
    }
}

fn feed_cjk(vec: &mut [f32], chars: &[char], weight: f32) {
    if chars.len() == 1 {
        add_hashed_feature(vec, &format!("c1:{}", chars[0]), weight * 0.6);
        return;
    }
    for win in chars.windows(2) {
        let mut s = String::with_capacity(8);
        s.push_str("c2:");
        s.push(win[0]);
        s.push(win[1]);
        add_hashed_feature(vec, &s, weight);
    }
}

fn is_cjk_or_kana(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

/// 生成本地 128 维语义向量（零网络、零外部依赖，适合全库离线极速相似推荐）。
pub fn compute_local_text_embedding(input: &SemanticItemInput<'_>) -> Vec<f32> {
    let mut v = vec![0.0f32; LOCAL_TEXT_DIM];

    feed_text_tokens(&mut v, input.title, 1.4);
    if let Some(ot) = input.original_title {
        feed_text_tokens(&mut v, ot, 1.0);
    }
    if let Some(code) = input.external_code {
        // 番号前缀（如 SSIS / IPX）代表同一厂牌风格，赋予显著权重
        let prefix: String = code
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect::<String>()
            .to_lowercase();
        if prefix.len() >= 2 {
            add_hashed_feature(&mut v, &format!("code_prefix:{prefix}"), 2.2);
        }
    }
    if let Some(ov) = input.overview {
        let snippet: String = ov.chars().take(240).collect();
        feed_text_tokens(&mut v, &snippet, 0.7);
    }
    for (dim, name) in &input.tags {
        let w = match *dim {
            "actor" => 2.6,
            "series" => 2.8,
            "category" | "genre" => 2.2,
            "maker" | "studio" => 2.0,
            "director" => 1.8,
            _ => 1.2,
        };
        let norm = name.trim().to_lowercase();
        add_hashed_feature(&mut v, &format!("tag:{dim}:{norm}"), w);
        feed_text_tokens(&mut v, &norm, w * 0.45);
    }
    if let Some(y) = input.year {
        if (1950..=2035).contains(&y) {
            let bucket = (y / 3) * 3;
            add_hashed_feature(&mut v, &format!("era:{bucket}"), 0.8);
        }
    }
    if let Some(ms) = input.duration_ms {
        let mins = ms / 60_000;
        let dur_bucket = match mins {
            0..=15 => "short",
            16..=45 => "mid",
            46..=110 => "feature",
            _ => "long",
        };
        add_hashed_feature(&mut v, &format!("dur:{dur_bucket}"), 0.6);
    }

    l2_normalize(&mut v);
    v
}

/// 可选：调用 OpenAI 兼容 `/embeddings` 接口获取高维神经向量。
pub fn fetch_remote_text_embedding(
    base_url: &str,
    api_key: &str,
    model: &str,
    text: &str,
) -> Result<Vec<f32>, String> {
    let endpoint = format!("{}/embeddings", base_url.trim_end_matches('/'));
    let payload = serde_json::json!({
        "model": model,
        "input": text,
    });
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .build();
    let mut req = agent
        .post(&endpoint)
        .set("Content-Type", "application/json");
    if !api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", api_key.trim()));
    }
    let resp = req
        .send_string(&payload.to_string())
        .map_err(|e| format!("Embeddings 请求失败：{e}"))?;
    let body = resp
        .into_string()
        .map_err(|e| format!("读取 Embeddings 响应失败：{e}"))?;
    let val: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("解析 Embeddings JSON 失败：{e}"))?;
    let arr = val
        .get("data")
        .and_then(|d| d.get(0))
        .and_then(|o| o.get("embedding"))
        .and_then(|e| e.as_array())
        .or_else(|| val.get("embedding").and_then(|e| e.as_array()))
        .ok_or_else(|| "Embeddings 响应缺少 embedding 数组".to_string())?;
    let mut vec: Vec<f32> = arr
        .iter()
        .filter_map(|n| n.as_f64().map(|f| f as f32))
        .collect();
    if vec.is_empty() {
        return Err("Embeddings 返回了空向量".into());
    }
    l2_normalize(&mut vec);
    Ok(vec)
}

// ---------------------------------------------------------------------------
// 2. 视觉特征向量（64 维颜色 + 空间布局 + 边缘梯度，用于「以图搜片」）
// ---------------------------------------------------------------------------

fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let h = if delta < 1e-6 {
        0.0
    } else if (max - rf).abs() < 1e-6 {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() < 1e-6 {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };
    let s = if max < 1e-6 { 0.0 } else { delta / max };
    (h, s, max)
}

/// 从已解码图像计算 64 维视觉特征向量（L2 归一化）。
///
/// 布局：
/// - `[0..16]`  16 桶色相直方图（饱和度加权）
/// - `[16..24]` 8 桶亮度分布
/// - `[24..32]` 8 桶饱和度分布
/// - `[32..48]` 4×4 网格平均亮度（捕捉画面构图）
/// - `[48..64]` 4×4 网格局部边缘对比度（捕捉主体轮廓与细节密度）
pub fn compute_visual_embedding_from_image(img: &DynamicImage) -> Vec<f32> {
    let thumb = img.resize_exact(32, 32, FilterType::Triangle).to_rgb8();
    let mut vec = vec![0.0f32; LOCAL_VISUAL_DIM];
    let mut luma_grid = [[0.0f32; 32]; 32];

    for y in 0..32usize {
        for x in 0..32usize {
            let px = thumb.get_pixel(x as u32, y as u32);
            let (h, s, v) = rgb_to_hsv(px[0], px[1], px[2]);

            // 软分箱（相邻双桶线性插值），避免微小色差/曝光变化导致跨桶跳变
            let h_pos = (h / 360.0) * 16.0;
            let h0 = (h_pos.floor() as usize) % 16;
            let h1 = (h0 + 1) % 16;
            let hf = h_pos - h_pos.floor();
            let hw = 0.25 + s * 1.25;
            vec[h0] += hw * (1.0 - hf);
            vec[h1] += hw * hf;

            let v_pos = (v * 7.0).clamp(0.0, 7.0);
            let v0 = v_pos.floor() as usize;
            let v1 = (v0 + 1).min(7);
            let vf = v_pos - v0 as f32;
            vec[16 + v0] += 1.0 - vf;
            vec[16 + v1] += vf;

            let s_pos = (s * 7.0).clamp(0.0, 7.0);
            let s0 = s_pos.floor() as usize;
            let s1 = (s0 + 1).min(7);
            let sf = s_pos - s0 as f32;
            vec[24 + s0] += 1.0 - sf;
            vec[24 + s1] += sf;

            let luma = (0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32) / 255.0;
            luma_grid[y][x] = luma;
        }
    }

    // 归一化前 32 维直方图，让颜色分布与空间结构权重平衡
    let inv_pixels = 1.0 / 1024.0;
    for x in &mut vec[0..32] {
        *x *= inv_pixels * 2.5;
    }

    // 4×4 空间块（每块 8×8 像素）：均值亮度 + 水平/垂直梯度能量
    for by in 0..4usize {
        for bx in 0..4usize {
            let mut sum_luma = 0.0f32;
            let mut sum_grad = 0.0f32;
            for dy in 0..8usize {
                for dx in 0..8usize {
                    let y = by * 8 + dy;
                    let x = bx * 8 + dx;
                    let c = luma_grid[y][x];
                    sum_luma += c;
                    let gx = if x + 1 < 32 {
                        (luma_grid[y][x + 1] - c).abs()
                    } else {
                        0.0
                    };
                    let gy = if y + 1 < 32 {
                        (luma_grid[y + 1][x] - c).abs()
                    } else {
                        0.0
                    };
                    sum_grad += gx + gy;
                }
            }
            let cell = by * 4 + bx;
            vec[32 + cell] = (sum_luma / 64.0) * 1.4;
            vec[48 + cell] = (sum_grad / 64.0) * 2.2;
        }
    }

    l2_normalize(&mut vec);
    vec
}

/// 从本地图片文件（jpg/png/webp）提取 64 维视觉特征向量。
pub fn compute_visual_embedding_from_file(path: &Path) -> Result<Vec<f32>, String> {
    let img = image::open(path).map_err(|e| format!("无法解码图片 {}: {e}", path.display()))?;
    Ok(compute_visual_embedding_from_image(&img))
}

// ---------------------------------------------------------------------------
// 3. 时间轴高能曲线分析器（进度条上方悬浮能量曲线 + 最高能瞬间）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct EnergyCurveResult {
    pub buckets: Vec<f32>,
    pub peak_ms: i64,
    pub peak_score: f32,
    pub source: String,
}

/// 基于雪碧图（例如 6×5 = 30 格）+ 书签时间点计算 48 桶平滑高能曲线。
///
/// 算法：
/// - 逐格计算画面对比度、色彩饱和度以及相邻两格之间的帧间视觉突变（动作/转场剧烈度）；
/// - 将格点重采样到 48 桶，并叠加用户书签所在位置的高能加权；
/// - 执行一次 3 点高斯平滑并归一化到 `[0.08, 1.0]`，返回曲线与 `peak_ms`。
pub fn compute_energy_curve(
    sprite_path: Option<&Path>,
    grid_cols: u32,
    grid_rows: u32,
    duration_ms: i64,
    bookmark_positions_ms: &[i64],
) -> EnergyCurveResult {
    let safe_dur = duration_ms.max(60_000);
    let mut raw_scores: Vec<f32> = Vec::new();
    let mut source = "hybrid".to_string();

    if let Some(sp) = sprite_path {
        if let Ok(img) = image::open(sp) {
            let (w, h) = img.dimensions();
            let cols = grid_cols.max(1);
            let rows = grid_rows.max(1);
            let cell_w = (w / cols).max(1);
            let cell_h = (h / rows).max(1);
            let mut prev_luma: Option<Vec<f32>> = None;

            for r in 0..rows {
                for c in 0..cols {
                    let sub = img.crop_imm(c * cell_w, r * cell_h, cell_w, cell_h);
                    let small = sub.resize_exact(16, 9, FilterType::Nearest).to_rgb8();
                    let mut lumas = Vec::with_capacity(144);
                    let mut sat_sum = 0.0f32;
                    for px in small.pixels() {
                        let (_, s, _) = rgb_to_hsv(px[0], px[1], px[2]);
                        sat_sum += s;
                        let l = (0.299 * px[0] as f32
                            + 0.587 * px[1] as f32
                            + 0.114 * px[2] as f32)
                            / 255.0;
                        lumas.push(l);
                    }
                    let mean_l = lumas.iter().sum::<f32>() / lumas.len() as f32;
                    let var_l = lumas
                        .iter()
                        .map(|&l| (l - mean_l).powi(2))
                        .sum::<f32>()
                        / lumas.len() as f32;
                    let contrast = var_l.sqrt();
                    let mean_sat = sat_sum / lumas.len() as f32;

                    let motion = if let Some(prev) = &prev_luma {
                        lumas
                            .iter()
                            .zip(prev.iter())
                            .map(|(a, b)| (a - b).abs())
                            .sum::<f32>()
                            / lumas.len() as f32
                    } else {
                        0.08
                    };
                    prev_luma = Some(lumas);

                    // 综合：帧间动作变化占主导 + 对比度 + 色彩饱和度
                    let energy = motion * 1.9 + contrast * 1.2 + mean_sat * 0.7;
                    raw_scores.push(energy);
                }
            }
            source = "sprite".to_string();
        }
    }

    // 若尚无雪碧图，用经典叙事节奏轮廓 + 书签点兜底，保证播放条立即可用
    let mut buckets = vec![0.0f32; ENERGY_BUCKETS];
    if raw_scores.len() >= 4 {
        let n = raw_scores.len();
        for (i, b) in buckets.iter_mut().enumerate() {
            let pos = (i as f32 / (ENERGY_BUCKETS - 1) as f32) * (n - 1) as f32;
            let lo = pos.floor() as usize;
            let hi = (lo + 1).min(n - 1);
            let frac = pos - lo as f32;
            *b = raw_scores[lo] * (1.0 - frac) + raw_scores[hi] * frac;
        }
    } else {
        source = if bookmark_positions_ms.is_empty() {
            "heuristic".to_string()
        } else {
            "bookmarks".to_string()
        };
        for (i, b) in buckets.iter_mut().enumerate() {
            let t = i as f32 / (ENERGY_BUCKETS - 1) as f32;
            // 平缓起承转合基础轮廓（避免片头片尾虚高）
            let arc = 0.25 + 0.35 * (t * std::f32::consts::PI).sin()
                + 0.15 * ((t * 3.0 * std::f32::consts::PI).sin().abs());
            *b = arc;
        }
    }

    // 叠加用户书签高能权重（书签往往是精彩瞬间）
    if !bookmark_positions_ms.is_empty() {
        let max_base = buckets.iter().copied().fold(0.01f32, f32::max);
        for &pos in bookmark_positions_ms {
            let ratio = (pos as f32 / safe_dur as f32).clamp(0.0, 0.999);
            let idx = (ratio * ENERGY_BUCKETS as f32) as usize;
            let idx = idx.min(ENERGY_BUCKETS - 1);
            buckets[idx] += max_base * 0.65;
            if idx > 0 {
                buckets[idx - 1] += max_base * 0.28;
            }
            if idx + 1 < ENERGY_BUCKETS {
                buckets[idx + 1] += max_base * 0.28;
            }
        }
        if source == "sprite" {
            source = "hybrid".to_string();
        }
    }

    // 3 点平滑滤波
    let mut smooth = buckets.clone();
    for i in 1..(ENERGY_BUCKETS - 1) {
        smooth[i] = buckets[i - 1] * 0.22 + buckets[i] * 0.56 + buckets[i + 1] * 0.22;
    }

    // 归一化到 [0.08, 1.0]，并找到峰值位置（跳过最前 4% 片头与最后 4% 片尾，除非书签在那里）
    let min_v = smooth.iter().copied().fold(f32::INFINITY, f32::min);
    let max_v = smooth.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let span = (max_v - min_v).max(1e-5);
    for x in &mut smooth {
        *x = 0.08 + ((*x - min_v) / span) * 0.92;
    }

    let search_start = 2usize;
    let search_end = ENERGY_BUCKETS.saturating_sub(2).max(search_start + 1);
    let mut best_idx = search_start;
    let mut best_val = -1.0f32;
    for (idx, &v) in smooth.iter().enumerate().take(search_end).skip(search_start) {
        if v > best_val {
            best_val = v;
            best_idx = idx;
        }
    }
    let peak_ms = ((best_idx as f64 + 0.5) / ENERGY_BUCKETS as f64 * safe_dur as f64) as i64;

    EnergyCurveResult {
        buckets: smooth,
        peak_ms,
        peak_score: best_val.clamp(0.0, 1.0),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    #[test]
    fn semantic_embeddings_cluster_similar_films_closer() {
        let a = compute_local_text_embedding(&SemanticItemInput {
            title: "星际穿越 太空科幻",
            original_title: Some("Interstellar"),
            external_code: Some("SCI-001"),
            overview: Some("穿越虫洞探索宇宙与时间相对论"),
            year: Some(2014),
            duration_ms: Some(169 * 60_000),
            tags: vec![("category", "科幻"), ("director", "诺兰"), ("category", "太空")],
        });
        let b = compute_local_text_embedding(&SemanticItemInput {
            title: "火星救援 太空科幻",
            original_title: Some("The Martian"),
            external_code: Some("SCI-002"),
            overview: Some("宇航员在太空和火星求生"),
            year: Some(2015),
            duration_ms: Some(144 * 60_000),
            tags: vec![("category", "科幻"), ("category", "太空")],
        });
        let c = compute_local_text_embedding(&SemanticItemInput {
            title: "罗马假日 经典爱情喜剧",
            original_title: Some("Roman Holiday"),
            external_code: Some("ROM-999"),
            overview: Some("公主在罗马街头与记者的浪漫一天"),
            year: Some(1953),
            duration_ms: Some(118 * 60_000),
            tags: vec![("category", "爱情"), ("category", "喜剧")],
        });

        let sim_ab = cosine_similarity(&a, &b);
        let sim_ac = cosine_similarity(&a, &c);
        assert!(
            sim_ab > sim_ac + 0.15,
            "科幻同类相似度({sim_ab})应明显高于爱情片({sim_ac})"
        );
    }

    #[test]
    fn visual_embeddings_match_similar_color_and_structure() {
        let mut red_top = RgbImage::new(64, 64);
        let mut red_top_2 = RgbImage::new(64, 64);
        let mut blue_flat = RgbImage::new(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                if y < 32 {
                    red_top.put_pixel(x, y, Rgb([220, 40, 30]));
                    red_top_2.put_pixel(x, y, Rgb([210, 50, 35]));
                } else {
                    red_top.put_pixel(x, y, Rgb([25, 25, 30]));
                    red_top_2.put_pixel(x, y, Rgb([30, 30, 35]));
                }
                blue_flat.put_pixel(x, y, Rgb([20, 120, 230]));
            }
        }
        let v1 = compute_visual_embedding_from_image(&DynamicImage::ImageRgb8(red_top));
        let v2 = compute_visual_embedding_from_image(&DynamicImage::ImageRgb8(red_top_2));
        let v3 = compute_visual_embedding_from_image(&DynamicImage::ImageRgb8(blue_flat));

        assert_eq!(v1.len(), LOCAL_VISUAL_DIM);
        assert!(cosine_similarity(&v1, &v2) > 0.95);
        assert!(cosine_similarity(&v1, &v2) > cosine_similarity(&v1, &v3) + 0.3);
    }

    #[test]
    fn energy_curve_detects_bookmark_peak() {
        let res = compute_energy_curve(None, 6, 5, 1_000_000, &[750_000]);
        assert_eq!(res.buckets.len(), ENERGY_BUCKETS);
        assert!(
            (res.peak_ms - 750_000).abs() < 80_000,
            "书签在 75% 处时峰值应靠近 750s，实际 {}",
            res.peak_ms
        );
    }
}
