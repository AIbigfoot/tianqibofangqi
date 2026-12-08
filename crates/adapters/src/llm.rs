//! 在线大模型（OpenAI 兼容 `chat/completions`）：把一部影片的高赞短评
//! 总结成一段「核心看点」，供主机模式的推荐横排使用。
//!
//! 设计取舍：
//! - 只依赖一套通用协议（`/chat/completions` + Bearer Key），DeepSeek / OpenAI /
//!   任意兼容网关都能用，不必为每家服务各写一个适配器；
//! - 输入 = 存储的 10 条高赞短评 + 联网检索到的资料，两者取舍后写成一段完整看点；
//! - 一次请求打包多部影片，减少往返次数（10 条看点原本要 10 次请求）；
//! - 大模型不可用（未配置 / 超时 / 返回不可解析）时不报错中断推荐，
//!   由 [`local_highlight`] 从高赞评论里兜底提炼，界面照常可用。

use std::io::Read;
use std::time::Duration;

use serde_json::{json, Value};

use cinema_domain::error::{PortError, Result};
use cinema_domain::model::ScrapedComment;

/// 单次请求的超时：10 部影片一起总结，给足时间但不无限等待。
const LLM_TIMEOUT_SECS: u64 = 60;
/// 每部影片送给模型的评论条数：与数据源保存的 10 条高赞短评一致，确保总结覆盖全部评论。
const COMMENTS_PER_ITEM: usize = 10;
/// 看点长度上限（字符）：模型要求 200–300 字，这里留出裁剪余量。
const HIGHLIGHT_MAX_CHARS: usize = 300;
/// 低于这个字数视为不合格，触发一次扩写补足。
const MIN_HIGHLIGHT_CHARS: usize = 200;

/// 大模型连接配置（全部来自本机设置表）。
#[derive(Debug, Clone)]
pub struct LlmConfig {
    /// OpenAI 兼容的接口基址，例如 `https://api.deepseek.com/v1`。
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

impl LlmConfig {
    /// 三项齐全才算「已配置」。
    pub fn ready(&self) -> bool {
        !self.base_url.trim().is_empty()
            && !self.api_key.trim().is_empty()
            && !self.model.trim().is_empty()
    }

    fn endpoint(&self) -> String {
        format!(
            "{}/chat/completions",
            self.base_url.trim().trim_end_matches('/')
        )
    }
}

/// 一部影片的总结素材。
#[derive(Debug, Clone)]
pub struct HighlightInput {
    pub title: String,
    pub code: Option<String>,
    /// 数据源写入的剧情简介。
    pub overview: String,
    /// 已抓取的标签（类别 / 系列 / 片商 / 导演 / 演员）。
    pub tags: String,
    /// 库内保存的高赞短评（最多取 10 条）。
    pub comments: Vec<ScrapedComment>,
    /// 联网检索到的资料片段（可能为空）。
    pub web: Vec<String>,
}

impl HighlightInput {
    fn comment_lines(&self) -> Vec<String> {
        self.comments
            .iter()
            .take(COMMENTS_PER_ITEM)
            .filter_map(|comment| {
                let text = sanitize_comment(&comment.content);
                if text.is_empty() {
                    return None;
                }
                Some(format!("（{}赞）{}", comment.likes, text))
            })
            .collect()
    }
}

/// 为多部影片生成看点；返回顺序与入参一致，单项失败为 `None`。
pub fn summarize_highlights(
    config: &LlmConfig,
    entries: &[HighlightInput],
) -> Result<Vec<Option<String>>> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let payload: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            json!({
                "n": idx + 1,
                "title": entry.title,
                "code": entry.code,
                "overview": entry.overview,
                "tags": entry.tags,
                "comments": entry.comment_lines(),
                "web": entry.web,
            })
        })
        .collect();

    let system = "你是影视推荐编辑。输入包含每部影片的片名、番号、剧情简介（overview）、标签（tags）、\
10 条高赞短评（comments）与联网资料（web）。请为每部影片写一段 200–300 字的中文核心看点。\
必须写满 4 句、每句 50–70 字：①题材与设定；②表演与角色关系；③制作质感（镜头、布光、美术、节奏）；\
④整体氛围与适合的观众。写作要求：必须真正使用 comments 与 overview / tags 里的具体信息（演员、片商、\
场景、题材、剧情设定），严禁只改写片名或空泛扩写；web 为空时忽略，不得编造简介与短评中没有的具体事实；\
不剧透结局；不写「这部」「本片」「推荐」等空话；禁止提下载、链接、资源或任何获取方式。\
总字数少于 200 字视为不合格，请先扩充再输出。只输出 JSON，不要任何解释：\
{\"items\":[{\"n\":1,\"text\":\"...\"}]}";

    let content = chat(config, system, &serde_json::to_string(&payload).unwrap_or_default())?;
    let parsed = parse_items(&content)
        .ok_or_else(|| PortError::Backend("大模型没有返回可解析的看点 JSON".into()))?;

    let mut out = vec![None; entries.len()];
    for (key, text) in parsed {
        if key >= 1 && key <= out.len() {
            let cleaned = clean_highlight(&text);
            if !cleaned.is_empty() {
                out[key - 1] = Some(cleaned);
            }
        }
    }

    // 模型常把「200–300 字」写成 120–150 字：对不足的条目再做一次扩写，
    // 只补充短评与资料里已有的信息，避免又回到「翻译标题」。
    let shorts: Vec<usize> = out
        .iter()
        .enumerate()
        .filter_map(|(idx, text)| match text {
            Some(text) if text.chars().count() < MIN_HIGHLIGHT_CHARS => Some(idx),
            _ => None,
        })
        .collect();
    if !shorts.is_empty() {
        if let Ok(expanded) = expand_highlights(config, entries, &out, &shorts) {
            for (idx, text) in expanded {
                if idx < out.len() {
                    out[idx] = Some(text);
                }
            }
        }
    }
    Ok(out)
}

