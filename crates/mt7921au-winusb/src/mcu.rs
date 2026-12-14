//! mt7921u_mcu_send_message, mt76_connac2_mcu_fill_message and mt7921_mcu_parse_response.
use crate::{
    Result, error,
    firmware::{self, Region},
    put, regs,
    usb::{Io, Out},
    wire, word,
};
use radio_phy::RxFrame;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Cmd {
    Boot(u8),
    Ext(u8),
    Uni(u8),
    Ce(u8),
}

/// MCU_EXT_CMD_PROTECT_CTRL, used by mt76_connac_mcu_set_rts_thresh.
pub(crate) const PROTECT_CTRL: u8 = 0x3e;

pub(crate) struct Bus {
    pub io: Box<dyn Io>,
    seq: u8,
    pub streams: u8,
    epoch: Instant,
    queued: VecDeque<RxFrame>,
}

impl Bus {
    pub fn new(io: Box<dyn Io>) -> Self {
        Self {
            io,
            seq: 0,
            streams: 1,
            epoch: Instant::now(),
            queued: VecDeque::new(),
        }
    }

    fn submit(&mut self, cmd: Cmd, payload: &[u8]) -> Result<u8> {
        self.seq = self.seq % 15 + 1;
        let uni = matches!(cmd, Cmd::Uni(_));
        let hdr = if uni { 48 } else { 64 };
        let len = hdr + payload.len();
        if len > u16::MAX as usize {
            return Err(error("oversized MCU command"));
        }
        let mut b = vec![0; len];
        put(&mut b, 0, (0x20 << 25) | (2 << 23) | len as u32);
        put(&mut b, 4, 0x8001_0000);
        b[32..34].copy_from_slice(&((len - 32) as u16).to_le_bytes());
        b[37] = 0xa0;
        b[39] = self.seq;
        if let Cmd::Uni(cid) = cmd {
            b[34] = cid;
            b[43] = 7;
        } else {
            b[35] = 0x80;
            let (cid, ext, query) = match cmd {
                Cmd::Boot(c) => (c, 0, 3),
                Cmd::Ce(c) => (c, 0, 1),
                Cmd::Ext(c) => (0xed, c, 1),
                Cmd::Uni(_) => unreachable!(),
            };
            b[36] = cid;
            b[38] = query;
            b[41] = ext;
            b[43] = u8::from(ext != 0);
        }
        b[hdr..].copy_from_slice(payload);
        self.io.send(Out::Command, &wire::wrap(&b))?;
        Ok(self.seq)
    }

    pub fn notify(&mut self, cmd: Cmd, body: &[u8]) -> Result<()> {
        self.submit(cmd, body).map(|_| ())
    }

