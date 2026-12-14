//! RTL8811CU / RTL8821CU WinUSB radio. Linux v6.12 rtw88, one RF path.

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

pub use driver::{DEFAULT_CHANNEL, PhyConfig, Rtl8821cuPhy, RxStats};
pub use efuse::Efuse;
pub use error::{DriverError, Result};
pub use firmware::Firmware;
pub use tables::{DrvCond, Rtw8821cTables};
pub use usb::{RTL_VID, RTL8821CU_PIDS, RTL8821CU_USB_IDS, UsbSpeed, UsbTransport};
