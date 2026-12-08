//! 跨平台系统抽象边界（Step 6 · v1.0.0）。
//!
//! 统一封装 Windows / macOS / Linux 平台差异，确保后续移植 macOS (Metal/VideoToolbox)
//! 与 Linux (VA-API/VDPAU) 时业务层与 UI 层无需修改代码。

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlatformInfo {
    pub(crate) os: String,
    pub(crate) arch: String,
    pub(crate) version: String,
    pub(crate) hwdec_recommended: String,
    pub(crate) keyring_backend: String,
}

/// 返回当前运行平台能力与推荐硬件解码策略。
pub(crate) fn current_platform_info() -> PlatformInfo {
    #[cfg(target_os = "windows")]
    let (hwdec, keyring) = ("auto-safe (D3D11VA / NVDEC)", "Windows Credential Manager");

    #[cfg(target_os = "macos")]
    let (hwdec, keyring) = ("videotoolbox-copy (Metal)", "macOS Keychain");

    #[cfg(target_os = "linux")]
    let (hwdec, keyring) = ("vaapi-copy / nvdec-copy", "Secret Service (libsecret)");

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    let (hwdec, keyring) = ("auto-safe", "OS Keyring");

    PlatformInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        version: "1.0.0".to_string(),
        hwdec_recommended: hwdec.to_string(),
        keyring_backend: keyring.to_string(),
    }
}