    pub fn command(&mut self, cmd: Cmd, body: &[u8]) -> Result<Vec<u8>> {
        let seq = self.submit(cmd, body)?;
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let Some((time, bytes)) = self.io.receive(remaining)? else {
                break;
            };
            let Some((d, p)) = wire::packet(&bytes) else {
                continue;
            };
            if !wire::is_event(d) {
                if let Some(frame) = self.decode(time, p) {
                    if self.queued.len() == 64 {
                        self.queued.pop_front();
                    }
                    self.queued.push_back(frame);
                }
                continue;
            }
            if p.len() < 32 || p[29] != seq || p[30] & 4 != 0 {
                continue;
            }
            if let Some(reply) = response(cmd, p)? {
                return Ok(reply);
            }
        }
        Err(error(format!("MCU {cmd:?} sequence {seq} timed out")))
    }

    fn decode(&self, time: Instant, bytes: &[u8]) -> Option<RxFrame> {
        wire::rx(
            bytes,
            time.saturating_duration_since(self.epoch).as_micros() as u64,
            self.streams,
        )
    }

    pub fn poll_rx(&mut self) -> Result<Option<RxFrame>> {
        if let Some(f) = self.queued.pop_front() {
            return Ok(Some(f));
        }
        for _ in 0..64 {
            let Some((time, bytes)) = self.io.receive(Duration::ZERO)? else {
                break;
            };
            if let Some(frame) = self.decode(time, &bytes) {
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }

    fn download(&mut self, regions: &[Region<'_>]) -> Result<()> {
        for r in regions {
            let mut req = [0; 12];
            put(&mut req, 0, r.addr);
            put(&mut req, 4, r.bytes.len() as u32);
            put(&mut req, 8, r.mode);
            let cid = if matches!(r.addr, 0x900000 | 0x200000) {
                5
            } else {
                1
            };
            self.command(Cmd::Boot(cid), &req)?;
            for chunk in r.bytes.chunks(4096) {
                self.io.send(Out::Data, &wire::wrap(chunk))?;
            }
        }
        Ok(())
    }

    fn load(&mut self, patch: &[Region<'_>], ram: &[Region<'_>], entry: u32) -> Result<()> {
        match self.command(Cmd::Boot(0x10), &1u32.to_le_bytes())?[0] {
            1 => {}
            2 => {
                let result = self
                    .download(patch)
                    .and_then(|()| self.command(Cmd::Boot(7), &[0; 4]));
                let release = self.command(Cmd::Boot(0x10), &[0; 4]);
                result?;
                if release?[0] != 3 {
                    return Err(error("patch semaphore release failed"));
                }
            }
            v => return Err(error(format!("patch semaphore unavailable ({v})"))),
        }
        self.download(ram)?;
        let mut start = [0; 8];
        put(&mut start, 0, u32::from(entry != 0));
        put(&mut start, 4, entry);
        self.command(Cmd::Boot(2), &start)?;
        regs::firmware_ready(&mut *self.io)
    }

    pub fn boot(&mut self) -> Result<[u8; 6]> {
        let patch = firmware::patch(firmware::PATCH)?;
        let (ram, entry) = firmware::ram(firmware::RAM)?;
        regs::dma_init(&mut *self.io)?;
        self.io.start_rx()?;
        regs::update(&mut *self.io, regs::DL, 0, 8)?;
        let result = self.load(&patch, &ram, entry);
        let clear = regs::update(&mut *self.io, regs::DL, 8, 0);
        result.and(clear)?;
        let caps = self.command(Cmd::Ce(0x8a), &[])?;
        let (mac, streams) = capabilities(&caps)?;
        self.streams = streams;
        self.command(Cmd::Ext(0x21), &[0, 1, 0, 0])?;
        let mut awake = [0; 328];
        awake[8..21].copy_from_slice(b"KeepFullPwr 1");
        self.notify(Cmd::Ce(0xca), &awake)?;
        let mut rts = [0; 12];
        rts[0] = 1;
        put(&mut rts, 4, 0x92b);
        put(&mut rts, 8, 2);
        self.command(Cmd::Ext(PROTECT_CTRL), &rts)?;
        self.command(Cmd::Ext(0x46), &[1, 0, 0, 0])?;
        // __mt7921_start: the WM keeps RF closed until it has a channel domain, and
        // per-rate power limits feed the TX power tables of both bands.
        self.notify(Cmd::Ce(SET_CHAN_DOMAIN), &channel_domain())?;
        for batch in rate_txpower() {
            self.notify(Cmd::Ce(SET_RATE_TX_POWER), &batch)?;
        }
        Ok(mac)
    }
}

const SET_CHAN_DOMAIN: u8 = 0x0f;
const SET_RATE_TX_POWER: u8 = 0x5d;
/// World regulatory alpha2, as mt76 reports before a country is known.
const ALPHA2: [u8; 2] = *b"00";
pub(crate) const CHANNELS_2G: [u8; 14] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14];
/// mt76_connac_mcu_rate_txpower_band chan_list_5ghz (20/40/80 MHz control and center channels).
pub(crate) const CHANNELS_5G: [u8; 48] = [
    36, 38, 40, 42, 44, 46, 48, 50, 52, 54, 56, 58, 60, 62, 64, 100, 102, 104, 106, 108, 110, 112,
    114, 116, 118, 120, 122, 124, 126, 128, 132, 134, 136, 138, 140, 142, 144, 149, 151, 153, 155,
    157, 159, 161, 165, 169, 173, 177,
];

/// mt76_connac_mcu_set_channel_domain: 2.4 GHz 20/40, 5 GHz up to 160 MHz, no channel flags.
pub(crate) fn channel_domain() -> Vec<u8> {
    let g2 = CHANNELS_2G;
    let g5 = CHANNELS_5G.iter().copied().filter(|&c| c % 4 == 0 || c >= 149 && c % 4 == 1);
    // 12-byte header: alpha2[4], bw_2g, bw_5g, bw_6g, pad, n_2ch, n_5ch, n_6ch, pad2.
    let mut b = vec![0; 12];
    b[..2].copy_from_slice(&ALPHA2);
    b[5] = 3;
    b[6] = 3;
    for (n, ch) in g2.into_iter().chain(g5).enumerate() {
        b.extend_from_slice(&[ch, 0, 0, 0, 0, 0, 0, 0]);
        if n < g2.len() {
            b[8] += 1;
        } else {
            b[9] += 1;
        }
    }
    b
}

/// mt76_connac_mcu_rate_txpower_band for MT7921: 8 channels per message, 161 power bytes per
/// channel. 127 means "no host limit"; the WM clamps to its eFuse/SKU tables.
pub(crate) fn rate_txpower() -> Vec<Vec<u8>> {
    let last = CHANNELS_5G[CHANNELS_5G.len() - 1];
    let mut out = Vec::new();
    for (band, list) in [(1, &CHANNELS_2G[..]), (2, &CHANNELS_5G[..])] {
        for chunk in list.chunks(8) {
            let mut b = vec![0; 44];
            b[4] = chunk.len() as u8;
            b[5] = band;
            b[6] = u8::from(chunk.contains(&last));
            b[8..10].copy_from_slice(&ALPHA2);
            for &ch in chunk {
                b.push(ch);
                b.extend_from_slice(&[127; 161]);
            }
            out.push(b);
        }
    }
    out
}

fn response(cmd: Cmd, p: &[u8]) -> Result<Option<Vec<u8>>> {
    let bad = || error(format!("invalid response to {cmd:?}"));
    let status = |v: u32| {
        if v == 0 {
            Ok(Some(Vec::new()))
        } else {
            Err(error(format!("MCU {cmd:?} returned status {v:#x}")))
        }
    };
    let eid = p[28];
    match cmd {
        Cmd::Boot(0x10) if eid == 4 => Ok(Some(vec![*p.get(32).ok_or_else(bad)?])),
        Cmd::Boot(1 | 2 | 5 | 7) if eid == 1 => status(u32::from(*p.get(32).ok_or_else(bad)?)),
        Cmd::Uni(cid) if eid == 1 => {
            let body = p.get(36..44).ok_or_else(bad)?;
            if body[0] != cid {
                return Ok(None);
            }
            status(word(body, 4))
        }
        Cmd::Ce(0x8a) if eid == 0xec => Ok(Some(p.get(36..).ok_or_else(bad)?.to_vec())),
        Cmd::Ext(cid) if eid == 0xed && p.get(32) == Some(&0) => {
            let body = p.get(36..44).ok_or_else(bad)?;
            if body[0] != cid {
                return Ok(None);
            }
            // MT7961 WM acknowledges PROTECT_CTRL with status 0xfe (hardware-observed).
            // Linux mt7921_mcu_parse_response never inspects EXT status, so the ack suffices.
            if cid == PROTECT_CTRL {
                return Ok(Some(Vec::new()));
            }
            status(word(body, 4))
        }
        // Some WM builds acknowledge extended commands with a legacy command-result event.
        Cmd::Ext(0x21) if eid == 6 && p.len() >= 36 => Ok(Some(Vec::new())),
        Cmd::Ext(_) if eid == 1 => {
            let body = p.get(36..38).ok_or_else(bad)?;
            if body[0] != 0xed {
                return Ok(None);
            }
            status(u32::from(body[1]))
        }
        _ => Ok(None),
    }
}

fn capabilities(b: &[u8]) -> Result<([u8; 6], u8)> {
    let bad = || error("invalid MT7961 NIC capability TLVs");
    let h = b.get(..4).ok_or_else(bad)?;
    let count = u16::from_le_bytes([h[0], h[1]]);
    let mut tlvs = &b[4..];
    let mut mac = None;
    let mut streams = None;
    for _ in 0..count {
        let hdr = tlvs.get(..8).ok_or_else(bad)?;
        let (data, rest) = tlvs[8..]
            .split_at_checked(word(hdr, 4) as usize)
            .ok_or_else(bad)?;
        match word(hdr, 0) {
            7 => mac = Some(data.get(..6).ok_or_else(bad)?.try_into().unwrap()),
            8 if data.len() >= 11 && data[10] & 3 == 3 && (1..=2).contains(&data[4]) => {
                streams = Some(data[4])
            }
            _ => {}
        }
        tlvs = rest;
    }
    Ok((mac.ok_or_else(bad)?, streams.ok_or_else(bad)?))
}

// ---- MCU_UNI_CMD_STA_REC_UPDATE: peer station records and RX block-ack sessions ----
// Layouts follow Linux v6.14 mt76_connac_mcu.h (all structs __packed, little endian) and the
// builders mt76_connac_mcu_sta_cmd / mt76_connac_mcu_sta_ba in mt76_connac_mcu.c.

/// MCU_UNI_CMD_STA_REC_UPDATE.
pub(crate) const STA_REC_UPDATE: u8 = 0x03;

pub(crate) const STA_REC_BASIC: u16 = 0x00;
pub(crate) const STA_REC_BA: u16 = 0x06;
pub(crate) const STA_REC_HT: u16 = 0x09;
pub(crate) const STA_REC_VHT: u16 = 0x0a;
pub(crate) const STA_REC_WTBL: u16 = 0x0d;

pub(crate) const WTBL_GENERIC: u16 = 0x00;
pub(crate) const WTBL_RX: u16 = 0x01;
pub(crate) const WTBL_HT: u16 = 0x02;
pub(crate) const WTBL_VHT: u16 = 0x03;
pub(crate) const WTBL_HDR_TRANS: u16 = 0x06;
pub(crate) const WTBL_BA: u16 = 0x08;

/// wtbl_req_hdr.operation.
pub(crate) const WTBL_RESET_AND_SET: u8 = 1;
pub(crate) const WTBL_SET: u8 = 2;

pub(crate) const MT_BA_TYPE_RECIPIENT: u8 = 2;
/// STA_TYPE_STA | NETWORK_INFRA: a station of the CONNECTION_INFRA_AP BSS that
/// `set_mac_addr` creates for the monitor interface.
pub(crate) const CONNECTION_INFRA_STA: u32 = 0x1_0001;
pub(crate) const CONN_STATE_DISCONNECT: u8 = 0;
pub(crate) const CONN_STATE_PORT_SECURE: u8 = 2;
const EXTRA_INFO_VER: u16 = 1;
const EXTRA_INFO_NEW: u16 = 2;
/// The single interface is BSS 0 on own-MAC (MUAR) slot 0.
const BSS_IDX: u8 = 0;
const OMAC_IDX: u8 = 0;

/// ieee80211_sta_ht_cap fields consumed by STA_REC_HT and WTBL_HT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HtCaps {
    /// HT Capability Info field.
    pub cap: u16,
    pub ampdu_factor: u8,
    pub ampdu_density: u8,
}

