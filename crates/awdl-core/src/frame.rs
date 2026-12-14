//! Raw 802.11 MAC frames, without a capture header or FCS.

use radio_phy::VhtProfile;

use crate::tlv::{
    Arpa, ChannelSequence, DataPathState, ElectionParamsV2, HtCapabilities, SyncParams, Tlv, Version,
    VhtCapabilities,
};
use crate::{APPLE_OUI, AWDL_BSSID, AWDL_CHANNEL, MacAddr, WireError, read};

const ACTION: u8 = 0xd0;
const BLOCK_ACK_REQ: u8 = 0x84;
const DATA: u8 = 0x08;
const QOS_DATA: u8 = 0x88;
const AWDL_TYPE: u8 = 0x08;
const VENDOR_CATEGORY: u8 = 127;
const BLOCK_ACK_CATEGORY: u8 = 3;
const REQUEST_DECLINED: u16 = 37;
pub(crate) const MAC_HEADER_LEN: usize = 24;
// Largest MPDU supported by the VHT radio, minus the FCS stripped on RX.
const MAX_MPDU_LEN_NO_FCS: usize = 11_454 - 4;
const LLC_SNAP: [u8; 8] = [0xaa, 0xaa, 0x03, APPLE_OUI[0], APPLE_OUI[1], APPLE_OUI[2], 0x08, 0x00];
const DATA_MAGIC: [u8; 2] = 0x0403_u16.to_le_bytes();
const IPV6_ETHERTYPE: [u8; 2] = 0x86dd_u16.to_be_bytes();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ActionKind {
    Psf = 0,
    Mif = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionTx {
    pub mac_sequence: u16,
    pub phy_tx_us: u32,
    pub target_tx_us: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionFrame {
    pub kind: ActionKind,
    pub destination: MacAddr,
    pub source: MacAddr,
    pub compatibility_version: u8,
    pub tx: ActionTx,
    pub tlvs: Vec<Tlv>,
}

impl ActionFrame {
    /// Build a channel-6 broadcast using timing and election state from the selected master.
    pub fn always_slave(
        kind: ActionKind,
        source: MacAddr,
        tx: ActionTx,
        master_sync: &SyncParams,
        master_election: &ElectionParamsV2,
        hostname: &Arpa,
    ) -> Result<Self, WireError> {
        Self::always_slave_on_channel(kind, source, tx, master_sync, master_election, hostname, AWDL_CHANNEL)
    }

    /// Advertise local availability on `channel` while following the selected master.
    pub fn always_slave_on_channel(
        kind: ActionKind,
        source: MacAddr,
        tx: ActionTx,
        master_sync: &SyncParams,
        master_election: &ElectionParamsV2,
        hostname: &Arpa,
        channel: u8,
    ) -> Result<Self, WireError> {
        Self::always_slave_with_caps(kind, source, tx, master_sync, master_election, hostname, channel, false)
    }

    /// Advertise local availability on `channel`. When `high_throughput_vht` is true (5 GHz 80 MHz
    /// 2x2 radio with hardware Block Ack), advertise 2SS HT 40 MHz + Tag 17 VHT 80 MHz capabilities.
    #[allow(clippy::too_many_arguments)]
    pub fn always_slave_with_caps(
        kind: ActionKind,
        source: MacAddr,
        tx: ActionTx,
        master_sync: &SyncParams,
        master_election: &ElectionParamsV2,
        hostname: &Arpa,
        channel: u8,
        high_throughput_vht: bool,
    ) -> Result<Self, WireError> {
        Self::always_slave_with_vht_profile(
            kind, source, tx, master_sync, master_election, hostname, channel,
            high_throughput_vht.then_some(VhtProfile::TwoStreamLdpc),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn always_slave_with_vht_profile(
        kind: ActionKind,
        source: MacAddr,
        tx: ActionTx,
        master_sync: &SyncParams,
        master_election: &ElectionParamsV2,
        hostname: &Arpa,
        channel: u8,
        profile: Option<VhtProfile>,
    ) -> Result<Self, WireError> {
        let master = master_election.master;
        if master == source || master == [0; 6] || master[0] & 1 != 0 || master_sync.master != master {
            return Err(WireError::Invalid("selected AWDL master"));
        }
        let election = ElectionParamsV2::always_slave(
            master, master_election.master_metric, master_election.master_counter,
        );
        let mut sync = SyncParams::for_channel_with_timing(
            master, master_sync.aw_sequence, master_sync.tx_down_counter_tu,
            master_sync.aw_period_tu, master_sync.presence_mode, channel,
        );
        sync.master_channel = master_sync.master_channel;
        let ht = match profile {
            Some(VhtProfile::OneStreamBcc) => HtCapabilities::high_throughput_1ss_bcc(),
            Some(VhtProfile::TwoStreamLdpc) => HtCapabilities::high_throughput_2ss(),
            None => HtCapabilities::without_ampdu(),
        };
        let mut tlvs = vec![
            Tlv::SyncParams(sync),
            Tlv::LegacyElection(election.legacy()),
            Tlv::ChannelSequence(ChannelSequence::for_channel(channel)),
            Tlv::ElectionParamsV2(election),
            Tlv::ServiceParams([0; 9]),
            Tlv::HtCapabilities(ht),
            Tlv::Arpa(hostname.clone()),
            Tlv::DataPathState(DataPathState { awdl_address: Some(source), ..DataPathState::for_channel(channel) }),
            Tlv::Version(Version { version: 0x34, device_class: 1 }),
        ];
        if let Some(profile) = profile.filter(|_| channel > 14) {
            let vht = match profile {
                VhtProfile::OneStreamBcc => VhtCapabilities::vht80_1ss_bcc(),
                VhtProfile::TwoStreamLdpc => VhtCapabilities::vht80_2ss(),
            };
            tlvs.push(Tlv::VhtCapabilities(vht));
        }
        Ok(Self { kind, destination: [0xff; 6], source, compatibility_version: 0x10, tx, tlvs })
    }

    pub fn parse(frame: &[u8]) -> Result<Self, WireError> {
        let (mac, body) = action_body(frame)?.ok_or(WireError::NotAwdl)?;
        if mac.bssid != AWDL_BSSID
            || !body.starts_with(&[VENDOR_CATEGORY, APPLE_OUI[0], APPLE_OUI[1], APPLE_OUI[2], AWDL_TYPE])
        {
            return Err(WireError::NotAwdl);
        }
        let header = read::<16>(body, 0, "AWDL action header")?;
        let kind = match header[6] {
            0 => ActionKind::Psf,
            3 => ActionKind::Mif,
            _ => return Err(WireError::Invalid("AWDL action subtype")),
        };
        Ok(Self {
            kind,
            destination: mac.destination,
            source: mac.source,
            compatibility_version: header[5],
            tx: ActionTx {
                mac_sequence: mac.sequence,
                phy_tx_us: u32::from_le_bytes(read(&header, 8, "PHY TX timestamp")?),
                target_tx_us: u32::from_le_bytes(read(&header, 12, "target TX timestamp")?),
            },
            tlvs: Tlv::parse_all(&body[16..])?,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, WireError> {
        let mut frame = mac_header(ACTION, self.destination, self.source, AWDL_BSSID, self.tx.mac_sequence, 16);
        frame.push(VENDOR_CATEGORY);
        frame.extend(APPLE_OUI);
        frame.extend([AWDL_TYPE, self.compatibility_version, self.kind as u8, 0]);
        frame.extend(self.tx.phy_tx_us.to_le_bytes());
        frame.extend(self.tx.target_tx_us.to_le_bytes());
        for tlv in &self.tlvs {
            tlv.encode(&mut frame)?;
            check_mpdu_len(frame.len())?;
        }
        Ok(frame)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddbaRequest {
    pub destination: MacAddr,
    pub source: MacAddr,
    pub bssid: MacAddr,
    pub dialog_token: u8,
    pub parameters: u16,
    pub timeout_tu: u16,
    pub starting_sequence_control: u16,
}

impl AddbaRequest {
    pub fn amsdu_supported(&self) -> bool {
        self.parameters & 0x0001 != 0
    }

    pub fn tid(&self) -> u8 {
        ((self.parameters >> 2) & 0x0f) as u8
    }

    pub fn buffer_size(&self) -> u16 {
        (self.parameters >> 6) & 0x03ff
    }

    pub fn starting_sequence_number(&self) -> u16 {
        self.starting_sequence_control >> 4
    }
}

/// Detect a cleartext Block Ack action from any BSSID. Check its destination before replying.
pub fn detect_addba_request(frame: &[u8]) -> Result<Option<AddbaRequest>, WireError> {
    let Some((mac, body)) = action_body(frame)? else {
        return Ok(None);
    };
    if !body.starts_with(&[BLOCK_ACK_CATEGORY, 0]) {
        return Ok(None);
    }
    Ok(Some(AddbaRequest {
        destination: mac.destination,
        source: mac.source,
        bssid: mac.bssid,
        dialog_token: read::<1>(body, 2, "ADDBA dialog token")?[0],
        parameters: u16::from_le_bytes(read(body, 3, "ADDBA parameters")?),
        timeout_tu: u16::from_le_bytes(read(body, 5, "ADDBA timeout")?),
        starting_sequence_control: u16::from_le_bytes(read(body, 7, "ADDBA starting sequence")?),
    }))
}

pub fn build_addba_decline(request: &AddbaRequest, mac_sequence: u16) -> Vec<u8> {
    let mut frame = mac_header(ACTION, request.source, request.destination, request.bssid, mac_sequence, 9);
    frame.extend([BLOCK_ACK_CATEGORY, 1, request.dialog_token]);
    frame.extend(REQUEST_DECLINED.to_le_bytes());
    // Preserve the policy and TID, with a zero buffer size and A-MSDU cleared.
    frame.extend((request.parameters & 0x003e).to_le_bytes());
    frame.extend(request.timeout_tu.to_le_bytes());
    frame
}

/// Build an Immediate Block Ack ADDBA Response (status = 0 Success).
/// Returns `(encoded_frame, agreed_buffer_size)`.
pub fn build_addba_accept(
    request: &AddbaRequest,
    mac_sequence: u16,
    max_buffer_size: u16,
    allow_amsdu: bool,
) -> (Vec<u8>, u16) {
    let cap = max_buffer_size.clamp(1, crate::reorder::MAX_BA_WIN);
    let requested = request.buffer_size();
    let agreed = if requested == 0 { cap } else { requested.min(cap) };
    let amsdu_bit = u16::from(allow_amsdu && request.amsdu_supported());
    // bit 0: A-MSDU supported, bit 1: Immediate BA policy (1), bits 2..5: TID, bits 6..15: buffer size
    let params = amsdu_bit | (1 << 1) | (u16::from(request.tid()) << 2) | (agreed << 6);
    let mut frame = mac_header(ACTION, request.source, request.destination, request.bssid, mac_sequence, 9);
    frame.extend([BLOCK_ACK_CATEGORY, 1, request.dialog_token]);
    frame.extend(0u16.to_le_bytes()); // Status Code = 0 (Success)
    frame.extend(params.to_le_bytes());
    frame.extend(request.timeout_tu.to_le_bytes());
    (frame, agreed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelbaFrame {
    pub destination: MacAddr,
    pub source: MacAddr,
    pub bssid: MacAddr,
    pub tid: u8,
    pub initiator: bool,
}

/// Detect an IEEE 802.11 DELBA action frame (Category 3, Action 2).
pub fn detect_delba(frame: &[u8]) -> Result<Option<DelbaFrame>, WireError> {
    let Some((mac, body)) = action_body(frame)? else {
        return Ok(None);
    };
    if !body.starts_with(&[BLOCK_ACK_CATEGORY, 2]) {
        return Ok(None);
    }
    // The reason code follows the parameter set and is required even when unused.
    let fixed = read::<6>(body, 0, "DELBA body")?;
    let param_set = u16::from_le_bytes([fixed[2], fixed[3]]);
    Ok(Some(DelbaFrame {
        destination: mac.destination,
        source: mac.source,
        bssid: mac.bssid,
        tid: ((param_set >> 12) & 0x0f) as u8,
        initiator: (param_set & (1 << 11)) != 0,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockAckReq {
    pub destination: MacAddr,
    pub source: MacAddr,
    pub tid: u8,
    pub starting_sequence_number: u16,
}

/// Detect an IEEE 802.11 Compressed/Basic Block Ack Request control frame (`FC[0] == 0x84`).
pub fn detect_bar(frame: &[u8]) -> Result<Option<BlockAckReq>, WireError> {
    if frame.first() != Some(&BLOCK_ACK_REQ) {
        return Ok(None);
    }
    if frame.len() < 20 {
        return Err(WireError::Truncated("Block Ack Request"));
    }
    let destination: MacAddr = read(frame, 4, "BAR RA")?;
    let source: MacAddr = read(frame, 10, "BAR TA")?;
    let bar_ctrl = u16::from_le_bytes(read(frame, 16, "BAR control")?);
    // Only Basic (0) and Compressed (2) BARs use this single-TID layout.
    let bar_type = (bar_ctrl >> 1) & 0x0f;
    if bar_type != 0 && bar_type != 2 {
        return Ok(None);
    }
    if frame.len() != 20 {
        return Err(WireError::Invalid("single-TID Block Ack Request length"));
    }
    let bar_info = u16::from_le_bytes(read(frame, 18, "BAR info")?);
    Ok(Some(BlockAckReq {
        destination,
        source,
        tid: ((bar_ctrl >> 12) & 0x0f) as u8,
        starting_sequence_number: bar_info >> 4,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataFrame<'a> {
    pub destination: MacAddr,
    pub source: MacAddr,
    pub mac_sequence: u16,
    pub awdl_sequence: u16,
    pub ipv6: &'a [u8],
}

impl<'a> DataFrame<'a> {
    /// Decode ordinary or unaggregated QoS Data on the direct AWDL link.
    pub fn parse(frame: &'a [u8]) -> Result<Self, WireError> {
        if !matches!(frame.first(), Some(&DATA | &QOS_DATA)) {
            return Err(WireError::NotAwdl);
        }
        let mac = parse_mac_header(frame)?;
        if mac.bssid != AWDL_BSSID {
            return Err(WireError::NotAwdl);
        }
        if frame[0] == QOS_DATA && read::<1>(frame, MAC_HEADER_LEN, "QoS control")?[0] & 0x80 != 0 {
            return Err(WireError::Invalid("A-MSDU aggregate"));
        }
        Self::parse_payload(frame, mac)
    }

    fn parse_payload(frame: &'a [u8], mac: MacHeader) -> Result<Self, WireError> {
        let offset = data_mac_header_len(frame[0], frame[1]);
        let header = read::<16>(frame, offset, "LLC/SNAP and AWDL data header")?;
        if header[..8] != LLC_SNAP {
            return Err(WireError::NotAwdl);
        }
        if header[8..10] != DATA_MAGIC || header[14..16] != IPV6_ETHERTYPE {
            return Err(WireError::Invalid("AWDL data header or EtherType"));
        }
        let ipv6 = &frame[offset + 16..];
        let length = ipv6_length(ipv6)?;
        Ok(Self {
            destination: mac.destination,
            source: mac.source,
            mac_sequence: mac.sequence,
            awdl_sequence: u16::from_le_bytes([header[10], header[11]]),
            ipv6: &ipv6[..length],
        })
    }

    pub fn to_ethernet(self) -> Vec<u8> {
        let mut ethernet = Vec::with_capacity(14 + self.ipv6.len());
        ethernet.extend(self.destination);
        ethernet.extend(self.source);
        ethernet.extend(IPV6_ETHERTYPE);
        ethernet.extend_from_slice(self.ipv6);
        ethernet
    }
}

/// 802.11 MAC 메타데이터와 함께 디코드된 AWDL 데이터 서브프레임 묶음.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedData {
    pub destination: MacAddr,
    pub source: MacAddr,
    pub mac_sequence: u16,
    pub qos_tid: Option<u8>,
    pub frames: Vec<(MacAddr, MacAddr, Vec<u8>)>,
}

/// 일반 Data/QoS Data 프레임과 IEEE 802.11n/ac A-MSDU 집적 프레임을 모두 풀어
/// MAC 시퀀스·QoS TID 메타데이터와 함께 반환한다.
pub fn decode_data_frames_with_meta(frame: &[u8]) -> Result<DecodedData, WireError> {
    if !matches!(frame.first(), Some(&DATA | &QOS_DATA)) {
        return Err(WireError::NotAwdl);
    }
    let mac = parse_mac_header(frame)?;
    if mac.bssid != AWDL_BSSID {
        return Err(WireError::NotAwdl);
    }
    let qos = if frame[0] == QOS_DATA {
        Some(read::<1>(frame, MAC_HEADER_LEN, "QoS control")?[0])
    } else {
        None
    };
    let qos_tid = qos.map(|q| q & 0x0f);
    let is_amsdu = qos.is_some_and(|q| q & 0x80 != 0);
    if !is_amsdu {
        let data = DataFrame::parse_payload(frame, mac)?;
        return Ok(DecodedData {
            destination: data.destination,
            source: data.source,
            mac_sequence: data.mac_sequence,
            qos_tid,
            frames: vec![(data.destination, data.source, data.to_ethernet())],
        });
    }

    let offset = data_mac_header_len(frame[0], frame[1]);
    let mut rest = frame.get(offset..).ok_or(WireError::Truncated("QoS data header"))?;
    let mut out = Vec::new();
    loop {
        let header = read::<14>(rest, 0, "A-MSDU subframe header")?;
        let sub_len = usize::from(u16::from_be_bytes([header[12], header[13]]));
        if sub_len == 0 {
            return Err(WireError::Invalid("empty A-MSDU subframe"));
        }
        let (sub, tail) = rest[14..].split_at_checked(sub_len)
            .ok_or(WireError::Truncated("A-MSDU subframe payload"))?;
        if sub.starts_with(&LLC_SNAP) {
            let awdl = read::<16>(sub, 0, "AWDL data header")?;
            if awdl[8..10] == DATA_MAGIC && awdl[14..16] == IPV6_ETHERTYPE {
                let ipv6 = &sub[16..];
                let len = ipv6_length(ipv6)?;
                let dst = read(&header, 0, "A-MSDU destination")?;
                let src = read(&header, 6, "A-MSDU source")?;
                let mut eth = Vec::with_capacity(14 + len);
                eth.extend(dst);
                eth.extend(src);
                eth.extend(IPV6_ETHERTYPE);
                eth.extend_from_slice(&ipv6[..len]);
                out.push((dst, src, eth));
            }
        }
        let size = 14 + sub_len;
        let padding = size.next_multiple_of(4) - size;
        // Some capture paths retain the final subframe's full alignment padding.
        if tail.is_empty() || tail.len() == padding {
            break;
        }
        rest = tail.get(padding..).ok_or(WireError::Truncated("A-MSDU padding"))?;
    }
    if out.is_empty() {
        return Err(WireError::NotAwdl);
    }
    Ok(DecodedData {
        destination: mac.destination,
        source: mac.source,
        mac_sequence: mac.sequence,
        qos_tid,
        frames: out,
    })
}

/// 일반 Data/QoS Data 프레임과 IEEE 802.11n/ac A-MSDU 집적 프레임을 모두 풀어
/// `(destination, source, ethernet_ipv6)` 목록으로 반환한다.
pub fn decode_data_frames(frame: &[u8]) -> Result<Vec<(MacAddr, MacAddr, Vec<u8>)>, WireError> {
    Ok(decode_data_frames_with_meta(frame)?.frames)
}

/// Encapsulate Ethernet II IPv6. Minimum-size Ethernet padding is removed.
pub fn encapsulate_ethernet(
    ethernet: &[u8],
    mac_sequence: u16,
    awdl_sequence: u16,
) -> Result<Vec<u8>, WireError> {
    let mut frame = Vec::new();
    encapsulate_ethernet_into(ethernet, mac_sequence, awdl_sequence, &mut frame)?;
    Ok(frame)
}

/// Encode one frame into reusable storage. Validation precedes any buffer mutation.
pub fn encapsulate_ethernet_into(
    ethernet: &[u8], mac_sequence: u16, awdl_sequence: u16, frame: &mut Vec<u8>,
) -> Result<(), WireError> {
    let destination = read(ethernet, 0, "Ethernet destination")?;
    let source = read(ethernet, 6, "Ethernet source")?;
    if read::<2>(ethernet, 12, "EtherType")? != IPV6_ETHERTYPE {
        return Err(WireError::Invalid("EtherType"));
    }
    let ipv6 = &ethernet[14..];
    let length = ipv6_length(ipv6)?;
    if (length != ipv6.len() && ethernet.len() != 60) || length > 2304 - 16 {
        return Err(WireError::Invalid("AWDL IPv6 payload length"));
    }

    frame.clear();
    frame.reserve(MAC_HEADER_LEN + 16 + length);
    write_mac_header(frame, DATA, destination, source, AWDL_BSSID, mac_sequence);
    frame.extend(LLC_SNAP);
    frame.extend(DATA_MAGIC);
    frame.extend(awdl_sequence.to_le_bytes());
    frame.extend([0, 0]);
    frame.extend(IPV6_ETHERTYPE);
    frame.extend_from_slice(&ipv6[..length]);
    Ok(())
}

fn ipv6_length(packet: &[u8]) -> Result<usize, WireError> {
    let header = read::<40>(packet, 0, "IPv6 header")?;
    if header[0] >> 4 != 6 {
        return Err(WireError::Invalid("IPv6 version"));
    }
    let length = 40 + usize::from(u16::from_be_bytes([header[4], header[5]]));
    if packet.len() < length {
        return Err(WireError::Truncated("IPv6 payload"));
    }
    Ok(length)
}

struct MacHeader {
    destination: MacAddr,
    source: MacAddr,
    bssid: MacAddr,
    sequence: u16,
}

fn check_mpdu_len(len: usize) -> Result<(), WireError> {
    if len > MAX_MPDU_LEN_NO_FCS {
        return Err(WireError::Invalid("802.11 MPDU length"));
    }
    Ok(())
}

fn parse_mac_header(frame: &[u8]) -> Result<MacHeader, WireError> {
    check_mpdu_len(frame.len())?;
    let header = read::<MAC_HEADER_LEN>(frame, 0, "802.11 MAC header")?;
    if header[1] & 0x47 != 0 || header[22] & 0x0f != 0 {
        return Err(WireError::Invalid("protected, fragmented, or infrastructure 802.11 frame"));
    }
    Ok(MacHeader {
        destination: read(&header, 4, "802.11 destination")?,
        source: read(&header, 10, "802.11 source")?,
        bssid: read(&header, 16, "802.11 BSSID")?,
        sequence: u16::from_le_bytes([header[22], header[23]]) >> 4,
    })
}

fn action_body(frame: &[u8]) -> Result<Option<(MacHeader, &[u8])>, WireError> {
    if frame.first() != Some(&ACTION) {
        return Ok(None);
    }
    let mac = parse_mac_header(frame)?;
    let offset = MAC_HEADER_LEN + if frame[1] & 0x80 != 0 { 4 } else { 0 };
    let body = frame.get(offset..).ok_or(WireError::Truncated("802.11 action header"))?;
    Ok(Some((mac, body)))
}

fn mac_header(kind: u8, destination: MacAddr, source: MacAddr, bssid: MacAddr, sequence: u16, body_len: usize) -> Vec<u8> {
    let mut frame = Vec::with_capacity(MAC_HEADER_LEN + body_len);
    write_mac_header(&mut frame, kind, destination, source, bssid, sequence);
    frame
}

fn write_mac_header(frame: &mut Vec<u8>, kind: u8, destination: MacAddr, source: MacAddr, bssid: MacAddr, sequence: u16) {
    frame.extend([kind, 0, 0, 0]);
    frame.extend(destination);
    frame.extend(source);
    frame.extend(bssid);
    frame.extend(((sequence & 0x0fff) << 4).to_le_bytes());
}

/// Minimum MAC header length for the frame control bytes, excluding FCS and the frame body.
pub fn min_mac_header_len(frame: &[u8]) -> usize {
    match frame {
        [fc, flags, ..] if fc & 0x0c == 0x00 => MAC_HEADER_LEN + if flags & 0x80 != 0 { 4 } else { 0 },
        [fc, flags, ..] if fc & 0x0c == 0x08 => data_mac_header_len(*fc, *flags),
        [fc, ..] if fc & 0x0c == 0x04 && !matches!(fc >> 4, 0xc | 0xd) => 16,
        _ => 10, // The shortest raw frames are ACK and CTS.
    }
}

pub(crate) fn data_mac_header_len(first: u8, flags: u8) -> usize {
    let addresses = MAC_HEADER_LEN + if flags & 3 == 3 { 6 } else { 0 };
    if first & 0x80 != 0 {
        addresses + 2 + if flags & 0x80 != 0 { 4 } else { 0 }
    } else {
        addresses
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DST: MacAddr = [2, 1, 2, 3, 4, 5];
    const SRC: MacAddr = [2, 6, 7, 8, 9, 10];

    fn aggregate_header() -> Vec<u8> {
        let mut frame = mac_header(QOS_DATA, DST, SRC, AWDL_BSSID, 4095, 0);
        frame[1] |= 0x80;
        frame.extend([0x85, 0]); // A-MSDU, TID 5
        frame.extend([0; 4]); // HT Control
        frame
    }

    fn subframe(payload: &[u8]) -> Vec<u8> {
        let mut sub = DST.to_vec();
        sub.extend(SRC);
        sub.extend(u16::try_from(payload.len()).unwrap().to_be_bytes());
        sub.extend_from_slice(payload);
        sub
    }

    fn ipv6_subframe() -> Vec<u8> {
        let mut payload = LLC_SNAP.to_vec();
        payload.extend(DATA_MAGIC);
        payload.extend([0; 4]);
        payload.extend(IPV6_ETHERTYPE);
        let mut ipv6 = [0; 40];
        ipv6[0] = 0x60;
        payload.extend(ipv6);
        subframe(&payload)
    }

    #[test]
    fn aggregate_requires_complete_padding_headers_and_payloads() {
        let sub = ipv6_subframe();
        let mut frame = aggregate_header();
        frame.extend(&sub);
        let first_end = frame.len();
        frame.extend([0; 2]); // 14-byte header + 56-byte payload requires two bytes between subframes.
        frame.extend(&sub);

        for end in 0..frame.len() {
            let result = decode_data_frames_with_meta(&frame[..end]);
            if end == first_end || end == first_end + 2 {
                assert_eq!(result.unwrap().frames.len(), 1);
            } else {
                assert!(result.is_err(), "accepted incomplete aggregate at byte {end}");
            }
        }
        let decoded = decode_data_frames_with_meta(&frame).unwrap();
        assert_eq!((decoded.mac_sequence, decoded.qos_tid), (4095, Some(5)));
        assert_eq!(decoded.frames.len(), 2);
        assert_eq!(decoded.frames[0], decoded.frames[1]);
    }

    #[test]
    fn short_unrelated_msdu_does_not_hide_a_following_ipv6_packet() {
        let mut frame = aggregate_header();
        let other = subframe(&[0xaa, 0xaa, 3, 0, 0, 0, 0x08, 0x06]);
        frame.extend(other);
        frame.extend([0; 2]);
        frame.extend(ipv6_subframe());
        let frames = decode_data_frames(&frame).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!((frames[0].0, frames[0].1), (DST, SRC));
        assert_eq!(&frames[0].2[12..15], &[0x86, 0xdd, 0x60]);

        for short in [&[][..], &LLC_SNAP[..]] {
            let mut invalid = aggregate_header();
            invalid.extend(subframe(short));
            assert!(decode_data_frames(&invalid).is_err());
        }
    }

    #[test]
    fn delba_requires_both_reason_code_bytes() {
        let mut frame = mac_header(ACTION, DST, SRC, AWDL_BSSID, 0, 0);
        frame.extend([BLOCK_ACK_CATEGORY, 2, 0, 0x58, 37, 0]);
        for end in MAC_HEADER_LEN + 2..frame.len() {
            assert_eq!(detect_delba(&frame[..end]), Err(WireError::Truncated("DELBA body")));
        }
        let delba = detect_delba(&frame).unwrap().unwrap();
        assert_eq!((delba.tid, delba.initiator), (5, true));
    }

    #[test]
    fn basic_and_compressed_bar_require_a_complete_single_tid_record() {
        for control in [0u16, 4] {
            let mut bar = vec![0; 20];
            bar[0] = BLOCK_ACK_REQ;
            bar[16..18].copy_from_slice(&(0x5000 | control).to_le_bytes());
            bar[18..].copy_from_slice(&0xfff0u16.to_le_bytes());
            assert!(detect_bar(&bar[..19]).is_err());
            let parsed = detect_bar(&bar).unwrap().unwrap();
            assert_eq!((parsed.tid, parsed.starting_sequence_number), (5, 4095));
            bar.push(0);
            assert!(detect_bar(&bar).is_err());
        }
    }

    #[test]
    fn action_encode_and_decode_enforce_the_fcs_stripped_mpdu_limit() {
        let version = Tlv::Version(Version { version: 0x34, device_class: 1 });
        let mut action = ActionFrame {
            kind: ActionKind::Mif,
            destination: DST,
            source: SRC,
            compatibility_version: 0x10,
            tx: ActionTx { mac_sequence: 1, phy_tx_us: 0, target_tx_us: 0 },
            tlvs: vec![version.clone(); (MAX_MPDU_LEN_NO_FCS - MAC_HEADER_LEN - 16) / 5],
        };
        let mut encoded = action.encode().unwrap();
        assert_eq!(encoded.len(), MAX_MPDU_LEN_NO_FCS);
        assert_eq!(ActionFrame::parse(&encoded).unwrap(), action);
        encoded.push(0); // TLV parsing alone would accept this as trailing padding.
        assert_eq!(ActionFrame::parse(&encoded), Err(WireError::Invalid("802.11 MPDU length")));
        action.tlvs.push(version);
        assert_eq!(action.encode(), Err(WireError::Invalid("802.11 MPDU length")));
    }
}
