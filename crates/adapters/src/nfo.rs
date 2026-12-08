//! Kodi / Emby / Jellyfin / Peach 标准 `.nfo` 双向读写适配器（Step 5）。
//!
//! 让已有 Emby / Jellyfin / Peach 媒体库的用户实现零成本双向迁移，永不被单一软件锁定。

use std::path::{Path, PathBuf};

/// 归一化的 `.nfo` 影片元数据模型。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NfoMetadata {
    pub title: String,
    pub original_title: Option<String>,
    pub code: Option<String>,
    pub year: Option<i32>,
    pub release_date: Option<String>,
    pub rating: Option<f32>,
    pub overview: Option<String>,
    pub studio: Option<String>,
    pub director: Option<String>,
    pub series: Option<String>,
    pub genres: Vec<String>,
    pub tags: Vec<String>,
    pub actors: Vec<String>,
}

/// 解析标准 `.nfo` XML 文本（兼容 `<movie>` / `<tvshow>` / `<episodedetails>`）。
pub fn parse_nfo(xml: &str) -> NfoMetadata {
    let mut meta = NfoMetadata::default();
    meta.title = first_tag(xml, "title").unwrap_or_default();
    meta.original_title = first_tag(xml, "originaltitle").filter(|s| !s.is_empty());
    meta.code = first_tag(xml, "num")
        .or_else(|| first_tag(xml, "id"))
        .or_else(|| first_tag(xml, "uniqueid"))
        .filter(|s| !s.is_empty());
    meta.year = first_tag(xml, "year").and_then(|s| s.parse::<i32>().ok());
    meta.release_date = first_tag(xml, "premiered")
        .or_else(|| first_tag(xml, "releasedate"))
        .filter(|s| !s.is_empty());
    meta.rating = first_tag(xml, "rating")
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|r| r.is_finite() && *r >= 0.0);
    meta.overview = first_tag(xml, "plot")
        .or_else(|| first_tag(xml, "outline"))
        .filter(|s| !s.is_empty());
    meta.studio = first_tag(xml, "studio")
        .or_else(|| first_tag(xml, "maker"))
        .filter(|s| !s.is_empty());
    meta.director = first_tag(xml, "director").filter(|s| !s.is_empty());
    meta.series = first_tag(xml, "set")
        .and_then(|set_block| first_tag(&set_block, "name").or(Some(set_block)))
        .or_else(|| first_tag(xml, "series"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    meta.genres = all_tags(xml, "genre");
    meta.tags = all_tags(xml, "tag");

    // <actor><name>xxx</name></actor>
    for actor_block in all_raw_blocks(xml, "actor") {
        if let Some(name) = first_tag(&actor_block, "name") {
            if !name.is_empty() && !meta.actors.contains(&name) {
                meta.actors.push(name);
            }
        }
    }
    meta
}

/// 生成标准 Kodi / Emby / Jellyfin 兼容的 UTF-8 `.nfo` XML 文本。
pub fn render_nfo(meta: &NfoMetadata) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<movie>\n");
    push_tag(&mut out, "title", &meta.title);
    if let Some(orig) = &meta.original_title {
        push_tag(&mut out, "originaltitle", orig);
    }
    if let Some(code) = &meta.code {
        push_tag(&mut out, "num", code);
        push_tag(&mut out, "uniqueid", code);
    }
    if let Some(y) = meta.year {
        push_tag(&mut out, "year", &y.to_string());
    }
    if let Some(date) = &meta.release_date {
        push_tag(&mut out, "premiered", date);
    }
    if let Some(r) = meta.rating {
        push_tag(&mut out, "rating", &format!("{r:.1}"));
    }
    if let Some(plot) = &meta.overview {
        push_tag(&mut out, "plot", plot);
    }
    if let Some(studio) = &meta.studio {
        push_tag(&mut out, "studio", studio);
    }
    if let Some(dir) = &meta.director {
        push_tag(&mut out, "director", dir);
    }
    if let Some(series) = &meta.series {
        out.push_str(&format!("  <set><name>{}</name></set>\n", xml_escape(series)));
    }
    for g in &meta.genres {
        push_tag(&mut out, "genre", g);
    }
    for t in &meta.tags {
        push_tag(&mut out, "tag", t);
    }
    for a in &meta.actors {
        out.push_str(&format!("  <actor><name>{}</name></actor>\n", xml_escape(a)));
    }
    out.push_str("</movie>\n");
    out
}