/// ieee80211_sta_vht_cap fields consumed by STA_REC_VHT and WTBL_VHT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VhtCaps {
    /// VHT Capabilities Info field.
    pub cap: u32,
    pub rx_mcs_map: u16,
    pub tx_mcs_map: u16,
}

/// One unicast peer as the firmware station record describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sta {
    pub wcid: u16,
    pub mac: [u8; 6],
    pub aid: u16,
    pub qos: bool,
    pub ht: Option<HtCaps>,
    pub vht: Option<VhtCaps>,
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn add16(b: &mut [u8], at: usize, v: u16) {
    let old = u16::from_le_bytes([b[at], b[at + 1]]);
    put16(b, at, old + v);
}

/// A STA_REC_UPDATE request: sta_req_hdr followed by TLVs, optionally ending in a
/// STA_REC_WTBL container whose wtbl_req_hdr carries nested WTBL TLVs.
struct StaReq {
    b: Vec<u8>,
    /// Offset of the STA_REC_WTBL TLV; its wtbl_req_hdr follows 4 bytes later.
    wtbl: usize,
}

impl StaReq {
    /// __mt76_connac_mcu_alloc_sta_req: bss_idx, wlan_idx_lo, tlv_num, is_tlv_append,
    /// muar_idx, wlan_idx_hi, rsv.
    fn new(wcid: u16) -> Self {
        let b = vec![BSS_IDX, wcid as u8, 0, 0, 1, OMAC_IDX, (wcid >> 8) as u8 & 7, 0];
        Self { b, wtbl: 0 }
    }

