//! MediaTek MT7612U / MT7662U 유저모드 WinUSB 드라이버. 지원하는 USB ID 는 [`MT7612U_USB_IDS`] 에 있다.
//!
//! Linux `mt76x2u` 를 따라 전원을 켠 뒤 ROM patch(`mt7662_rom_patch.bin`)와 MCU 펌웨어
//! (`mt7662.bin`)를 FCE DMA 로 내려받고, EEPROM 을 읽어 MAC/BBP 를 초기화한 다음 monitor RX 필터와
//! raw TX 로 [`radio_phy::RadioPhy`] 를 제공한다. 채널 폭은 2.4 GHz 에서 최대 40 MHz,
//! 5 GHz 에서 최대 80 MHz 다.

pub mod driver;
pub mod eeprom;
pub mod error;
pub mod firmware;
pub mod io;
pub mod mac;
pub mod mcu;
pub mod phy;
pub mod regs;
pub mod rx;
pub mod tx;
pub mod usb;

pub use driver::{DEFAULT_CHANNEL, FirmwareSource, Mt7612uPhy, PhyConfig, RxStats, SUPPORTED_CHIPS};
pub use eeprom::Eeprom;
pub use error::{DriverError, Result};
pub use firmware::{FIRMWARE_FILE, FirmwareSet, ROM_PATCH_FILE};
pub use usb::{MEDIATEK_VID, MT7612U_USB_IDS, UsbTransport, is_supported};