/// 为指定本地视频查找同目录配套 `.nfo` 文件（优先 `<视频名>.nfo`，其次 `movie.nfo`）。
pub fn find_sidecar_nfo(video_path: &Path) -> Option<PathBuf> {
    let exact = video_path.with_extension("nfo");
    if exact.is_file() {
        return Some(exact);
    }
    let movie_nfo = video_path.parent()?.join("movie.nfo");
    movie_nfo.is_file().then_some(movie_nfo)
}

/// 为指定本地视频查找同目录标准海报（`<stem>-poster.jpg` / `poster.jpg` / `folder.jpg` / `fanart.jpg`）。
pub fn find_sidecar_poster(video_path: &Path) -> Option<PathBuf> {
    let dir = video_path.parent()?;
    let stem = video_path.file_stem()?.to_string_lossy();
    let candidates = [
        format!("{stem}-poster.jpg"),
        format!("{stem}-poster.png"),
        format!("{stem}.jpg"),
        "poster.jpg".into(),
        "poster.png".into(),
        "folder.jpg".into(),
        "fanart.jpg".into(),
    ];
    for name in candidates {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn push_tag(buf: &mut String, tag: &str, value: &str) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return;
    }
    buf.push_str(&format!("  <{tag}>{}</{tag}>\n", xml_escape(trimmed)));
}

fn first_tag(xml: &str, tag: &str) -> Option<String> {
    all_tags(xml, tag).into_iter().next()
}

fn all_raw_blocks(xml: &str, tag: &str) -> Vec<String> {
    let lower = xml.to_ascii_lowercase();
    let open_prefix = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(&open_prefix) {
        let start = cursor + rel;
        let after_name = start + open_prefix.len();
        let next_ch = lower.as_bytes().get(after_name).copied().unwrap_or(b' ');
        if next_ch != b'>' && next_ch != b' ' && next_ch != b'\t' && next_ch != b'/' {
            cursor = after_name;
            continue;
        }
        let Some(gt_rel) = lower[start..].find('>') else {
            break;
        };
        let content_start = start + gt_rel + 1;
        let Some(close_rel) = lower[content_start..].find(&close_pat) else {
            break;
        };
        out.push(xml[content_start..content_start + close_rel].to_owned());
        cursor = content_start + close_rel + close_pat.len();
    }
    out
}

fn all_tags(xml: &str, tag: &str) -> Vec<String> {
    all_raw_blocks(xml, tag)
        .into_iter()
        .map(|s| xml_unescape(strip_cdata(s.trim())).trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn strip_cdata(s: &str) -> &str {
    s.strip_prefix("<![CDATA[")
        .and_then(|r| r.strip_suffix("]]>"))
        .unwrap_or(s)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfo_roundtrip_preserves_kodi_emby_fields() {
        let meta = NfoMetadata {
            title: "星际穿越".into(),
            original_title: Some("Interstellar".into()),
            code: Some("tt0816692".into()),
            year: Some(2014),
            release_date: Some("2014-11-07".into()),
            rating: Some(9.4),
            overview: Some("穿越虫洞寻找人类新家园。".into()),
            studio: Some("Syncopy".into()),
            director: Some("克里斯托弗·诺兰".into()),
            series: Some("诺兰科幻".into()),
            genres: vec!["科幻".into(), "冒险".into()],
            tags: vec!["IMAX".into()],
            actors: vec!["马修·麦康纳".into(), "安妮·海瑟薇".into()],
        };
        let xml = render_nfo(&meta);
        let parsed = parse_nfo(&xml);
        assert_eq!(parsed.title, "星际穿越");
        assert_eq!(parsed.year, Some(2014));
        assert_eq!(parsed.series.as_deref(), Some("诺兰科幻"));
        assert_eq!(parsed.actors, vec!["马修·麦康纳", "安妮·海瑟薇"]);
        assert_eq!(parsed.genres, vec!["科幻", "冒险"]);
    }
}
