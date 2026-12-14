//! Windows 10 네이티브 UI 및 BLE 통합 크레이트.
//!
//! - BLE 광고 감지(AirDrop 발견 신호 → AWDL 깨우기)
//! - Start Menu AUMID 바로가기 + Toast 알림(수락/거절)
//! - 고해상도 waitable timer
//! - 안전한 저장 경로 해석 및 파일명 충돌 처리
//! - 메모리 합성 알림음, 시작 프로그램 등록, 탐색기 폴더 열기

pub mod autostart;
mod ble;
mod save_dir;
pub mod sound;
mod timer;
mod toast;

pub use ble::{BleWakeupEvent, parse_apple_airdrop_ble};
pub use save_dir::{SaveDir, is_bidi_control, sanitize_file_name, unique_path};
pub use toast::{Decision, build_toast_xml, escape_xml};

#[cfg(windows)]
pub use ble::{BleAirDropAdvertiser, BleDiscoveryWatcher};
#[cfg(windows)]
pub use timer::HighResTimer;
#[cfg(windows)]
pub use toast::{
    ToastPrompter, ensure_start_menu_shortcut, ensure_start_menu_shortcut_with_icon,
    prompt_accept_dialog,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[cfg(windows)]
    #[error("Windows API error: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;