/// 扩写不足字数的看点：把原素材再给模型一次，要求补足 220–280 字。
fn expand_highlights(
    config: &LlmConfig,
    entries: &[HighlightInput],
    current: &[Option<String>],
    shorts: &[usize],
) -> Result<Vec<(usize, String)>> {
    let payload: Vec<Value> = shorts
        .iter()
        .map(|&idx| {
            let entry = &entries[idx];
            json!({
                "n": idx + 1,
                "title": entry.title,
                "code": entry.code,
                "overview": entry.overview,
                "tags": entry.tags,
                "comments": entry.comment_lines(),
                "web": entry.web,
                "current": current.get(idx).and_then(|text| text.clone()).unwrap_or_default(),
            })
        })
        .collect();
    let system = "下面每部影片的看点初稿不足 200 字。请利用随附的剧情简介、标签、10 条短评与网络资料，\
把 current 扩写到 220–280 字：保留原有事实，只补充短评与资料里已经出现的具体信息（演员、片商、场景、\
题材、制作细节、观众反馈），严禁编造；不要只改写标题；不剧透结局；禁止提下载、链接、资源或获取方式。\
只输出 JSON，不要任何解释：{\"items\":[{\"n\":1,\"text\":\"...\"}]}";
    let content = chat(config, system, &serde_json::to_string(&payload).unwrap_or_default())?;
    let parsed = parse_items(&content)
        .ok_or_else(|| PortError::Backend("大模型没有返回可解析的扩写 JSON".into()))?;
    let mut out = Vec::new();
    for (key, text) in parsed {
        let cleaned = clean_highlight(&text);
        if !cleaned.is_empty() && key >= 1 {
            out.push((key - 1, cleaned));
        }
    }
    Ok(out)
}

