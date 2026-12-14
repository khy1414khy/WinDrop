//! WinUSB driver for Realtek Jaguar USB radios.
//! Register sequences and PHY tables follow Linux v6.19 drivers/net/wireless/realtek/rtw88.
//! Both bundled 8051 images come from linux-firmware/rtw88 and are covered by
//! assets/firmware/LICENCE.rtlwifi_firmware.txt. The 8821A IQK mailbox format
//! comes from Realtek PHYDM halrf_iqk_8821a_ce.c.
mod channel;
mod chip;
mod driver;
mod efuse;
mod error;
mod firmware;
pub mod io;
mod iqk;
mod mac;
mod packets;
mod power_index;
mod regs;
mod tables;
pub mod usb;
pub use chip::Chip;
pub use driver::{PhyConfig, Rtl8812auPhy};
pub use error::{DriverError, Result};
