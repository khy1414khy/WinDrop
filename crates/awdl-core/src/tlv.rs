//! AWDL TLVs use a one-byte tag and a little-endian 16-bit value length.

use crate::{AW_PERIOD_TU, AWDL_CHANNEL, MacAddr, WireError, read};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    /// Major and minor version in the upper and lower nibbles.
    pub version: u8,
    pub device_class: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ChannelEncoding {
    Simple = 0,
    Legacy = 1,
    OperatingClass = 3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSequence {
    pub encoding: ChannelEncoding,
    pub duplicate_count: u8,
    pub step_count: u8,
    pub fill_channel: u16,
    /// The encoded bytes in each slot. Simple encoding uses only the first byte.
    pub slots: [[u8; 2]; 16],
}

impl ChannelSequence {
    pub fn channel_6() -> Self {
        Self::for_channel(AWDL_CHANNEL)
    }

    pub fn channel_149() -> Self {
        Self::for_channel(149)
    }

    pub fn for_channel(channel: u8) -> Self {
        let (encoding, class) = match channel {
            AWDL_CHANNEL => (ChannelEncoding::OperatingClass, 0x51),
            44 | 149 => (ChannelEncoding::OperatingClass, 0x80),
            _ => (ChannelEncoding::Simple, 0),
        };
        Self {
            encoding,
            duplicate_count: 0,
            step_count: 3,
            fill_channel: 0xffff,
            slots: [[channel, class]; 16],
        }
    }

    pub fn channel(&self, slot: usize) -> Option<u8> {
        let channel_offset = usize::from(self.encoding == ChannelEncoding::Legacy);
        self.slots.get(slot).map(|bytes| bytes[channel_offset])
    }

    /// 슬롯의 유효 채널 번호를 돌려준다.
    /// `fill_channel == 0xFFFF`(`AWDL_CHANSEQ_FILL_REPEAT`, 실제 iOS/macOS 기본값)이면 `0` 슬롯은
    /// 직전 비-0 슬롯 채널을 이어받고, 그 외(`fill_channel == 0`, 명시적 `CHAN_NULL`)이면 `None`을 반환한다.
    pub fn resolved_channel(&self, slot: usize) -> Option<u8> {
        if slot >= 16 {
            return None;
        }
        if let Some(ch) = self.channel(slot).filter(|&c| c != 0) {
            return Some(ch);
        }
        if self.fill_channel == 0xFFFF {
            for back in 1..16 {
                let idx = (slot + 16 - back) % 16;
                if let Some(ch) = self.channel(idx).filter(|&c| c != 0) {
                    return Some(ch);
                }
            }
        }
        None
    }

    /// AWDL `aw_sequence`와 이 TLV의 `step_count`로 현재 유효 채널을 구한다.
    pub fn channel_at_aw(&self, aw_sequence: u16) -> Option<u8> {
        let step = u32::from(self.step_count) + 1;
        let slot = ((u32::from(aw_sequence) / step) % 16) as usize;
        self.resolved_channel(slot)
    }

    fn parse(bytes: &[u8], padding: usize) -> Result<Self, WireError> {
        let header = read::<6>(bytes, 0, "channel sequence")?;
        let (encoding, width) = match header[1] {
            0 => (ChannelEncoding::Simple, 1),
            1 => (ChannelEncoding::Legacy, 2),
            3 => (ChannelEncoding::OperatingClass, 2),
            _ => return Err(WireError::Invalid("channel encoding")),
        };
        if header[0] != 15 || bytes.len() != 6 + 16 * width + padding {
            return Err(WireError::Invalid("channel sequence length"));
        }

        let mut slots = [[0; 2]; 16];
        for (slot, bytes) in slots.iter_mut().zip(bytes[6..].chunks_exact(width)) {
            slot[..width].copy_from_slice(bytes);
        }
        Ok(Self {
            encoding,
            duplicate_count: header[2],
            step_count: header[3],
            fill_channel: u16::from_le_bytes([header[4], header[5]]),
            slots,
        })
    }

    fn write(&self, bytes: &mut Vec<u8>, padding: usize) {
        bytes.extend([15, self.encoding as u8, self.duplicate_count, self.step_count]);
        bytes.extend(self.fill_channel.to_le_bytes());
        let width = if self.encoding == ChannelEncoding::Simple { 1 } else { 2 };
        for slot in self.slots {
            bytes.extend_from_slice(&slot[..width]);
        }
        bytes.resize(bytes.len() + padding, 0);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncParams {
    pub next_aw_channel: u8,
    /// Time to the next extended AW boundary, in TU.
    pub tx_down_counter_tu: u16,
    pub master_channel: u8,
    pub guard_time: u8,
    pub aw_period_tu: u16,
    pub action_period_tu: u16,
    pub flags: u16,
    pub extended_aw_tu: u16,
    pub common_aw_tu: u16,
    pub remaining_aw_tu: u16,
    pub min_extension: u8,
    pub max_multicast_extension: u8,
    pub max_unicast_extension: u8,
    pub max_action_extension: u8,
    pub master: MacAddr,
    /// Number of base AWs per extended AW.
    pub presence_mode: u8,
    pub aw_sequence: u16,
    pub ap_alignment: Option<u16>,
    pub channel_sequence: Option<ChannelSequence>,
}

impl SyncParams {
    pub fn channel_6(master: MacAddr, aw_sequence: u16, tx_down_counter_tu: u16) -> Self {
        Self::for_channel_with_timing(master, aw_sequence, tx_down_counter_tu, AW_PERIOD_TU, 4, AWDL_CHANNEL)
    }

    pub fn for_channel_with_timing(
        master: MacAddr, aw_sequence: u16, tx_down_counter_tu: u16, aw_period_tu: u16, presence_mode: u8,
        channel: u8,
    ) -> Self {
        let extended_period_tu = u32::from(aw_period_tu) * u32::from(presence_mode);
        let elapsed_tu = extended_period_tu.saturating_sub(u32::from(tx_down_counter_tu));
        let remaining_aw_tu = u32::from(aw_period_tu).saturating_sub(elapsed_tu) as u16;
        let extension = presence_mode.saturating_sub(1);
        Self {
            next_aw_channel: channel,
            tx_down_counter_tu,
            master_channel: channel,
            guard_time: 0,
            aw_period_tu,
            action_period_tu: 110,
            flags: 0x1800,
            extended_aw_tu: aw_period_tu,
            common_aw_tu: aw_period_tu,
            remaining_aw_tu,
            min_extension: extension,
            max_multicast_extension: extension,
            max_unicast_extension: extension,
            max_action_extension: extension,
            master,
            presence_mode,
            aw_sequence,
            ap_alignment: Some(aw_sequence),
            channel_sequence: Some(ChannelSequence::for_channel(channel)),
        }
    }

    fn parse(bytes: &[u8]) -> Result<Self, WireError> {
        let fixed = read::<31>(bytes, 0, "sync parameters")?;
        let field = |offset| u16::from_le_bytes([fixed[offset], fixed[offset + 1]]);
        Ok(Self {
            next_aw_channel: fixed[0],
            tx_down_counter_tu: field(1),
            master_channel: fixed[3],
            guard_time: fixed[4],
            aw_period_tu: field(5),
            action_period_tu: field(7),
            flags: field(9),
            extended_aw_tu: field(11),
            common_aw_tu: field(13),
            remaining_aw_tu: field(15),
            min_extension: fixed[17],
            max_multicast_extension: fixed[18],
            max_unicast_extension: fixed[19],
            max_action_extension: fixed[20],
            master: read(&fixed, 21, "master address")?,
            presence_mode: fixed[27],
            aw_sequence: field(29),
            ap_alignment: if bytes.len() > 31 {
                Some(u16::from_le_bytes(read(bytes, 31, "AP alignment")?))
            } else {
                None
            },
            channel_sequence: if bytes.len() > 33 {
                Some(ChannelSequence::parse(&bytes[33..], 2)?)
            } else {
                None
            },
        })
    }

    fn write(&self, bytes: &mut Vec<u8>) -> Result<(), WireError> {
        if self.channel_sequence.is_some() && self.ap_alignment.is_none() {
            return Err(WireError::Invalid("missing AP alignment"));
        }
        bytes.push(self.next_aw_channel);
        bytes.extend(self.tx_down_counter_tu.to_le_bytes());
        bytes.extend([self.master_channel, self.guard_time]);
        for field in [
            self.aw_period_tu,
            self.action_period_tu,
            self.flags,
            self.extended_aw_tu,
            self.common_aw_tu,
            self.remaining_aw_tu,
        ] {
            bytes.extend(field.to_le_bytes());
        }
        bytes.extend([
            self.min_extension,
            self.max_multicast_extension,
            self.max_unicast_extension,
            self.max_action_extension,
        ]);
        bytes.extend(self.master);
        bytes.extend([self.presence_mode, 0]);
        bytes.extend(self.aw_sequence.to_le_bytes());
        if let Some(alignment) = self.ap_alignment {
            bytes.extend(alignment.to_le_bytes());
        }
        if let Some(sequence) = &self.channel_sequence {
            sequence.write(bytes, 2);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElectionParamsV2 {
    pub master: MacAddr,
    pub sync: MacAddr,
    pub master_counter: u32,
    pub distance_to_master: u32,
    pub master_metric: u32,
    pub self_metric: u32,
    pub self_counter: u32,
}

impl ElectionParamsV2 {
    pub fn always_slave(master: MacAddr, master_metric: u32, master_counter: u32) -> Self {
        Self {
            master,
            sync: master,
            master_counter,
            distance_to_master: 1,
            master_metric,
            self_metric: 0,
            self_counter: 0,
        }
    }

    fn parse(bytes: &[u8]) -> Result<Self, WireError> {
        Ok(Self {
            master: read(bytes, 0, "election master")?,
            sync: read(bytes, 6, "election sync address")?,
            master_counter: u32::from_le_bytes(read(bytes, 12, "election master counter")?),
            distance_to_master: u32::from_le_bytes(read(bytes, 16, "election distance")?),
            master_metric: u32::from_le_bytes(read(bytes, 20, "election master metric")?),
            self_metric: u32::from_le_bytes(read(bytes, 24, "election metric")?),
            self_counter: u32::from_le_bytes(read(bytes, 36, "election counter")?),
        })
    }

    fn write(&self, bytes: &mut Vec<u8>) {
        bytes.extend(self.master);
        bytes.extend(self.sync);
        for field in [
            self.master_counter,
            self.distance_to_master,
            self.master_metric,
            self.self_metric,
            0,
            0,
            self.self_counter,
        ] {
            bytes.extend(field.to_le_bytes());
        }
    }

    pub(crate) fn legacy(self) -> [u8; 21] {
        let mut bytes = [0; 21];
        bytes[3] = self.distance_to_master.min(255) as u8;
        bytes[5..11].copy_from_slice(&self.master);
        bytes[11..15].copy_from_slice(&self.master_metric.to_le_bytes());
        bytes[15..19].copy_from_slice(&self.self_metric.to_le_bytes());
        bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataPathState {
    /// State flags other than the flags derived from the five optional fields.
    pub flags: u16,
    pub country_code: Option<[u8; 3]>,
    pub social_channels: Option<u16>,
    /// Six-byte infrastructure BSSID and two-byte channel, in wire order.
    pub infrastructure: Option<[u8; 8]>,
    pub infrastructure_address: Option<MacAddr>,
    pub awdl_address: Option<MacAddr>,
    /// Optional fields following the AWDL address, in wire order.
    pub extensions: Vec<u8>,
}

impl DataPathState {
    const OPTIONAL_FIELDS: u16 = 0x0307;

    pub fn channel_6(awdl_address: MacAddr) -> Self {
        Self { awdl_address: Some(awdl_address), ..Self::for_channel(AWDL_CHANNEL) }
    }

    pub fn for_channel(channel: u8) -> Self {
        let social_channels = match channel {
            AWDL_CHANNEL => Some(1),
            44 => Some(2),
            149 => Some(4),
            _ => None,
        };
        Self {
            flags: 0x8c20,
            country_code: Some(*b"X0\0"),
            social_channels,
            infrastructure: None,
            infrastructure_address: None,
            awdl_address: None,
            // Channel 149 uses the social-channel map extension flag.
            extensions: vec![if channel == 149 { 0x08 } else { 0 }, 0],
        }
    }

    fn parse(bytes: &[u8]) -> Result<Self, WireError> {
        let flags = u16::from_le_bytes(read(bytes, 0, "data path flags")?);
        let mut rest = &bytes[2..];
        let country_code = Self::take(&mut rest, flags, 0x0100)?;
        let social_channels = Self::take(&mut rest, flags, 0x0200)?.map(u16::from_le_bytes);
        let infrastructure = Self::take(&mut rest, flags, 0x0001)?;
        let infrastructure_address = Self::take(&mut rest, flags, 0x0002)?;
        let awdl_address = Self::take(&mut rest, flags, 0x0004)?;
        Self::validate_extensions(flags, rest)?;
        Ok(Self {
            flags: flags & !Self::OPTIONAL_FIELDS,
            country_code,
            social_channels,
            infrastructure,
            infrastructure_address,
            awdl_address,
            extensions: rest.to_vec(),
        })
    }

    fn take<const N: usize>(
        rest: &mut &[u8],
        flags: u16,
        mask: u16,
    ) -> Result<Option<[u8; N]>, WireError> {
        if flags & mask == 0 {
            return Ok(None);
        }
        let field = read(rest, 0, "data path optional field")?;
        *rest = &rest[N..];
        Ok(Some(field))
    }

    fn validate_extensions(flags: u16, mut rest: &[u8]) -> Result<(), WireError> {
        let _ = Self::take::<2>(&mut rest, flags, 0x0010)?; // UMI
        if let Some(len) = Self::take(&mut rest, flags, 0x1000)? {
            let len = usize::from(u16::from_le_bytes(len));
            rest = rest.get(len..).ok_or(WireError::Truncated("UMI options"))?;
        }
        if let Some(extended) = Self::take(&mut rest, flags, 0x8000)? {
            let extended = u16::from_le_bytes(extended);
            let _ = Self::take::<2>(&mut rest, extended, 0x0001)?; // Log trigger
            let _ = Self::take::<4>(&mut rest, extended, 0x0004)?; // RLFC
            let _ = Self::take::<12>(&mut rest, extended, 0x0040)?; // Activity counters
        }
        Ok(())
    }

    fn write(&self, bytes: &mut Vec<u8>) -> Result<(), WireError> {
        let social_channels = self.social_channels.map(u16::to_le_bytes);
        let fields: [(u16, Option<&[u8]>); 5] = [
            (0x0100, self.country_code.as_ref().map(<[_; 3]>::as_slice)),
            (0x0200, social_channels.as_ref().map(<[_; 2]>::as_slice)),
            (0x0001, self.infrastructure.as_ref().map(<[_; 8]>::as_slice)),
            (0x0002, self.infrastructure_address.as_ref().map(<[_; 6]>::as_slice)),
            (0x0004, self.awdl_address.as_ref().map(<[_; 6]>::as_slice)),
        ];
        let prefix_len = 2 + fields.iter()
            .filter_map(|(_, field)| *field)
            .map(|field| field.len())
            .sum::<usize>();
        if self.extensions.len() > usize::from(u16::MAX) - prefix_len {
            return Err(WireError::Invalid("TLV length"));
        }
        Self::validate_extensions(self.flags, &self.extensions)?;
        let flags = fields.iter().fold(self.flags & !Self::OPTIONAL_FIELDS, |flags, (mask, field)| {
            if field.is_some() { flags | mask } else { flags }
        });
        bytes.extend(flags.to_le_bytes());
        for (_, field) in fields {
            bytes.extend_from_slice(field.unwrap_or_default());
        }
        bytes.extend_from_slice(&self.extensions);
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtCapabilities {
    pub capability_info: u16,
    pub ampdu_parameters: u8,
    pub rx_mcs_mask: Vec<u8>,
}

impl HtCapabilities {
    const MCS_MASK_LEN: std::ops::RangeInclusive<usize> = 1..=4;

    /// The zero parameter byte selects the minimum exponent. ADDBA refusal
    /// prevents A-MPDU because the HT field has no aggregation-disable bit.
    pub fn without_ampdu() -> Self {
        Self {
            capability_info: 0x000c,
            ampdu_parameters: 0,
            rx_mcs_mask: vec![0xff],
        }
    }

    pub fn high_throughput_1ss_bcc() -> Self {
        let two = Self::high_throughput_2ss();
        Self {
            capability_info: two.capability_info & !(1 | (1 << 7)), // no RX LDPC or TX STBC
            rx_mcs_mask: vec![0xff],
            ..two
        }
    }

    /// 2x2 MIMO (MCS 0..15), 20/40 MHz, Short GI, LDPC, STBC, 7935B A-MSDU, 64 KB A-MPDU (4 µs spacing).
    pub fn high_throughput_2ss() -> Self {
        Self {
            // LDPC(0x0001) | 40MHz(0x0002) | SMPS_OFF(0x000c) | SGI20(0x0020) | SGI40(0x0040)
            // | TX_STBC(0x0080) | RX_STBC_1SS(0x0100) | MAX_AMSDU_7935(0x0800) = 0x09ef
            capability_info: 0x09ef,
            // max A-MPDU exponent = 3 (64 KB) | min MPDU start spacing = 5 (4 µs)
            ampdu_parameters: (5 << 2) | 3,
            rx_mcs_mask: vec![0xff, 0xff],
        }
    }
}

/// IEEE 802.11ac VHT Capabilities carried inside AWDL Tag 17 (`IEEE 802.11 Container`, Element ID 191).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VhtCapabilities {
    pub capability_info: u32,
    pub mcs_set: [u8; 8],
}

impl VhtCapabilities {
    pub fn vht80_1ss_bcc() -> Self {
        // 0xfffe enables MCS 0..9 on NSS1 only. 390 Mb/s is the long-GI maximum.
        Self {
            capability_info: Self::vht80_2ss().capability_info & !((1 << 4) | (1 << 7)),
            mcs_set: [0xfe, 0xff, 0x86, 0x01, 0xfe, 0xff, 0x86, 0x01],
        }
    }

    /// 80 MHz, 2x2 MIMO (2SS VHT MCS 0..9), Short GI 80, LDPC, STBC, 11454B MPDU, 64 KB A-MPDU.
    pub fn vht80_2ss() -> Self {
        // MAX_MPDU_11454(2) | RXLDPC(1<<4) | SGI80(1<<5) | TXSTBC(1<<7) | RXSTBC_1(1<<8)
        // | MAX_AMPDU_EXP_64K(3<<23) = 0x0180_01B2
        let capability_info = 0x0180_01B2;
        // 2SS MCS 0..9 (0xFFFA), highest data rate = 780 Mbps (0x030C)
        let mut mcs_set = [0u8; 8];
        mcs_set[0..2].copy_from_slice(&0xFFFAu16.to_le_bytes());
        mcs_set[2..4].copy_from_slice(&780u16.to_le_bytes());
        mcs_set[4..6].copy_from_slice(&0xFFFAu16.to_le_bytes());
        mcs_set[6..8].copy_from_slice(&780u16.to_le_bytes());
        Self { capability_info, mcs_set }
    }

    fn parse_container(mut rest: &[u8]) -> Result<Option<Self>, WireError> {
        let mut vht = None;
        while !rest.is_empty() {
            let [id, len] = read(rest, 0, "802.11 element header")?;
            let end = 2 + usize::from(len);
            let body = rest.get(2..end).ok_or(WireError::Truncated("802.11 element body"))?;
            rest = &rest[end..];
            if id == 191 {
                if len != 12 {
                    return Err(WireError::Invalid("VHT capabilities length"));
                }
                vht.get_or_insert(Self {
                    capability_info: u32::from_le_bytes(read(body, 0, "VHT capability info")?),
                    mcs_set: read(body, 4, "VHT MCS set")?,
                });
            }
        }
        Ok(vht)
    }

    fn write_container(&self, output: &mut Vec<u8>) {
        output.extend([191, 12]);
        output.extend(self.capability_info.to_le_bytes());
        output.extend(self.mcs_set);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arpa {
    hostname: String,
}

impl Arpa {
    /// Accept a DNS host label or its fully qualified mDNS name.
    pub fn new(hostname: &str) -> Result<Self, WireError> {
        let hostname = hostname.strip_suffix('.').unwrap_or(hostname);
        let label = match hostname.rsplit_once('.') {
            Some((label, suffix)) if suffix.eq_ignore_ascii_case("local") => label,
            _ => hostname,
        };
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err(WireError::Invalid("mDNS hostname"));
        }
        Ok(Self { hostname: label.to_owned() })
    }

    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    pub fn mdns_name(&self) -> String {
        format!("{}.local.", self.hostname)
    }

    pub fn matches_mdns_hostname(&self, hostname: &str) -> bool {
        Self::new(hostname)
            .is_ok_and(|name| self.hostname.eq_ignore_ascii_case(&name.hostname))
    }

    fn parse(bytes: &[u8]) -> Result<Self, WireError> {
        let [flags, length] = read(bytes, 0, "Arpa header")?;
        let end = 2 + usize::from(length);
        let label = bytes.get(2..end).ok_or(WireError::Truncated("Arpa label"))?;
        let suffix = &bytes[end..];
        if flags != 3
            || label.contains(&b'.')
            || !(suffix == [0xc0, 0x0c]
                || (suffix.len() == 7 && suffix[0] == 5 && suffix[6] == 0
                    && suffix[1..6].eq_ignore_ascii_case(b"local")))
        {
            return Err(WireError::Invalid("Arpa name"));
        }
        let label = std::str::from_utf8(label).map_err(|_| WireError::Invalid("Arpa label"))?;
        Self::new(label)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tlv {
    SyncParams(SyncParams),
    LegacyElection([u8; 21]),
    ServiceParams([u8; 9]),
    /// Service bitmap values and any following extension bytes, in wire order.
    ServiceParamsWithValues { header: [u8; 9], values: Vec<u8> },
    HtCapabilities(HtCapabilities),
    DataPathState(DataPathState),
    Arpa(Arpa),
    VhtCapabilities(VhtCapabilities),
    ChannelSequence(ChannelSequence),
    Version(Version),
    ElectionParamsV2(ElectionParamsV2),
}

impl Tlv {
    fn validate_service_values(header: &[u8; 9], values: &[u8]) -> Result<(), WireError> {
        let bitmap = u32::from_le_bytes([header[5], header[6], header[7], header[8]]);
        if values.len() < bitmap.count_ones() as usize {
            return Err(WireError::Truncated("service bitmap values"));
        }
        if values.len() > usize::from(u16::MAX) - header.len() {
            return Err(WireError::Invalid("TLV length"));
        }
        Ok(())
    }

    pub fn parse_all(mut bytes: &[u8]) -> Result<Vec<Self>, WireError> {
        let mut tlvs = Vec::new();
        while !bytes.is_empty() {
            if bytes.len() < 3 && bytes.iter().all(|&byte| byte == 0) {
                break;
            }
            let [tag, lo, hi] = read(bytes, 0, "TLV header")?;
            let end = 3 + usize::from(u16::from_le_bytes([lo, hi]));
            let value = bytes.get(3..end).ok_or(WireError::Truncated("TLV value"))?;
            bytes = &bytes[end..];

            let tlv = match tag {
                4 => Self::SyncParams(SyncParams::parse(value)?),
                5 => Self::LegacyElection(read(value, 0, "legacy election parameters")?),
                6 => {
                    let header = read(value, 0, "service parameters")?;
                    let values = &value[header.len()..];
                    Self::validate_service_values(&header, values)?;
                    if values.is_empty() {
                        Self::ServiceParams(header)
                    } else {
                        Self::ServiceParamsWithValues { header, values: values.to_vec() }
                    }
                }
                7 => {
                    let fixed = read::<8>(value, 0, "HT capabilities")?;
                    let mask = &value[5..value.len() - 2];
                    if !HtCapabilities::MCS_MASK_LEN.contains(&mask.len()) {
                        return Err(WireError::Invalid("HT MCS mask length"));
                    }
                    Self::HtCapabilities(HtCapabilities {
                        capability_info: u16::from_le_bytes([fixed[2], fixed[3]]),
                        ampdu_parameters: fixed[4],
                        rx_mcs_mask: mask.to_vec(),
                    })
                }
                12 => Self::DataPathState(DataPathState::parse(value)?),
                16 => Self::Arpa(Arpa::parse(value)?),
                17 => match VhtCapabilities::parse_container(value)? {
                    Some(vht) => Self::VhtCapabilities(vht),
                    None => continue,
                },
                18 => Self::ChannelSequence(ChannelSequence::parse(value, 3)?),
                21 => {
                    let [version, device_class] = read(value, 0, "version")?;
                    Self::Version(Version { version, device_class })
                }
                24 => Self::ElectionParamsV2(ElectionParamsV2::parse(value)?),
                _ => continue,
            };
            tlvs.push(tlv);
        }
        Ok(tlvs)
    }

    pub fn encode(&self, output: &mut Vec<u8>) -> Result<(), WireError> {
        let mut value = Vec::new();
        let tag = match self {
            Self::SyncParams(params) => {
                params.write(&mut value)?;
                4
            }
            Self::LegacyElection(params) => {
                value.extend(params);
                5
            }
            Self::ServiceParams(params) => {
                Self::validate_service_values(params, &[])?;
                value.extend(params);
                6
            }
            Self::ServiceParamsWithValues { header, values } => {
                Self::validate_service_values(header, values)?;
                value.extend(header);
                value.extend_from_slice(values);
                6
            }
            Self::HtCapabilities(caps) => {
                if !HtCapabilities::MCS_MASK_LEN.contains(&caps.rx_mcs_mask.len()) {
                    return Err(WireError::Invalid("HT MCS mask length"));
                }
                value.extend([0, 0]);
                value.extend(caps.capability_info.to_le_bytes());
                value.push(caps.ampdu_parameters);
                value.extend_from_slice(&caps.rx_mcs_mask);
                value.extend([0, 0]);
                7
            }
            Self::DataPathState(state) => {
                state.write(&mut value)?;
                12
            }
            Self::Arpa(arpa) => {
                value.extend([3, arpa.hostname.len() as u8]);
                value.extend_from_slice(arpa.hostname.as_bytes());
                value.extend([0xc0, 0x0c]);
                16
            }
            Self::VhtCapabilities(vht) => {
                vht.write_container(&mut value);
                17
            }
            Self::ChannelSequence(sequence) => {
                sequence.write(&mut value, 3);
                18
            }
            Self::Version(version) => {
                value.extend([version.version, version.device_class]);
                21
            }
            Self::ElectionParamsV2(params) => {
                params.write(&mut value);
                24
            }
        };
        let length = u16::try_from(value.len()).map_err(|_| WireError::Invalid("TLV length"))?;
        output.push(tag);
        output.extend(length.to_le_bytes());
        output.extend(value);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_value(tag: u8, value: &[u8]) -> Result<Vec<Tlv>, WireError> {
        let mut bytes = vec![tag];
        bytes.extend(u16::try_from(value.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(value);
        Tlv::parse_all(&bytes)
    }

    #[test]
    fn ht_mcs_mask_bounds_match_in_both_directions() {
        for len in [0, 1, 4, 5] {
            let tlv = Tlv::HtCapabilities(HtCapabilities {
                rx_mcs_mask: vec![0xff; len],
                ..HtCapabilities::without_ampdu()
            });
            let mut value = vec![0, 0, 0x0c, 0, 0];
            value.resize(value.len() + len, 0xff);
            value.extend([0; 2]);
            let mut encoded = Vec::new();
            if len == 1 || len == 4 {
                tlv.encode(&mut encoded).unwrap();
                assert_eq!(&encoded[3..], value.as_slice());
                assert_eq!(parse_value(7, &value).unwrap(), [tlv]);
            } else {
                assert!(tlv.encode(&mut encoded).is_err());
                assert!(encoded.is_empty());
                assert!(parse_value(7, &value).is_err());
            }
        }
    }

    #[test]
    fn service_parameters_preserve_bitmap_values_and_extensions() {
        let fixed = [0; 9];
        assert_eq!(parse_value(6, &fixed).unwrap(), [Tlv::ServiceParams(fixed)]);
        for (bitmap, tail) in [
            (0u32, &[0x99][..]),                          // unknown extension only
            (0x8000_0001, &[0x20, 0x40][..]),             // two service values
            (0x8000_0001, &[0x20, 0x40, 0x99, 0xaa][..]), // values and extension
        ] {
            let mut header = [0xa5; 9];
            header[5..].copy_from_slice(&bitmap.to_le_bytes());
            let mut value = header.to_vec();
            value.extend_from_slice(tail);
            let parsed = parse_value(6, &value).unwrap();
            assert_eq!(parsed, [Tlv::ServiceParamsWithValues { header, values: tail.to_vec() }]);
            let mut encoded = Vec::new();
            parsed[0].encode(&mut encoded).unwrap();
            assert_eq!(&encoded[3..], value.as_slice());
        }
    }

    #[test]
    fn service_bitmap_requires_one_byte_per_set_bit_on_read_and_write() {
        let header = [0xff; 9];
        let mut value = header.to_vec();
        value.extend([0; 31]);
        assert_eq!(parse_value(6, &value), Err(WireError::Truncated("service bitmap values")));
        value.push(0);
        assert!(parse_value(6, &value).is_ok());
        for tlv in [
            Tlv::ServiceParams(header),
            Tlv::ServiceParamsWithValues { header, values: vec![0; 31] },
        ] {
            let mut output = vec![7];
            assert_eq!(tlv.encode(&mut output), Err(WireError::Truncated("service bitmap values")));
            assert_eq!(output, [7]);
        }
    }

    #[test]
    fn data_path_extensions_check_declared_fields_and_preserve_unknown_bytes() {
        let flags = 0x9010u16;
        let mut extensions = vec![
            0x11, 0x22,             // UMI
            3, 0, 0xa1, 0xa2, 0xa3, // UMI options
            0x45, 0x80,             // log trigger, RLFC, counters and an unknown flag
        ];
        extensions.extend(1..=18);
        let required_len = extensions.len();
        extensions.extend([0xbe, 0xef]);
        let mut value = flags.to_le_bytes().to_vec();
        value.extend_from_slice(&extensions);
        let parsed = parse_value(12, &value).unwrap();
        let [Tlv::DataPathState(state)] = parsed.as_slice() else {
            panic!("missing data path state");
        };
        assert_eq!(state.extensions, extensions);

        let mut encoded = Vec::new();
        Tlv::DataPathState(state.clone()).encode(&mut encoded).unwrap();
        assert_eq!(&encoded[3..], value.as_slice());
        for cut in 0..required_len {
            assert!(parse_value(12, &value[..2 + cut]).is_err(), "accepted prefix of {cut} bytes");
            let mut truncated = state.clone();
            truncated.extensions.truncate(cut);
            let mut output = vec![7];
            assert!(Tlv::DataPathState(truncated).encode(&mut output).is_err());
            assert_eq!(output, [7]);
        }
        assert!(parse_value(12, &value[..2 + required_len]).is_ok());
        assert!(parse_value(12, &[0, 0x10, 0, 0]).is_ok()); // empty UMI options
    }

    #[test]
    fn data_path_length_limit_includes_present_fields() {
        let mut state = DataPathState::channel_6([2; 6]);
        let prefix_len = 2 + 3 + 2 + 6; // flags, country, social channels and AWDL address
        state.extensions.resize(usize::from(u16::MAX) - prefix_len, 0);
        let mut output = Vec::new();
        Tlv::DataPathState(state.clone()).encode(&mut output).unwrap();
        assert_eq!(output.len(), 3 + usize::from(u16::MAX));
        assert_eq!(&output[..3], &[12, 0xff, 0xff]);

        state.extensions.push(0);
        let mut output = vec![7];
        assert_eq!(Tlv::DataPathState(state).encode(&mut output), Err(WireError::Invalid("TLV length")));
        assert_eq!(output, [7]);
    }

    #[test]
    fn ieee_container_skips_complete_unknown_elements() {
        let unknown = [1, 1, 0xff, 2, 0];
        assert!(parse_value(17, &unknown).unwrap().is_empty());
        let caps = VhtCapabilities::vht80_2ss();
        let mut value = unknown.to_vec();
        caps.write_container(&mut value);
        value.extend(unknown);
        assert_eq!(parse_value(17, &value).unwrap(), [Tlv::VhtCapabilities(caps)]);
    }

    #[test]
    fn ieee_container_validates_elements_before_and_after_vht() {
        let mut vht = Vec::new();
        VhtCapabilities::vht80_2ss().write_container(&mut vht);
        for (invalid, expected) in [
            (&[1][..], WireError::Truncated("802.11 element header")),
            (&[1, 2, 0][..], WireError::Truncated("802.11 element body")),
            (&[191, 1, 0][..], WireError::Invalid("VHT capabilities length")),
        ] {
            assert_eq!(parse_value(17, invalid), Err(expected));
            let mut value = vht.clone();
            value.extend_from_slice(invalid);
            assert_eq!(parse_value(17, &value), Err(expected));
        }
    }
}