/// 一次 OpenAI 兼容的对话请求，返回 `choices[0].message.content`。
fn chat(config: &LlmConfig, system: &str, user: &str) -> Result<String> {
    let body = json!({
        "model": config.model.trim(),
        "temperature": 0.5,
        // 一次最多总结 10 部影片，每部 200–300 字：输出预算必须按「10 部」给足，
        // 1500 会让模型把每部压到 100 多字来迁就上限。
        "max_tokens": 8000,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user }
        ]
    });
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(LLM_TIMEOUT_SECS))
        .build();
    let response = agent
        .post(&config.endpoint())
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {}", config.api_key.trim()))
        .send_string(&body.to_string());

    let response = match response {
        Ok(resp) => resp,
        Err(ureq::Error::Status(code, resp)) => {
            let detail = resp
                .into_string()
                .map(|text| text.chars().take(160).collect::<String>())
                .unwrap_or_default();
            return Err(PortError::Backend(format!(
                "大模型接口返回 HTTP {code}：{detail}"
            )));
        }
        Err(ureq::Error::Transport(err)) => {
            return Err(PortError::Backend(format!("连接大模型失败：{err}")));
        }
    };

    // ureq 未启用 json 特性，这里自行读取文本再解析（响应体通常只有几 KB）
    let mut text = String::new();
    response
        .into_reader()
        .take(256 * 1024)
        .read_to_string(&mut text)
        .map_err(|e| PortError::Backend(format!("读取大模型响应失败：{e}")))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| PortError::Backend(format!("大模型响应不是 JSON：{e}")))?;
    value
        .get("choices")
        .and_then(|choices| choices.get(0))
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(|content| content.as_str())
        .map(str::to_owned)
        .ok_or_else(|| PortError::Backend("大模型响应缺少 choices[0].message.content".into()))
}

/// 容错解析：模型偶尔会套 ```json 代码块或前后加解释，这里截取第一对花括号。
fn parse_items(content: &str) -> Option<Vec<(usize, String)>> {
    let start = content.find('{')?;
    let end = content.rfind('}')?;
    if end <= start {
        return None;
    }
    let value: Value = serde_json::from_str(&content[start..=end]).ok()?;
    let items = value.get("items")?.as_array()?;
    let mut out = Vec::new();
    for item in items {
        let key = item.get("n")?.as_u64()? as usize;
        let text = item.get("text")?.as_str()?.to_string();
        out.push((key, text));
    }
    Some(out)
}

/// 去掉引号、换行与结尾的句号，并压到一段的长度上限。
fn clean_highlight(raw: &str) -> String {
    let text = raw
        .trim()
        .trim_matches(|c: char| c == '"' || c == '「' || c == '」' || c == '“' || c == '”')
        .replace(['\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text = text.trim_end_matches(['。', '.', '；', ';', '，']).trim().to_string();
    truncate_chars(&text, HIGHLIGHT_MAX_CHARS)
}

/// 清洗一条短评：去掉网址、磁力 / 迅雷 / ed2k 链接等与看点无关的内容。
///
/// 短评里常见「资源已私信」「下载 https://…」这类噪声，直接送给模型会污染总结，
/// 因此统一在提取看点前先剥掉链接（含中文直接黏在链接前的写法）。
fn sanitize_comment(raw: &str) -> String {
    const NEEDLES: [&str; 6] = ["http://", "https://", "magnet:", "ed2k://", "thunder://", "ftp://"];
    let mut text = raw.to_string();
    while let Some((pos, after)) = find_link(&text, &NEEDLES) {
        let end = text[after..]
            .char_indices()
            .find(|(_, c)| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '，' | '。' | '；' | '！' | '？' | '、' | '）' | ')' | '】' | ']' | '"' | '\''
                    )
            })
            .map(|(idx, _)| after + idx)
            .unwrap_or(text.len());
        text.replace_range(pos..end, "");
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 按字节做 ASCII 忽略大小写匹配，返回「链接前缀起点 / 前缀之后」的字节下标。
///
/// 比先 `to_lowercase` 再查找更安全：某些字符转小写会改变字节长度，导致下标错位。
fn find_link(text: &str, needles: &[&str]) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    for pos in 0..bytes.len() {
        if !text.is_char_boundary(pos) {
            continue;
        }
        for needle in needles {
            let raw = needle.as_bytes();
            if pos + raw.len() <= bytes.len()
                && bytes[pos..pos + raw.len()].eq_ignore_ascii_case(raw)
            {
                return Some((pos, pos + raw.len()));
            }
        }
    }
    None
}

/// 本地兜底：从高赞评论里挑一句最像「看点」的话。
///
/// 没有大模型时也能出结果；只做抽取式提炼，不编造内容。
pub fn local_highlight(comments: &[ScrapedComment]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for comment in comments.iter().take(COMMENTS_PER_ITEM) {
        let text = sanitize_comment(&comment.content);
        if text.chars().count() < 6 {
            continue;
        }
        let sentence = best_sentence(&text);
        if sentence.is_empty() || parts.iter().any(|part| part == &sentence) {
            continue;
        }
        parts.push(sentence);
        // 至少合并两条短评再停：单条评论往往只有半句卖点，撑不起一段看点
        if parts.len() >= 2 && parts.iter().map(|part| part.chars().count()).sum::<usize>() >= 60 {
            break;
        }
    }
    truncate_chars(&parts.join("；"), HIGHLIGHT_MAX_CHARS)
}

/// 把一条评论切成句子，取信息量最大的一句（长度适中、不是纯感叹）。
fn best_sentence(text: &str) -> String {
    let mut best = String::new();
    for raw in text.split(['。', '！', '？', '!', '?', '；', ';', '\n']) {
        let sentence = raw.trim().trim_matches(|c: char| c == '，' || c == ',');
        let len = sentence.chars().count();
        if len < 8 {
            continue;
        }
        if len > best.chars().count() {
            best = sentence.to_string();
            if len >= 20 {
                break;
            }
        }
    }
    best
}

fn truncate_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}


