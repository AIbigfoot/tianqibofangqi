//! 外部下载器联动适配器（Step 5）：打通 qBittorrent WebUI API 与 Aria2 JSON-RPC 2.0，
//! 实现「搜片 / 粘磁力 → 推送下载 → 完成后自动刮削归档」闭环。

use std::io::Read;
use std::time::Duration;

use serde_json::{json, Value};

use cinema_domain::error::{PortError, Result};

#[derive(Debug, Clone)]
pub struct DownloaderConfig {
    /// `qbittorrent` | `aria2`
    pub kind: String,
    pub endpoint: String,
    pub username: String,
    /// qBittorrent 密码或 Aria2 RPC Secret Token（来自 Windows 凭据管理器）
    pub secret: String,
    pub save_path: String,
}

#[derive(Debug, Clone)]
pub struct RemoteTaskInfo {
    pub id: String,
    pub name: String,
    pub progress_pct: f64,
    pub state: String,
    pub speed_bps: u64,
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(12))
        .user_agent("AI-Cinema-Downloader/0.8")
        .build()
}

/// 推送磁力链接 / 种子 URL / HTTP 直链至 qBittorrent 或 Aria2。
pub fn push_download(cfg: &DownloaderConfig, uri: &str, category: Option<&str>) -> Result<String> {
    let target = uri.trim();
    if target.is_empty() {
        return Err(PortError::Backend("请填写磁力链接或下载 URL".into()));
    }
    let endpoint = cfg.endpoint.trim().trim_end_matches('/');
    if endpoint.is_empty() {
        return Err(PortError::Backend("请先配置下载器 WebUI / RPC 地址".into()));
    }
    match cfg.kind.trim().to_ascii_lowercase().as_str() {
        "aria2" => aria2_add_uri(endpoint, &cfg.secret, &cfg.save_path, target),
        _ => qbit_add_torrent(endpoint, &cfg.username, &cfg.secret, &cfg.save_path, target, category),
    }
}

/// 拉取下载器中当前活跃任务列表。
pub fn list_remote_tasks(cfg: &DownloaderConfig) -> Result<Vec<RemoteTaskInfo>> {
    let endpoint = cfg.endpoint.trim().trim_end_matches('/');
    if endpoint.is_empty() {
        return Ok(Vec::new());
    }
    match cfg.kind.trim().to_ascii_lowercase().as_str() {
        "aria2" => aria2_list_active(endpoint, &cfg.secret),
        _ => qbit_list_torrents(endpoint, &cfg.username, &cfg.secret),
    }
}

fn qbit_login(agent: &ureq::Agent, endpoint: &str, username: &str, password: &str) -> Result<()> {
    if username.trim().is_empty() && password.is_empty() {
        return Ok(());
    }
    let resp = agent
        .post(&format!("{endpoint}/api/v2/auth/login"))
        .set("Referer", endpoint)
        .send_form(&[("username", username.trim()), ("password", password)])
        .map_err(|e| PortError::Backend(format!("连接 qBittorrent 失败：{e}")))?;
    let mut text = String::new();
    let _ = resp.into_reader().take(256).read_to_string(&mut text);
    if text.trim().eq_ignore_ascii_case("Fails.") {
        return Err(PortError::Backend("qBittorrent 用户名或密码不正确".into()));
    }
    Ok(())
}

fn qbit_add_torrent(
    endpoint: &str,
    username: &str,
    password: &str,
    save_path: &str,
    uri: &str,
    category: Option<&str>,
) -> Result<String> {
    let ag = agent();
    qbit_login(&ag, endpoint, username, password)?;
    let mut form: Vec<(&str, &str)> = vec![("urls", uri)];
    if !save_path.trim().is_empty() {
        form.push(("savepath", save_path.trim()));
    }
    if let Some(cat) = category.filter(|c| !c.trim().is_empty()) {
        form.push(("category", cat.trim()));
    }
    ag.post(&format!("{endpoint}/api/v2/torrents/add"))
        .set("Referer", endpoint)
        .send_form(&form)
        .map_err(|e| PortError::Backend(format!("qBittorrent 添加任务失败：{e}")))?;
    Ok("已推送至 qBittorrent".into())
}

