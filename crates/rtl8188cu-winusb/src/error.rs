use radio_phy::PhyError;
use thiserror::Error;

use crate::firmware::FirmwareError;
use crate::init_table::InitTableError;

/// 드라이버 내부 오류.
#[derive(Debug, Error)]
pub enum DriverError {
    #[error("bulk OUT queue full")]
    TxQueueFull,
    #[error("RTL8188CU (VID 0x0BDA, PID 0x8176) not found")]
    DeviceNotFound,
    #[error("USB error: {0}")]
    Usb(String),
    #[error("USB transfer error: {0}")]
    Transfer(String),
    #[error("device disconnected")]
    Disconnected,
    #[error("timeout: {0}")]
    Timeout(&'static str),
    #[error("firmware: {0}")]
    Firmware(#[from] FirmwareError),
    #[error("init table: {0}")]
    InitTable(#[from] InitTableError),
    #[error("unsupported 2.4GHz channel {0}")]
    InvalidChannel(u8),
    #[error("invalid local MAC address")]
    InvalidMac,
    #[error("invalid RF path {0}")]
    InvalidRfPath(usize),
    #[error("invalid TX frame length {0}")]
    InvalidFrame(usize),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DriverError>;

impl From<DriverError> for PhyError {
    fn from(e: DriverError) -> Self {
        match e {
            DriverError::TxQueueFull => PhyError::Busy,
            DriverError::Disconnected | DriverError::DeviceNotFound => PhyError::NotReady,
            DriverError::InvalidChannel(ch) => PhyError::InvalidChannel(ch, radio_phy::ChannelWidth::Bw20),
            DriverError::InvalidFrame(n) => PhyError::InvalidFrame(n),
            other => PhyError::Transport(other.to_string()),
        }
    }
}
