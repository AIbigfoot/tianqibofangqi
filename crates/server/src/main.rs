//! AI Cinema 无头服务端入口（适合群晖/威联通/Linux NAS 与 Docker 部署）。
//!
//! 环境变量：
//! - `CINEMA_DATA_DIR`：元数据与 `cinema.db` 目录（默认 `./data`）
//! - `CINEMA_BIND`：监听地址（默认 `0.0.0.0`）
//! - `CINEMA_PORT`：监听端口（默认 `8765`）
//! - `CINEMA_PIN`：可选 4~8 位访问配对 PIN（留空则局域网直连）

use std::path::PathBuf;

use cinema_server::{start_server, LanServerConfig};

fn main() {
    let data_dir = std::env::var("CINEMA_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("./data"));
    let bind_addr = std::env::var("CINEMA_BIND").unwrap_or_else(|_| "0.0.0.0".into());
    let port: u16 = std::env::var("CINEMA_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8765);
    let pin = std::env::var("CINEMA_PIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let cfg = LanServerConfig {
        bind_addr: bind_addr.clone(),
        port,
        pin: pin.clone(),
        data_dir: data_dir.clone(),
        allow_remote: false,
    };

    if let Ok(db) = cinema_infra::db::Database::open(cfg.db_path()) {
        let _ = db.migrate();
    }

    match start_server(cfg, None) {
        Ok(handle) => {
            println!("AI Cinema Server v1.0.0 已启动");
            println!("  数据目录: {}", data_dir.display());
            println!("  监听地址: {}:{}", bind_addr, handle.port);
            println!("  手机/平板访问: {}", handle.lan_url());
            if pin.is_some() {
                println!("  访问鉴权: 已启用 PIN 保护");
            }
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
        Err(e) => {
            eprintln!("启动失败：{e}");
            std::process::exit(1);
        }
    }
}