// ---------------------------------------------------------------------------
// Step 3：AI 影院大脑（语境字幕翻译 / 自然语言搜片 / 元数据翻译 / 同义标签归一）
// ---------------------------------------------------------------------------

/// 实时字幕语境感知翻译：注入影片术语表与最近 3 句上下文，只返回译文本身。
pub fn translate_subtitle_line(
    config: &LlmConfig,
    text: &str,
    target_lang: &str,
    glossary: &str,
    prev_context: &[(String, String)],
) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !config.ready() {
        return None;
    }
    let lang_label = match target_lang.trim().to_ascii_lowercase().as_str() {
        "en" | "eng" => "自然地道英文",
        "ja" | "jpn" => "自然日语",
        _ => "自然口语化简体中文",
    };
    let mut system = format!(
        "你是专业影视字幕译者。请把用户提供的单句对白翻译成{lang_label}。\
         严格要求：1) 仅输出最终译文本身，不要加引号、序号、解释或原文；\
         2) 贴合口语节奏、忠实原意、保持专有名词一致。"
    );
    if !glossary.trim().is_empty() {
        system.push_str(&format!("\n影片参考词典（片名/演员/系列/标签）：{}", glossary.trim()));
    }
    let mut user_msg = String::new();
    if !prev_context.is_empty() {
        user_msg.push_str("前文参考：\n");
        for (o, t) in prev_context.iter().rev().take(3).rev() {
            user_msg.push_str(&format!("- 原文：{o} => 译文：{t}\n"));
        }
        user_msg.push('\n');
    }
    user_msg.push_str(&format!("请翻译：{trimmed}"));

    let out = chat(config, &system, &user_msg).ok()?;
    let cleaned = out
        .trim()
        .trim_matches('"')
        .trim_matches('「')
        .trim_matches('」')
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

/// 维度与热门取值目录（用于约束自然语言搜片输出合法筛选键）。
#[derive(Debug, Clone)]
pub struct DimensionCatalogEntry {
    pub id: String,
    pub label: String,
    pub sample_tags: Vec<String>,
}

/// 自然语言搜片解析结果：可直接喂给 `SearchService`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NaturalSearchPlan {
    pub text: String,
    pub filters: std::collections::BTreeMap<String, Vec<String>>,
    pub sort: String,
    pub explanation: String,
    /// `llm` | `local`
    pub engine: String,
}

/// 自然语言搜片：优先使用大模型解析意图，未配置或超时时无缝降级到本地规则引擎。
pub fn parse_natural_query(
    config: &LlmConfig,
    prompt: &str,
    catalog: &[DimensionCatalogEntry],
) -> NaturalSearchPlan {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return NaturalSearchPlan {
            sort: "recent_added".into(),
            explanation: "输入为空，展示默认片库".into(),
            engine: "local".into(),
            ..Default::default()
        };
    }

    if config.ready() {
        if let Ok(plan) = parse_natural_query_llm(config, trimmed, catalog) {
            return plan;
        }
    }
    parse_natural_query_local(trimmed, catalog)
}