    /// mt76_connac_mcu_add_tlv: zeroed TLV with tag/len, counted in sta_req_hdr.tlv_num.
    /// Returns the offset of the TLV header.
    fn tlv(&mut self, tag: u16, len: usize) -> usize {
        let at = self.push(tag, len);
        add16(&mut self.b, 2, 1);
        at
    }

    fn push(&mut self, tag: u16, len: usize) -> usize {
        let at = self.b.len();
        self.b.resize(at + len, 0);
        put16(&mut self.b, at, tag);
        put16(&mut self.b, at + 2, len as u16);
        at
    }

    /// STA_REC_WTBL TLV plus mt76_connac_mcu_alloc_wtbl_req: wlan_idx_lo, operation,
    /// tlv_num, wlan_idx_hi, rsv[3]. The header length is added to the container TLV.
    fn open_wtbl(&mut self, wcid: u16, operation: u8) {
        self.wtbl = self.tlv(STA_REC_WTBL, 4);
        self.b
            .extend_from_slice(&[wcid as u8, operation, 0, 0, (wcid >> 8) as u8 & 7, 0, 0, 0]);
        add16(&mut self.b, self.wtbl + 2, 8);
    }

    /// mt76_connac_mcu_add_nested_tlv: counted in wtbl_req_hdr.tlv_num and added to the
    /// STA_REC_WTBL length, not to sta_req_hdr.tlv_num.
    fn nested(&mut self, tag: u16, len: usize) -> usize {
        let at = self.push(tag, len);
        add16(&mut self.b, self.wtbl + 4 + 2, 1);
        add16(&mut self.b, self.wtbl + 2, len as u16);
        at
    }
}

