//! Shared hardware abstraction seam (`RadioPhy`) for WinDrop.

use thiserror::Error;

pub mod conformance;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ChannelWidth {
    #[default]
    Bw20,
    Bw40,
    Bw80,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RadioCapabilities {
    pub supports_5ghz: bool,
    pub max_width: ChannelWidth,
    pub supports_hw_ba: bool,
    /// Optional ceiling for adaptive TX rate selection.
    pub max_tx_rate: Option<TxRate>,
}

/// VHT80 profiles supported by the AWDL frame encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VhtProfile {
    OneStreamBcc,
    TwoStreamLdpc,
}

/// Requested 802.11 transmit rate. Each backend determines which rates it supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxRate {
    Ofdm6M,
    Ofdm12M,
    Ofdm24M,
    Ofdm54M,
    HtMcs0,
    HtMcs7,
    /// HT MCS index, channel width (20 or 40 MHz), and guard interval.
    Mcs { mcs: u8, width: ChannelWidth, short_gi: bool },
}

/// Raw 802.11 frame and timing metadata from the receiving backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RxFrame {
    /// Raw 802.11 MAC frame bytes (without FCS).
    pub payload: Vec<u8>,
    /// Low 32 bits of the TSF in microseconds. Zero can occur at wraparound.
    pub tsf_us: u32,
    /// Monotonic receive time in microseconds on this backend's host clock.
    pub host_us: u64,
    /// Received signal strength in dBm. Backends use zero for missing RSSI.
    pub rssi_dbm: i8,
    /// Primary channel at reception. Queued frames can predate the last retune.
    pub channel: u8,
    /// Raw receive-rate code from the hardware descriptor, when available.
    pub rx_rate: Option<u8>,
}

#[derive(Debug, Error)]
pub enum PhyError {
    #[error("unsupported radio capability")]
    Unsupported,
    #[error("transmit path busy; frame not submitted")]
    Busy,
    #[error("USB or transport error: {0}")]
    Transport(String),
    #[error("device not ready or disconnected")]
    NotReady,
    #[error("invalid frame length: {0}")]
    InvalidFrame(usize),
    #[error("unsupported primary channel {0} for {1:?}")]
    InvalidChannel(u8, ChannelWidth),
}

/// Check a primary channel and width against WinDrop's 2.4/5 GHz channel plan.
pub fn validate_channel_width(channel: u8, width: ChannelWidth) -> Result<(), PhyError> {
    let valid = match channel {
        1..=13 => width != ChannelWidth::Bw80,
        14 | 165 => width == ChannelWidth::Bw20,
        36..=64 | 100..=144 => channel.is_multiple_of(4),
        149..=161 => (channel - 149).is_multiple_of(4),
        _ => false,
    };
    if valid { Ok(()) } else { Err(PhyError::InvalidChannel(channel, width)) }
}

/// USB interface classes that cannot be WLAN functions on the supported dongles.
pub const NON_WLAN_USB_CLASSES: [u8; 7] = [0x01, 0x02, 0x03, 0x08, 0x09, 0x0E, 0xE0];