fn qbit_list_torrents(
    endpoint: &str,
    username: &str,
    password: &str,
) -> Result<Vec<RemoteTaskInfo>> {
    let ag = agent();
    qbit_login(&ag, endpoint, username, password)?;
    let resp = ag
        .get(&format!("{endpoint}/api/v2/torrents/info?limit=25&sort=added_on&reverse=true"))
        .call()
        .map_err(|e| PortError::Backend(format!("查询 qBittorrent 任务失败：{e}")))?;
    let mut raw = String::new();
    resp.into_reader()
        .take(2 * 1024 * 1024)
        .read_to_string(&mut raw)
        .map_err(|e| PortError::Backend(format!("读取 qBittorrent 响应失败：{e}")))?;
    let arr: Vec<Value> = serde_json::from_str(&raw).unwrap_or_default();
    Ok(arr
        .into_iter()
        .map(|v| RemoteTaskInfo {
            id: v.get("hash").and_then(Value::as_str).unwrap_or("").to_owned(),
            name: v.get("name").and_then(Value::as_str).unwrap_or("未命名").to_owned(),
            progress_pct: (v.get("progress").and_then(Value::as_f64).unwrap_or(0.0) * 100.0)
                .clamp(0.0, 100.0),
            state: v.get("state").and_then(Value::as_str).unwrap_or("").to_owned(),
            speed_bps: v.get("dlspeed").and_then(Value::as_u64).unwrap_or(0),
        })
        .collect())
}

fn aria2_add_uri(endpoint: &str, secret: &str, save_path: &str, uri: &str) -> Result<String> {
    let mut params: Vec<Value> = Vec::new();
    if !secret.trim().is_empty() {
        params.push(json!(format!("token:{}", secret.trim())));
    }
    params.push(json!([uri]));
    if !save_path.trim().is_empty() {
        params.push(json!({ "dir": save_path.trim() }));
    }
    let body = json!({
        "jsonrpc": "2.0",
        "id": "cinema-add",
        "method": "aria2.addUri",
        "params": params
    })
    .to_string();
    let resp = agent()
        .post(endpoint)
        .set("Content-Type", "application/json")
        .send_string(&body)
        .map_err(|e| PortError::Backend(format!("Aria2 RPC 请求失败：{e}")))?;
    let mut raw = String::new();
    let _ = resp.into_reader().take(64 * 1024).read_to_string(&mut raw);
    let val: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if let Some(err) = val.pointer("/error/message").and_then(Value::as_str) {
        return Err(PortError::Backend(format!("Aria2 拒绝任务：{err}")));
    }
    let gid = val.get("result").and_then(Value::as_str).unwrap_or("ok");
    Ok(format!("已推送至 Aria2（GID: {gid}）"))
}

fn aria2_list_active(endpoint: &str, secret: &str) -> Result<Vec<RemoteTaskInfo>> {
    let mut params: Vec<Value> = Vec::new();
    if !secret.trim().is_empty() {
        params.push(json!(format!("token:{}", secret.trim())));
    }
    let body = json!({
        "jsonrpc": "2.0",
        "id": "cinema-list",
        "method": "aria2.tellActive",
        "params": params
    })
    .to_string();
    let resp = agent()
        .post(endpoint)
        .set("Content-Type", "application/json")
        .send_string(&body)
        .map_err(|e| PortError::Backend(format!("查询 Aria2 失败：{e}")))?;
    let mut raw = String::new();
    let _ = resp.into_reader().take(1024 * 1024).read_to_string(&mut raw);
    let val: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let mut out = Vec::new();
    if let Some(arr) = val.get("result").and_then(Value::as_array) {
        for item in arr {
            let gid = item.get("gid").and_then(Value::as_str).unwrap_or("").to_owned();
            let total = item
                .get("totalLength")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            let done = item
                .get("completedLength")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            let speed = item
                .get("downloadSpeed")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let name = item
                .pointer("/files/0/path")
                .and_then(Value::as_str)
                .and_then(|p| p.rsplit(['/', '\\']).next())
                .filter(|s| !s.is_empty())
                .unwrap_or(&gid)
                .to_owned();
            out.push(RemoteTaskInfo {
                id: gid,
                name,
                progress_pct: if total > 0.0 {
                    (done / total * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                },
                state: item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("active")
                    .to_owned(),
                speed_bps: speed,
            });
        }
    }
    Ok(out)
}
