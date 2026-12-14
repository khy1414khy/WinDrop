//! Cross-chipset `RadioPhy` conformance suite.
//!
//! Every hardware backend runs [`assert_driver_conformance`] against its mock transport, so a
//! new or changed chipset cannot reintroduce one of the eight bug classes in [`Contract`].
//! The suite only uses the `RadioPhy` trait; it needs no knowledge of the chipset.
//!
//! The radio must be initialized and tuned on entry. On return the original MAC address is
//! restored, RSSI reports are enabled, no RX block-ack agreement is left behind, and the
//! radio is tuned to channel 6 at 20 MHz.

use crate::{ChannelWidth, PhyError, RadioPhy, TxRate};
use std::fmt;

/// Locally administered unicast address that every backend must accept.
pub const LOCAL_UNICAST_MAC: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
/// Addresses that can never be a local station address.
pub const INVALID_LOCAL_MACS: [[u8; 6]; 3] = [[0; 6], [0x01, 0x02, 0x03, 0x04, 0x05, 0x06], [0xff; 6]];
/// Primary channel and width pairs outside WinDrop's channel plan for every chipset.
pub const INVALID_TUNINGS: [(u8, ChannelWidth); 6] = [
    (6, ChannelWidth::Bw80),
    (0, ChannelWidth::Bw20),
    (14, ChannelWidth::Bw40),
    (38, ChannelWidth::Bw20),
    (165, ChannelWidth::Bw80),
    (255, ChannelWidth::Bw20),
];
/// Frame lengths below the shortest 802.11 MPDU (a 10-byte ACK or CTS).
pub const UNDERSIZED_FRAME_LENS: [usize; 3] = [0, 1, 9];

const BA_PEER: [u8; 6] = [0x02, 0xba, 0x00, 0x00, 0x00, 0x01];
const AWDL_BSSID: [u8; 6] = [0x00, 0x25, 0x00, 0xff, 0x94, 0x73];

/// The historical hardware bug classes, one per `RadioPhy` contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Contract {
    /// `mac_addr()` is a non-zero unicast address after initialization.
    MacIdentity,
    /// `set_mac_addr` rejects the zero address and group addresses without side effects.
    MacValidation,
    /// A locally administered address is accepted and the original address can be restored.
    MacRoundTrip,
    /// `set_rx_rssi(false)` and `set_rx_rssi(true)` both succeed.
    RxRssiToggle,
    /// `set_channel_width` rejects pairs outside the channel plan or above `max_width`.
    ChannelValidation,
    /// A valid retune after a rejected one brings TX and RX back.
    RetuneRecovery,
    /// `tx` rejects empty and undersized frames with `InvalidFrame` and stays usable.
    TxFrameValidation,
    /// `start_rx_ba` succeeds exactly when `supports_hw_ba` is advertised.
    BlockAckCapability,
}

/// One broken contract and what the backend did instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub contract: Contract,
    pub detail: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.contract, self.detail)
    }
}

/// Run every contract and panic with the full list of violations.
#[track_caller]
pub fn assert_driver_conformance<P: RadioPhy>(phy: &mut P) {
    let violations = driver_conformance_violations(phy);
    if !violations.is_empty() {
        let list: Vec<String> = violations.iter().map(|v| format!("  - {v}")).collect();
        panic!("RadioPhy conformance failed ({} violation(s)):\n{}", violations.len(), list.join("\n"));
    }
}

/// Run every contract and return the violations instead of panicking.
pub fn driver_conformance_violations<P: RadioPhy>(phy: &mut P) -> Vec<Violation> {
    let mut suite = Suite { phy, violations: Vec::new() };
    suite.mac_identity();
    suite.mac_validation();
    suite.mac_round_trip();
    suite.rx_rssi_toggle();
    suite.channel_validation_and_recovery();
    suite.tx_frame_validation();
    suite.block_ack_capability();
    suite.violations
}

fn valid_local_mac(mac: [u8; 6]) -> bool {
    mac != [0; 6] && mac[0] & 1 == 0
}

fn mac_text(mac: [u8; 6]) -> String {
    mac.map(|b| format!("{b:02x}")).join(":")
}

fn width_rank(width: ChannelWidth) -> u8 {
    match width {
        ChannelWidth::Bw20 => 0,
        ChannelWidth::Bw40 => 1,
        ChannelWidth::Bw80 => 2,
    }
}