fn parse_natural_query_llm(
    config: &LlmConfig,
    prompt: &str,
    catalog: &[DimensionCatalogEntry],
) -> Result<NaturalSearchPlan> {
    let dims_json: Vec<Value> = catalog
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "label": d.label,
                "tags": d.sample_tags.iter().take(30).collect::<Vec<_>>(),
            })
        })
        .collect();

    let system = "你是个人家庭影院的智能检索助手。把用户的自然语言找片需求转换成结构化查询 JSON。\n\
        可用 sort 取值仅限：recent_added, title, year, rating, duration, last_watched, random。\n\
        filters 里的键必须是提供维度列表中的 id，值数组必须尽量命中对应维度的 tags（或年份如 \"2024年\"）。\n\
        如果用户提到具体片名/演员/主题词但不在 tags 列表里，放到 text 字段。\n\
        只输出合法 JSON，不要 markdown 代码块：\n\
        {\"text\":\"\",\"filters\":{},\"sort\":\"recent_added\",\"explanation\":\"一句中文解释筛选策略\"}";

    let user = json!({
        "prompt": prompt,
        "dimensions": dims_json
    })
    .to_string();

    let raw = chat(config, system, &user)?;
    let sliced = extract_json_object(&raw)
        .ok_or_else(|| PortError::Backend("LLM 未返回合法 JSON".into()))?;
    let val: Value = serde_json::from_str(sliced)
        .map_err(|e| PortError::Backend(format!("解析自然语言查询失败：{e}")))?;

    let valid_dims: std::collections::HashSet<&str> =
        catalog.iter().map(|d| d.id.as_str()).collect();
    let mut filters = std::collections::BTreeMap::new();
    if let Some(obj) = val.get("filters").and_then(Value::as_object) {
        for (dim_id, arr) in obj {
            if !valid_dims.contains(dim_id.as_str()) {
                continue;
            }
            if let Some(items) = arr.as_array() {
                let vals: Vec<String> = items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                if !vals.is_empty() {
                    filters.insert(dim_id.clone(), vals);
                }
            }
        }
    }

    let sort = val
        .get("sort")
        .and_then(Value::as_str)
        .filter(|s| {
            matches!(
                *s,
                "recent_added" | "title" | "year" | "rating" | "duration" | "last_watched" | "random"
            )
        })
        .unwrap_or("recent_added")
        .to_owned();

    let text = val
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let explanation = val
        .get("explanation")
        .and_then(Value::as_str)
        .unwrap_or("已由 AI 语义解析筛选条件")
        .trim()
        .to_owned();

    Ok(NaturalSearchPlan {
        text,
        filters,
        sort,
        explanation,
        engine: "llm".into(),
    })
}

