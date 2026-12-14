//! AWDL wire codecs, availability-window timing, and test radios.

pub mod frame;
pub mod phy;
pub mod reorder;
pub mod timing;
pub mod tlv;

pub use frame::{
    ActionFrame, ActionKind, ActionTx, AddbaRequest, BlockAckReq, DataFrame, DecodedData, DelbaFrame,
    build_addba_accept, build_addba_decline, decode_data_frames, decode_data_frames_with_meta,
    detect_addba_request, detect_bar, detect_delba, encapsulate_ethernet, encapsulate_ethernet_into,
};
pub use phy::{PcapReplayPhy, SimPhy};
pub use reorder::{BaReorderBuffer, MAX_BA_WIN};
pub use timing::{AwSchedule, ClockSynchronizer, TxWindow};
pub use tlv::{
    Arpa, ChannelSequence, DataPathState, ElectionParamsV2, HtCapabilities, SyncParams, Tlv, Version,
    VhtCapabilities,
};

pub type MacAddr = [u8; 6];

pub const APPLE_OUI: [u8; 3] = [0x00, 0x17, 0xf2];
pub const AWDL_BSSID: MacAddr = [0x00, 0x25, 0x00, 0xff, 0x94, 0x73];
pub const AWDL_CHANNEL: u8 = 6;
pub const AW_PERIOD_TU: u16 = 16;
pub const TU_US: u64 = 1_024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    #[error("truncated {0}")]
    Truncated(&'static str),
    #[error("invalid or unsupported {0}")]
    Invalid(&'static str),
    #[error("frame is not AWDL")]
    NotAwdl,
}

fn read<const N: usize>(bytes: &[u8], offset: usize, field: &'static str) -> Result<[u8; N], WireError> {
    bytes
        .get(offset..offset + N)
        .and_then(|part| part.try_into().ok())
        .ok_or(WireError::Truncated(field))
}