/// Prefer vendor-specific interfaces. An explicit WLAN interface must never fall back to a sibling.
pub fn select_wlan_interface_candidates(ifaces: &[(u8, u8)], preferred: Option<u8>) -> Vec<u8> {
    let allowed = |class: u8| !NON_WLAN_USB_CLASSES.contains(&class);
    if let Some(mi) = preferred {
        if ifaces.is_empty() || ifaces.iter().any(|&(n, class)| n == mi && allowed(class)) {
            return vec![mi];
        }
        return Vec::new();
    }
    if ifaces.is_empty() {
        return vec![0];
    }
    let mut out: Vec<u8> = Vec::new();
    let vendor = ifaces.iter().filter(|&&(_, class)| class == 0xFF);
    let rest = ifaces.iter().filter(|&&(_, class)| class != 0xFF && allowed(class));
    for &(n, _) in vendor.chain(rest) {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// Hardware-independent 802.11 monitor/injection boundary.
pub trait RadioPhy: Send {
    /// Optional outbound TCP flight budget, in full-sized local TCP segments.
    fn outbound_tcp_segment_limit(&self) -> Option<usize> { None }

    fn capabilities(&self) -> RadioCapabilities {
        RadioCapabilities::default()
    }

    fn vht_profile(&self) -> Option<VhtProfile> { None }

    /// Local MAC address programmed for hardware auto-ACK.
    /// Hardware backends must override this; the all-zero default fails the conformance suite.
    fn mac_addr(&self) -> [u8; 6] {
        [0; 6]
    }

    /// Program the recipient agreement before accepting the peer's ADDBA request.
    fn start_rx_ba(&mut self, _peer: [u8; 6], _tid: u8, _ssn: u16, _window: u16, _amsdu: bool) -> Result<(), PhyError> {
        Err(PhyError::Unsupported)
    }

    /// Release the recipient agreement for this peer and TID.
    fn stop_rx_ba(&mut self, _peer: [u8; 6], _tid: u8) -> Result<(), PhyError> {
        Err(PhyError::Unsupported)
    }

    /// Check hardware liveness independently of received traffic.
    /// Backends without a hardware probe return success.
    fn health_check(&mut self) -> Result<(), PhyError> {
        Ok(())
    }

    /// One-line hardware diagnostic snapshot for the periodic status log.
    /// Callers must keep this off the TX/RX hot path; backends format read errors into the string.
    fn diag_summary(&mut self) -> Option<String> {
        None
    }

    /// Submit a raw 802.11 MAC frame without FCS. A successful submission does not confirm delivery.
    /// On `PhyError::Busy`, the frame was not submitted and can be retried.
    fn tx(&mut self, frame: &[u8], rate: TxRate) -> Result<(), PhyError>;

    /// Non-blocking poll for the next received 802.11 frame.
    fn rx(&mut self) -> Result<Option<RxFrame>, PhyError>;

    /// Allow the backend to skip optional RSSI reports when the caller only needs frames.
    fn set_rx_rssi(&mut self, _enabled: bool) -> Result<(), PhyError> { Ok(()) }

    /// Tune radio to the specified 802.11 channel (e.g., 6).
    fn set_channel(&mut self, channel: u8) -> Result<(), PhyError>;

    /// Validate the primary channel and width against WinDrop's 2.4/5 GHz channel plan.
    /// The default implementation tunes only the primary channel.
    /// Drivers that program a channel width override this method.
    fn set_channel_width(&mut self, channel: u8, width: ChannelWidth) -> Result<(), PhyError> {
        validate_channel_width(channel, width)?;
        self.set_channel(channel)
    }

    /// Configure the local MAC address for hardware auto-ACK.
    fn set_mac_addr(&mut self, mac: [u8; 6]) -> Result<(), PhyError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_capabilities_are_2ghz_20mhz_without_hardware_block_ack() {
        let caps = RadioCapabilities::default();
        assert_eq!(caps.max_width, ChannelWidth::Bw20);
        assert!(!caps.supports_5ghz);
        assert!(!caps.supports_hw_ba);
    }

    #[test]
    fn default_tuning_validates_before_changing_the_primary_channel() {
        struct ChannelOnly(u8);
        impl RadioPhy for ChannelOnly {
            fn set_channel(&mut self, channel: u8) -> Result<(), PhyError> {
                self.0 = channel;
                Ok(())
            }
            fn tx(&mut self, _: &[u8], _: TxRate) -> Result<(), PhyError> { unreachable!() }
            fn rx(&mut self) -> Result<Option<RxFrame>, PhyError> { unreachable!() }
            fn set_mac_addr(&mut self, _: [u8; 6]) -> Result<(), PhyError> { unreachable!() }
        }
        use ChannelWidth::*;
        let mut radio = ChannelOnly(6);
        assert_eq!(radio.diag_summary(), None);
        for (channel, width) in [
            (1, Bw20), (11, Bw40), (14, Bw20), (44, Bw80),
            (144, Bw80), (161, Bw40), (165, Bw20),
        ] {
            radio.set_channel_width(channel, width).unwrap();
            assert_eq!(radio.0, channel);
        }
        for (channel, width) in [
            (0, Bw20), (6, Bw80), (14, Bw40), (38, Bw20),
            (68, Bw20), (150, Bw20), (165, Bw80), (255, Bw20),
        ] {
            assert!(matches!(
                radio.set_channel_width(channel, width),
                Err(PhyError::InvalidChannel(ch, w)) if (ch, w) == (channel, width)
            ));
            assert_eq!(radio.0, 165);
        }
    }
}