/// 本地零延迟兜底语义解析器（未配置大模型也能解析年份、观看态、排序、已知标签）。
pub fn parse_natural_query_local(
    prompt: &str,
    catalog: &[DimensionCatalogEntry],
) -> NaturalSearchPlan {
    let mut filters: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut notes: Vec<String> = Vec::new();
    let lower = prompt.to_lowercase();

    // 1. 排序意图
    let sort = if prompt.contains("评分") || prompt.contains("高分") || prompt.contains("口碑") {
        notes.push("按评分降序".into());
        "rating"
    } else if prompt.contains("最近看") || prompt.contains("刚看") {
        notes.push("按最近观看".into());
        "last_watched"
    } else if prompt.contains("随机") || prompt.contains("随便") || prompt.contains("手气") {
        notes.push("随机推荐".into());
        "random"
    } else if prompt.contains("最新") || prompt.contains("年份") {
        notes.push("按年份降序".into());
        "year"
    } else if prompt.contains("最长") || prompt.contains("时长") {
        notes.push("按时长降序".into());
        "duration"
    } else {
        "recent_added"
    }
    .to_owned();

    // 2. 匹配已知维度标签（精准子串命中）
    let mut consumed_words: Vec<String> = Vec::new();
    for dim in catalog {
        let mut matched = Vec::new();
        for tag in &dim.sample_tags {
            let t = tag.trim();
            if t.chars().count() < 2 {
                continue;
            }
            if lower.contains(&t.to_lowercase()) {
                matched.push(t.to_owned());
                consumed_words.push(t.to_owned());
            }
        }
        // 观看状态口语映射
        if dim.id == "watch_state" {
            if (prompt.contains("没看") || prompt.contains("未看"))
                && !matched.iter().any(|m| m == "未看")
            {
                matched.push("未看".into());
            } else if (prompt.contains("看过") || prompt.contains("已看"))
                && !matched.iter().any(|m| m == "已看")
            {
                matched.push("已看".into());
            }
        }
        // 年份范围（例如「2024年以后」「2023年后」）
        if dim.id == "year" {
            for y in 2015..=2030 {
                let y_str = y.to_string();
                if prompt.contains(&format!("{y_str}年以后"))
                    || prompt.contains(&format!("{y_str}年后"))
                    || prompt.contains(&format!("{y_str}以后"))
                {
                    for candidate in &dim.sample_tags {
                        if let Some(num) = candidate
                            .trim_end_matches('年')
                            .parse::<i32>()
                            .ok()
                        {
                            if num >= y && !matched.contains(candidate) {
                                matched.push(candidate.clone());
                            }
                        }
                    }
                    notes.push(format!("{y}年及以后"));
                    break;
                }
            }
        }
        if !matched.is_empty() {
            notes.push(format!("{}={}", dim.label, matched.join("/")));
            filters.insert(dim.id.clone(), matched);
        }
    }

    // 若未命中任何结构化标签且无明确排序词，则把原词保留为全文检索关键词
    let text = if filters.is_empty() && sort == "recent_added" {
        prompt.to_owned()
    } else {
        // 提取未被标签/控制词消耗的残余主题词
        let mut residual = prompt.to_owned();
        for w in &consumed_words {
            residual = residual.replace(w, " ");
        }
        for stop in [
            "找", "帮我", "推荐", "一下", "评分高", "高评分", "高分", "评分", "没看过", "未看过",
            "未看", "已看", "看过", "最新", "随机", "随便", "片", "电影", "影片", "视频", "的",
            "和", "且", "并且", "或者", "年以后", "年后", "以后", "、", "，", ",", "。",
        ] {
            residual = residual.replace(stop, " ");
        }
        // 去掉纯 4 位年份数字
        let words: Vec<&str> = residual
            .split_whitespace()
            .filter(|w| !(w.len() == 4 && w.chars().all(|c| c.is_ascii_digit())))
            .collect();
        words.join(" ")
    };

    let explanation = if notes.is_empty() {
        format!("本地关键词检索：「{prompt}」")
    } else {
        format!("本地智能解析：{}", notes.join(" · "))
    };

    NaturalSearchPlan {
        text,
        filters,
        sort,
        explanation,
        engine: "local".into(),
    }
}

/// 翻译影片标题与简介为自然中文。
#[derive(Debug, Clone)]
pub struct TranslatedMetadata {
    pub title: String,
    pub overview: String,
}

pub fn translate_metadata(
    config: &LlmConfig,
    title: &str,
    overview: &str,
) -> Result<TranslatedMetadata> {
    if !config.ready() {
        return Err(PortError::Unsupported("请先在设置中配置大模型 API Key".into()));
    }
    let system = "你是资深影视译者。请把给定的外文影片标题与剧情简介翻译为自然流畅的简体中文。\
        若原文已是中文则轻度润色保持原意；严禁编造剧情；只输出 JSON：{\"title\":\"...\",\"overview\":\"...\"}";
    let user = json!({
        "title": title,
        "overview": overview,
    })
    .to_string();
    let raw = chat(config, system, &user)?;
    let sliced = extract_json_object(&raw)
        .ok_or_else(|| PortError::Backend("大模型未返回合法翻译 JSON".into()))?;
    let val: Value = serde_json::from_str(sliced)
        .map_err(|e| PortError::Backend(format!("解析翻译结果失败：{e}")))?;
    Ok(TranslatedMetadata {
        title: val
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(title)
            .trim()
            .to_owned(),
        overview: val
            .get("overview")
            .and_then(Value::as_str)
            .unwrap_or(overview)
            .trim()
            .to_owned(),
    })
}

