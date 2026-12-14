//! Realtek RTL8812BU / RTL8822BU 유저모드 WinUSB 드라이버. 지원하는 USB ID는 [`RTL8822BU_USB_IDS`]에 있다.
//!
//! Linux `rtw88` 기반 초기화 코드는 전원을 켠 후 DDMA로 3081 펌웨어를 다운로드한다.
//! TRX/FIFO/LLT를 초기화한 후 efuse를 읽고 MAC/BB/AGC/RF 테이블(2T2R)을 적용한다.
//! 드라이버는 `nusb`를 통해 promiscuous RX와 raw TX를 제공한다. 채널 폭은 2.4 GHz에서 최대 40 MHz,
//! 5 GHz에서 최대 80 MHz다.

pub mod driver;
pub mod efuse;
pub mod error;
pub mod firmware;
pub mod io;
pub mod mac;
pub mod phy;
mod power;
pub mod regs;
pub mod rx;
pub mod tables;
pub mod tx;
pub mod usb;

pub use driver::{DEFAULT_CHANNEL, PhyConfig, Rtl8812buPhy, RxStats};
pub use efuse::Efuse;
pub use error::{DriverError, Result};
pub use firmware::Firmware;
pub use tables::{DrvCond, Rtw8822bTables};
pub use usb::{RTL8822BU_PIDS, RTL8822BU_USB_IDS, RTL_VID, UsbSpeed, UsbTransport};