/// mt76_connac_mcu_sta_cmd for a station of an AP-type interface. `enable` adds the peer:
/// STA_REC_BASIC, STA_REC_HT, STA_REC_VHT, then STA_REC_WTBL with WTBL_RESET_AND_SET and
/// WTBL_GENERIC, WTBL_RX, WTBL_HDR_TRANS, WTBL_HT, WTBL_VHT. Disabling sends the disconnected
/// STA_REC_BASIC and an empty WTBL_RESET_AND_SET, which also clears the entry's BA state.
/// Rate-control TLVs (STA_REC_PHY/RA/STATE/AMSDU, WTBL_SMPS) are not sent: raw TX never
/// selects a peer WCID.
pub(crate) fn sta_rec_update(sta: &Sta, enable: bool) -> Vec<u8> {
    let mut r = StaReq::new(sta.wcid);
    // sta_rec_basic: conn_type, conn_state, qos, aid, peer_addr[6], extra_info.
    let at = r.tlv(STA_REC_BASIC, 20);
    put(&mut r.b, at + 4, CONNECTION_INFRA_STA);
    r.b[at + 8] = if enable {
        CONN_STATE_PORT_SECURE
    } else {
        CONN_STATE_DISCONNECT
    };
    r.b[at + 9] = u8::from(sta.qos);
    put16(&mut r.b, at + 10, sta.aid);
    r.b[at + 12..at + 18].copy_from_slice(&sta.mac);
    put16(
        &mut r.b,
        at + 18,
        EXTRA_INFO_VER | if enable { EXTRA_INFO_NEW } else { 0 },
    );
    if enable {
        if let Some(ht) = sta.ht {
            // sta_rec_ht: ht_cap, rsv.
            let at = r.tlv(STA_REC_HT, 8);
            put16(&mut r.b, at + 4, ht.cap);
        }
        if let Some(vht) = sta.vht {
            // sta_rec_vht (MT7921 size): vht_cap, vht_rx_mcs_map, vht_tx_mcs_map, rts_bw_sig, rsv[3].
            let at = r.tlv(STA_REC_VHT, 16);
            put(&mut r.b, at + 4, vht.cap);
            put16(&mut r.b, at + 8, vht.rx_mcs_map);
            put16(&mut r.b, at + 10, vht.tx_mcs_map);
        }
    }
    r.open_wtbl(sta.wcid, WTBL_RESET_AND_SET);
    if enable {
        // wtbl_generic: peer_addr[6], muar_idx, skip_tx, cf_ack, qos, mesh, adm, partial_aid,
        // baf_en, aad_om.
        let at = r.nested(WTBL_GENERIC, 20);
        r.b[at + 4..at + 10].copy_from_slice(&sta.mac);
        r.b[at + 10] = OMAC_IDX;
        r.b[at + 13] = u8::from(sta.qos);
        put16(&mut r.b, at + 16, sta.aid);
        // wtbl_rx: rcid, rca1, rca2, rv, rsv[4]. rca1 stays clear for AP-type interfaces.
        let at = r.nested(WTBL_RX, 12);
        r.b[at + 6] = 1;
        r.b[at + 7] = 1;
        // wtbl_hdr_trans: to_ds, from_ds, no_rx_trans, rsv. RX stays native 802.11.
        let at = r.nested(WTBL_HDR_TRANS, 8);
        r.b[at + 5] = 1;
        r.b[at + 6] = 1;
        let mut ht_at = None;
        if let Some(ht) = sta.ht {
            // wtbl_ht: ht, ldpc, af, mm, rsv[4].
            let at = r.nested(WTBL_HT, 12);
            r.b[at + 4] = 1;
            r.b[at + 5] = (ht.cap & 1) as u8; // IEEE80211_HT_CAP_LDPC_CODING
            r.b[at + 6] = ht.ampdu_factor;
            r.b[at + 7] = ht.ampdu_density;
            ht_at = Some(at);
        }
        if let Some(vht) = sta.vht {
            // wtbl_vht: ldpc, dyn_bw, vht, txop_ps, rsv[4].
            let at = r.nested(WTBL_VHT, 12);
            r.b[at + 4] = u8::from(vht.cap & 0x10 != 0); // IEEE80211_VHT_CAP_RXLDPC
            r.b[at + 6] = 1;
            // IEEE80211_VHT_CAP_MAX_A_MPDU_LENGTH_EXPONENT_MASK raises the HT A-MPDU factor.
            if let Some(ht) = ht_at {
                r.b[ht + 6] = r.b[ht + 6].max((vht.cap >> 23) as u8 & 7);
            }
        }
    }
    r.b
}

