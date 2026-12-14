use radio_phy::PhyError;
use thiserror::Error;

/// 드라이버 내부 오류.
#[derive(Debug, Error)]
pub enum DriverError {
    /// The frame has not been submitted and can be retried.
    #[error("bulk OUT queue full or endpoint recovering")]
    TxQueueFull,
    #[error("no matching RTL8812BU/RTL8822BU USB device found")]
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
    #[error("tables: {0}")]
    Tables(String),
    #[error("unsupported channel {0} / width {1:?}")]
    InvalidChannel(u8, radio_phy::ChannelWidth),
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
    fn reports_unavailable_devices_and_failed_transfers_to_radio_callers() {
        for error in [DriverError::DeviceNotFound, DriverError::Disconnected] {
            assert!(matches!(PhyError::from(error), PhyError::NotReady));
        }
        let error = DriverError::Transfer("short bulk OUT".into());
        let detail = error.to_string();
        assert!(matches!(PhyError::from(error), PhyError::Transport(message) if message == detail));
    }

    #[test]
    fn invalid_tuning_reports_the_channel_and_width() {
        use radio_phy::ChannelWidth::Bw80;
        let error = DriverError::InvalidChannel(6, Bw80);
        assert!(matches!(PhyError::from(error), PhyError::InvalidChannel(6, Bw80)));
    }
}
