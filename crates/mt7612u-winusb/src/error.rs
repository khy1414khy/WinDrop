//! 드라이버 내부 오류와 `radio_phy::PhyError` 변환.

use radio_phy::{ChannelWidth, PhyError};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DriverError {
    /// The frame has not been submitted and can be retried.
    #[error("bulk OUT queue full or endpoint recovering")]
    TxQueueFull,
    #[error("no matching MT7612U/MT7662U USB device found")]
    DeviceNotFound,
    #[error("USB error: {0}")]
    Usb(String),
    #[error("USB transfer error: {0}")]
    Transfer(String),
    #[error("device disconnected or USB endpoint unavailable")]
    Disconnected,
    #[error("timeout: {0}")]
    Timeout(String),
    #[error("firmware: {0}")]
    Firmware(String),
    #[error("MCU: {0}")]
    Mcu(String),
    #[error("unsupported channel {0} / width {1:?}")]
    InvalidChannel(u8, ChannelWidth),
    #[error("invalid TX frame length {0}")]
    InvalidFrame(usize),
    #[error("unsupported configuration: {0}")]
    Unsupported(String),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DriverError>;

impl From<DriverError> for PhyError {
    fn from(e: DriverError) -> Self {
        match e {
            DriverError::TxQueueFull => PhyError::Busy,
            DriverError::Disconnected | DriverError::DeviceNotFound => PhyError::NotReady,
            DriverError::InvalidFrame(n) => PhyError::InvalidFrame(n),
            DriverError::InvalidChannel(ch, width) => PhyError::InvalidChannel(ch, width),
            other => PhyError::Transport(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_driver_errors_to_radio_errors() {
        assert!(matches!(PhyError::from(DriverError::TxQueueFull), PhyError::Busy));
        for e in [DriverError::DeviceNotFound, DriverError::Disconnected] {
            assert!(matches!(PhyError::from(e), PhyError::NotReady));
        }
        assert!(matches!(PhyError::from(DriverError::InvalidFrame(3)), PhyError::InvalidFrame(3)));
        assert!(matches!(
            PhyError::from(DriverError::InvalidChannel(6, ChannelWidth::Bw80)),
            PhyError::InvalidChannel(6, ChannelWidth::Bw80)
        ));
        let e = DriverError::Mcu("seq 3".into());
        let text = e.to_string();
        assert!(matches!(PhyError::from(e), PhyError::Transport(t) if t == text));
    }
}