/// Broadcast vendor-specific action frame from `source`, valid on every backend at 6 Mbit/s.
fn action_frame(source: [u8; 6]) -> [u8; 28] {
    let mut frame = [0; 28];
    frame[0] = 0xd0;
    frame[4..10].fill(0xff);
    frame[10..16].copy_from_slice(&source);
    frame[16..22].copy_from_slice(&AWDL_BSSID);
    frame[24..].copy_from_slice(&[0x7f, 0x00, 0x17, 0xf2]);
    frame
}

struct Suite<'a, P: RadioPhy> {
    phy: &'a mut P,
    violations: Vec<Violation>,
}

impl<P: RadioPhy> Suite<'_, P> {
    fn fail(&mut self, contract: Contract, detail: String) {
        self.violations.push(Violation { contract, detail });
    }

    fn mac_identity(&mut self) {
        let mac = self.phy.mac_addr();
        if !valid_local_mac(mac) {
            self.fail(Contract::MacIdentity, format!("mac_addr() is {}, not a non-zero unicast address", mac_text(mac)));
        }
    }

    fn mac_validation(&mut self) {
        for invalid in INVALID_LOCAL_MACS {
            let before = self.phy.mac_addr();
            let accepted = self.phy.set_mac_addr(invalid).is_ok();
            let after = self.phy.mac_addr();
            if accepted {
                self.fail(Contract::MacValidation, format!("set_mac_addr accepted {}", mac_text(invalid)));
                // Keep the remaining checks on a usable address.
                let _ = self.phy.set_mac_addr(before);
            } else if after != before {
                self.fail(
                    Contract::MacValidation,
                    format!("rejected {} changed mac_addr() from {} to {}", mac_text(invalid), mac_text(before), mac_text(after)),
                );
            }
        }
    }

    fn mac_round_trip(&mut self) {
        let original = self.phy.mac_addr();
        let mut local = LOCAL_UNICAST_MAC;
        if local == original {
            local[5] ^= 1;
        }
        match self.phy.set_mac_addr(local) {
            Err(e) => self.fail(Contract::MacRoundTrip, format!("set_mac_addr rejected {}: {e}", mac_text(local))),
            Ok(()) if self.phy.mac_addr() != local => self.fail(
                Contract::MacRoundTrip,
                format!("mac_addr() is {} after setting {}", mac_text(self.phy.mac_addr()), mac_text(local)),
            ),
            Ok(()) => {}
        }
        if !valid_local_mac(original) {
            // Reported as MacIdentity; there is no valid address to restore.
            return;
        }
        match self.phy.set_mac_addr(original) {
            Err(e) => self.fail(Contract::MacRoundTrip, format!("restoring {} failed: {e}", mac_text(original))),
            Ok(()) if self.phy.mac_addr() != original => self.fail(
                Contract::MacRoundTrip,
                format!("mac_addr() is {} after restoring {}", mac_text(self.phy.mac_addr()), mac_text(original)),
            ),
            Ok(()) => {}
        }
    }

    fn rx_rssi_toggle(&mut self) {
        // Repeat each state: a backend may only touch hardware on a change.
        for enabled in [false, false, true, true] {
            if let Err(e) = self.phy.set_rx_rssi(enabled) {
                self.fail(Contract::RxRssiToggle, format!("set_rx_rssi({enabled}) failed: {e}"));
            }
        }
    }

    fn expect_rejected_tuning(&mut self, channel: u8, width: ChannelWidth) {
        match self.phy.set_channel_width(channel, width) {
            Err(PhyError::InvalidChannel(ch, w)) if (ch, w) == (channel, width) => {}
            Err(e) => self.fail(
                Contract::ChannelValidation,
                format!("channel {channel} {width:?} failed with `{e}` instead of InvalidChannel({channel}, {width:?})"),
            ),
            Ok(()) => self.fail(Contract::ChannelValidation, format!("set_channel_width accepted channel {channel} {width:?}")),
        }
    }

    /// A valid retune must work after a rejected one, and traffic must flow again.
    fn expect_recovery(&mut self, channel: u8, width: ChannelWidth) {
        if let Err(e) = self.phy.set_channel_width(channel, width) {
            self.fail(Contract::RetuneRecovery, format!("valid retune to channel {channel} {width:?} failed: {e}"));
            return;
        }
        let frame = action_frame(self.phy.mac_addr());
        match self.phy.tx(&frame, TxRate::Ofdm6M) {
            Ok(()) | Err(PhyError::Busy) => {}
            Err(e) => self.fail(Contract::RetuneRecovery, format!("tx after retune to channel {channel} {width:?} failed: {e}")),
        }
        if let Err(e) = self.phy.rx() {
            self.fail(Contract::RetuneRecovery, format!("rx after retune to channel {channel} {width:?} failed: {e}"));
        }
    }

    fn channel_validation_and_recovery(&mut self) {
        let caps = self.phy.capabilities();
        for (channel, width) in INVALID_TUNINGS {
            self.expect_rejected_tuning(channel, width);
        }
        self.expect_recovery(6, ChannelWidth::Bw20);

        // The cached channel must not hide the state left by a rejected request.
        self.expect_rejected_tuning(6, ChannelWidth::Bw80);
        self.expect_recovery(6, ChannelWidth::Bw20);

        // Widths above the advertised maximum are invalid for this backend.
        let top = width_rank(caps.max_width);
        if top < width_rank(ChannelWidth::Bw40) {
            self.expect_rejected_tuning(6, ChannelWidth::Bw40);
        }
        if caps.supports_5ghz {
            if top < width_rank(ChannelWidth::Bw80) {
                self.expect_rejected_tuning(149, ChannelWidth::Bw80);
            }
            self.expect_rejected_tuning(0, ChannelWidth::Bw20);
            self.expect_recovery(149, caps.max_width);
            self.expect_rejected_tuning(165, ChannelWidth::Bw80);
        }
        self.expect_recovery(6, ChannelWidth::Bw20);
    }

    fn tx_frame_validation(&mut self) {
        let frame = action_frame(self.phy.mac_addr());
        for len in UNDERSIZED_FRAME_LENS {
            match self.phy.tx(&frame[..len], TxRate::Ofdm6M) {
                Err(PhyError::InvalidFrame(n)) if n == len => {}
                Err(e) => self.fail(
                    Contract::TxFrameValidation,
                    format!("{len}-byte frame failed with `{e}` instead of InvalidFrame({len})"),
                ),
                Ok(()) => self.fail(Contract::TxFrameValidation, format!("tx accepted a {len}-byte frame")),
            }
        }
        match self.phy.tx(&frame, TxRate::Ofdm6M) {
            Ok(()) | Err(PhyError::Busy) => {}
            Err(e) => self.fail(Contract::TxFrameValidation, format!("valid frame after rejected frames failed: {e}")),
        }
    }

    fn block_ack_capability(&mut self) {
        if !self.phy.capabilities().supports_hw_ba {
            if self.phy.start_rx_ba(BA_PEER, 0, 0x100, 64, false).is_ok() {
                self.fail(
                    Contract::BlockAckCapability,
                    "start_rx_ba succeeded although supports_hw_ba is false".into(),
                );
            }
            // Teardown without an agreement may be a no-op or an error, never a panic.
            let _ = self.phy.stop_rx_ba(BA_PEER, 0);
        } else {
            // The second round fails when teardown leaves the agreement or its peer behind.
            for round in 1..=2 {
                if let Err(e) = self.phy.start_rx_ba(BA_PEER, 0, 0x100, 64, false) {
                    self.fail(Contract::BlockAckCapability, format!("start_rx_ba failed in round {round}: {e}"));
                }
                if let Err(e) = self.phy.stop_rx_ba(BA_PEER, 0) {
                    self.fail(Contract::BlockAckCapability, format!("stop_rx_ba failed in round {round}: {e}"));
                }
            }
        }
        let frame = action_frame(self.phy.mac_addr());
        match self.phy.tx(&frame, TxRate::Ofdm6M) {
            Ok(()) | Err(PhyError::Busy) => {}
            Err(e) => self.fail(Contract::BlockAckCapability, format!("tx after the block-ack check failed: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RadioCapabilities, RxFrame, validate_channel_width};
    use ChannelWidth::{Bw20, Bw40, Bw80};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Fault {
        None,
        ZeroFactoryMac,
        MulticastFactoryMac,
        AcceptsInvalidMac,
        RejectedMacClobbersAddress,
        IgnoresMacWrite,
        RssiDisableFails,
        AcceptsInvalidChannel,
        TransportErrorForInvalidChannel,
        AcceptsWidthAboveMaximum,
        StuckAfterRejectedTuning,
        AcceptsUndersizedFrame,
        WrongErrorForUndersizedFrame,
        UndersizedFramePoisonsTx,
        SilentBlockAck,
        AdvertisedBlockAckFails,
        LeakedBlockAckAgreement,
    }

    struct FakePhy {
        caps: RadioCapabilities,
        fault: Fault,
        mac: [u8; 6],
        tuned: Option<(u8, ChannelWidth)>,
        stuck: bool,
        rx_rssi: bool,
        agreements: Vec<([u8; 6], u8)>,
        sent: usize,
    }

    impl FakePhy {
        fn new(supports_5ghz: bool, max_width: ChannelWidth, supports_hw_ba: bool, fault: Fault) -> Self {
            let mac = match fault {
                Fault::ZeroFactoryMac => [0; 6],
                Fault::MulticastFactoryMac => [0x01, 0xe0, 0x4c, 1, 2, 3],
                _ => [0x00, 0xe0, 0x4c, 1, 2, 3],
            };
            Self {
                caps: RadioCapabilities { supports_5ghz, max_width, supports_hw_ba, max_tx_rate: None },
                fault,
                mac,
                tuned: Some((6, Bw20)),
                stuck: false,
                rx_rssi: true,
                agreements: Vec::new(),
                sent: 0,
            }
        }

        fn dual_band(fault: Fault) -> Self {
            let hw_ba = matches!(fault, Fault::AdvertisedBlockAckFails | Fault::LeakedBlockAckAgreement);
            Self::new(true, Bw80, hw_ba, fault)
        }
    }

    impl RadioPhy for FakePhy {
        fn capabilities(&self) -> RadioCapabilities {
            self.caps
        }
        fn mac_addr(&self) -> [u8; 6] {
            self.mac
        }
        fn start_rx_ba(&mut self, peer: [u8; 6], tid: u8, _: u16, _: u16, _: bool) -> Result<(), PhyError> {
            match self.fault {
                Fault::SilentBlockAck => return Ok(()),
                Fault::AdvertisedBlockAckFails => return Err(PhyError::Transport("no BA CAM".into())),
                _ if !self.caps.supports_hw_ba => return Err(PhyError::Unsupported),
                _ => {}
            }
            if self.agreements.contains(&(peer, tid)) {
                return Err(PhyError::Transport("agreement already installed".into()));
            }
            self.agreements.push((peer, tid));
            Ok(())
        }
        fn stop_rx_ba(&mut self, peer: [u8; 6], tid: u8) -> Result<(), PhyError> {
            if !self.caps.supports_hw_ba {
                return Err(PhyError::Unsupported);
            }
            if self.fault != Fault::LeakedBlockAckAgreement {
                self.agreements.retain(|a| *a != (peer, tid));
            }
            Ok(())
        }
        fn tx(&mut self, frame: &[u8], _: TxRate) -> Result<(), PhyError> {
            if self.stuck || self.tuned.is_none() {
                return Err(PhyError::NotReady);
            }
            if frame.len() < 10 {
                match self.fault {
                    Fault::AcceptsUndersizedFrame => {}
                    Fault::WrongErrorForUndersizedFrame => return Err(PhyError::Transport("short write".into())),
                    Fault::UndersizedFramePoisonsTx => {
                        self.stuck = true;
                        return Err(PhyError::InvalidFrame(frame.len()));
                    }
                    _ => return Err(PhyError::InvalidFrame(frame.len())),
                }
            }
            self.sent += 1;
            Ok(())
        }
        fn rx(&mut self) -> Result<Option<RxFrame>, PhyError> {
            if self.stuck || self.tuned.is_none() {
                return Err(PhyError::NotReady);
            }
            Ok(None)
        }
        fn set_rx_rssi(&mut self, enabled: bool) -> Result<(), PhyError> {
            if self.fault == Fault::RssiDisableFails && !enabled {
                return Err(PhyError::Transport("PPDU status register write failed".into()));
            }
            self.rx_rssi = enabled;
            Ok(())
        }
        fn set_channel(&mut self, channel: u8) -> Result<(), PhyError> {
            self.set_channel_width(channel, Bw20)
        }
        fn set_channel_width(&mut self, channel: u8, width: ChannelWidth) -> Result<(), PhyError> {
            let in_plan = validate_channel_width(channel, width).is_ok();
            let above_maximum = width_rank(width) > width_rank(self.caps.max_width);
            let valid = in_plan
                && (!above_maximum || self.fault == Fault::AcceptsWidthAboveMaximum)
                && (channel <= 14 || self.caps.supports_5ghz);
            if !valid {
                match self.fault {
                    Fault::AcceptsInvalidChannel => {}
                    Fault::TransportErrorForInvalidChannel => return Err(PhyError::Transport("RF write failed".into())),
                    Fault::StuckAfterRejectedTuning => {
                        self.stuck = true;
                        return Err(PhyError::InvalidChannel(channel, width));
                    }
                    _ => return Err(PhyError::InvalidChannel(channel, width)),
                }
            }
            self.tuned = Some((channel, width));
            Ok(())
        }
        fn set_mac_addr(&mut self, mac: [u8; 6]) -> Result<(), PhyError> {
            if !valid_local_mac(mac) {
                match self.fault {
                    Fault::AcceptsInvalidMac => {}
                    Fault::RejectedMacClobbersAddress => {
                        self.mac = [0x02, 0, 0, 0, 0, 0x99];
                        return Err(PhyError::Transport("invalid local MAC".into()));
                    }
                    _ => return Err(PhyError::Transport("invalid local MAC".into())),
                }
            }
            if self.fault != Fault::IgnoresMacWrite {
                self.mac = mac;
            }
            Ok(())
        }
    }

    fn contracts(phy: &mut FakePhy) -> Vec<Contract> {
        let mut found: Vec<Contract> = driver_conformance_violations(phy).iter().map(|v| v.contract).collect();
        found.dedup();
        found
    }

    #[test]
    fn conformant_radios_pass_for_every_capability_combination() {
        for (supports_5ghz, max_width) in [(false, Bw20), (false, Bw40), (true, Bw40), (true, Bw80)] {
            for supports_hw_ba in [false, true] {
                let mut phy = FakePhy::new(supports_5ghz, max_width, supports_hw_ba, Fault::None);
                let original = phy.mac;
                assert_driver_conformance(&mut phy);
                // The suite leaves the radio in its documented final state.
                assert_eq!((phy.mac, phy.tuned, phy.rx_rssi), (original, Some((6, Bw20)), true));
                assert!(phy.agreements.is_empty());
                assert!(phy.sent > 0);
            }
        }
    }

    #[test]
    fn each_bug_class_is_reported_under_its_own_contract() {
        use Contract::*;
        for (fault, expected) in [
            (Fault::ZeroFactoryMac, MacIdentity),
            (Fault::MulticastFactoryMac, MacIdentity),
            (Fault::AcceptsInvalidMac, MacValidation),
            (Fault::RejectedMacClobbersAddress, MacValidation),
            (Fault::IgnoresMacWrite, MacRoundTrip),
            (Fault::RssiDisableFails, RxRssiToggle),
            (Fault::AcceptsInvalidChannel, ChannelValidation),
            (Fault::TransportErrorForInvalidChannel, ChannelValidation),
            (Fault::StuckAfterRejectedTuning, RetuneRecovery),
            (Fault::AcceptsUndersizedFrame, TxFrameValidation),
            (Fault::WrongErrorForUndersizedFrame, TxFrameValidation),
            (Fault::UndersizedFramePoisonsTx, TxFrameValidation),
            (Fault::SilentBlockAck, BlockAckCapability),
            (Fault::AdvertisedBlockAckFails, BlockAckCapability),
            (Fault::LeakedBlockAckAgreement, BlockAckCapability),
        ] {
            let found = contracts(&mut FakePhy::dual_band(fault));
            assert!(found.contains(&expected), "{fault:?} reported {found:?}");
        }
    }

    #[test]
    fn widths_above_the_advertised_maximum_must_be_rejected() {
        for (supports_5ghz, max_width) in [(false, Bw20), (true, Bw20), (true, Bw40)] {
            let mut phy = FakePhy::new(supports_5ghz, max_width, false, Fault::AcceptsWidthAboveMaximum);
            assert_eq!(contracts(&mut phy), [Contract::ChannelValidation]);
        }
    }

    #[test]
    fn a_backend_without_a_mac_accessor_is_not_conformant() {
        struct NoAccessor(FakePhy);
        impl RadioPhy for NoAccessor {
            fn tx(&mut self, frame: &[u8], rate: TxRate) -> Result<(), PhyError> { self.0.tx(frame, rate) }
            fn rx(&mut self) -> Result<Option<RxFrame>, PhyError> { self.0.rx() }
            fn set_channel(&mut self, channel: u8) -> Result<(), PhyError> { self.0.set_channel(channel) }
            fn set_mac_addr(&mut self, mac: [u8; 6]) -> Result<(), PhyError> { self.0.set_mac_addr(mac) }
        }
        let violations = driver_conformance_violations(&mut NoAccessor(FakePhy::new(false, Bw20, false, Fault::None)));
        assert_eq!(violations[0].contract, Contract::MacIdentity);
        assert!(violations[0].to_string().contains("00:00:00:00:00:00"));
    }

    #[test]
    #[should_panic(expected = "MacValidation: set_mac_addr accepted 01:02:03:04:05:06")]
    fn assertion_lists_every_violation() {
        assert_driver_conformance(&mut FakePhy::dual_band(Fault::AcceptsInvalidMac));
    }
}
