//! Realtek RTL8188CU (`0BDA:8176`) 유저모드 WinUSB 드라이버.
//!
//! 순수 Rust + `nusb` 로 펌웨어 다운로드, 데이터 기반 초기화 테이블, 2.4GHz 채널 튜닝,
//! promiscuous RX 및 raw 802.11 주입을 구현하고 [`radio_phy::RadioPhy`] 로 노출한다.

pub mod chip;
pub mod driver;
pub mod error;
pub mod firmware;
pub mod init_table;
pub mod io;
pub mod phy;
pub mod regs;
pub mod rx;
pub mod tx;
pub mod usb;

pub use chip::{ChipCut, ChipRevision, ChipType, ChipVendor};
pub use driver::{DEFAULT_CHANNEL, FirmwareSource, PhyConfig, Rtl8188cuPhy, RxStats};
pub use error::{DriverError, Result};
pub use firmware::{Firmware, FirmwareHeader, FwDownloadConfig};
pub use init_table::{InitOp, InitTable};
pub use usb::{RTL8188CU_PID, RTL8188CU_USB_IDS, RTL_VID, UsbTransport};