/// 同义标签归并建议。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagMergeSuggestion {
    pub dimension_id: String,
    pub canonical: String,
    pub aliases: Vec<String>,
}

/// 内置高频影视同义词簇（确保无需消耗 Token 也能精准清理脏标签）。
const BUILTIN_SYNONYM_GROUPS: &[(&str, &[&str])] = &[
    ("中文字幕", &["中字", "CHS", "简体中字", "繁中", "繁体中字", "国语中字", "中文", "字幕版"]),
    ("4K", &["2160P", "2160p", "UHD", "4k", "超清4K"]),
    ("1080P", &["1080p", "FHD", "全高清", "高清1080P"]),
    ("720P", &["720p", "HD"]),
    ("无码", &["無碼", "無修正", "Uncensored", "无修正"]),
    ("剧情", &["劇情", "剧情向", "故事"]),
    ("动漫", &["動畫", "动画", "Anime", "番剧"]),
    ("治愈", &["治癒", "温馨", "日常治愈"]),
    ("悬疑", &["懸疑", "推理", "烧脑"]),
];

/// 扫描给定维度的标签名，产出可安全归并的同义标签建议列表。
pub fn suggest_tag_normalizations(
    dimension_id: &str,
    existing_tags: &[String],
) -> Vec<TagMergeSuggestion> {
    let mut out = Vec::new();
    for &(canonical, aliases) in BUILTIN_SYNONYM_GROUPS {
        let mut found_aliases = Vec::new();
        for tag in existing_tags {
            let trimmed = tag.trim();
            if trimmed.eq_ignore_ascii_case(canonical) {
                continue;
            }
            if aliases
                .iter()
                .any(|a| trimmed.eq_ignore_ascii_case(a))
            {
                found_aliases.push(trimmed.to_owned());
            }
        }
        if !found_aliases.is_empty() {
            out.push(TagMergeSuggestion {
                dimension_id: dimension_id.to_owned(),
                canonical: canonical.to_owned(),
                aliases: found_aliases,
            });
        }
    }
    out
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    (end > start).then_some(&raw[start..=end])
}

#[cfg(test)]
mod ai_brain_tests {
    use super::*;

    #[test]
    fn local_natural_search_extracts_year_watch_state_and_sort() {
        let catalog = vec![
            DimensionCatalogEntry {
                id: "year".into(),
                label: "年份".into(),
                sample_tags: vec!["2025年".into(), "2024年".into(), "2022年".into()],
            },
            DimensionCatalogEntry {
                id: "watch_state".into(),
                label: "观看状态".into(),
                sample_tags: vec!["未看".into(), "已看".into()],
            },
            DimensionCatalogEntry {
                id: "category".into(),
                label: "类别".into(),
                sample_tags: vec!["治愈".into(), "悬疑".into()],
            },
        ];
        let plan = parse_natural_query_local("找2024年以后评分高还没看过的治愈片", &catalog);
        assert_eq!(plan.sort, "rating");
        assert_eq!(plan.filters.get("watch_state").unwrap(), &vec!["未看"]);
        assert_eq!(plan.filters.get("category").unwrap(), &vec!["治愈"]);
        let years = plan.filters.get("year").unwrap();
        assert!(years.contains(&"2024年".to_string()));
        assert!(years.contains(&"2025年".to_string()));
        assert!(!years.contains(&"2022年".to_string()));
    }

    #[test]
    fn suggests_builtin_synonym_normalizations() {
        let tags = vec![
            "中文字幕".into(),
            "中字".into(),
            "CHS".into(),
            "2160p".into(),
            "科幻".into(),
        ];
        let suggestions = suggest_tag_normalizations("category", &tags);
        assert_eq!(suggestions.len(), 2);
        assert_eq!(suggestions[0].canonical, "中文字幕");
        assert_eq!(suggestions[0].aliases, vec!["中字", "CHS"]);
        assert_eq!(suggestions[1].canonical, "4K");
    }
}