/// Step 1 of mt76_connac_mcu_sta_ba as recipient: STA_REC_WTBL, WTBL_SET, WTBL_BA.
/// `win_size` 0 stops the session. wtbl_ba: tid, ba_type, rsv0[2], sn, ba_en,
/// ba_winsize_idx, ba_winsize, peer_addr[6], rst_ba_tid, rst_ba_sel, rst_ba_sb, band_idx,
/// rsv1[4].
pub(crate) fn wtbl_rx_ba(wcid: u16, peer: [u8; 6], tid: u8, win_size: u16) -> Vec<u8> {
    let mut r = StaReq::new(wcid);
    r.open_wtbl(wcid, WTBL_SET);
    let at = r.nested(WTBL_BA, 28);
    r.b[at + 4] = tid;
    r.b[at + 5] = MT_BA_TYPE_RECIPIENT;
    put16(&mut r.b, at + 12, win_size);
    r.b[at + 14..at + 20].copy_from_slice(&peer);
    r.b[at + 20] = tid; // rst_ba_tid
    r.b[at + 21] = 0; // rst_ba_sel = RST_BA_MAC_TID_MATCH
    r.b[at + 22] = 1; // rst_ba_sb
    r.b
}

/// Negotiated parameters of one RX block-ack agreement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RxBa {
    pub ssn: u16,
    pub win_size: u16,
    pub amsdu: bool,
}

/// Step 2 of mt76_connac_mcu_sta_ba as recipient: STA_REC_BA. `None` stops the session
/// with the zeroed parameters mac80211 passes for IEEE80211_AMPDU_RX_STOP.
/// sta_rec_ba: tid, ba_type, amsdu, ba_en, ssn, winsize.
pub(crate) fn sta_rec_rx_ba(wcid: u16, tid: u8, session: Option<RxBa>) -> Vec<u8> {
    let mut r = StaReq::new(wcid);
    let at = r.tlv(STA_REC_BA, 12);
    r.b[at + 4] = tid;
    r.b[at + 5] = MT_BA_TYPE_RECIPIENT;
    if let Some(s) = session {
        r.b[at + 6] = u8::from(s.amsdu);
        r.b[at + 7] = 1 << tid;
        put16(&mut r.b, at + 8, s.ssn);
        put16(&mut r.b, at + 10, s.win_size);
    }
    r.b
}
