//! Connac2 USB framing and the long 802.11 TX/RX descriptors.
use crate::{Result, error, put, word};
use radio_phy::{ChannelWidth, PhyError, RxFrame, TxRate, validate_channel_width};

pub(crate) fn wrap(body: &[u8]) -> Vec<u8> {
    let mut usb = vec![0; 8 + body.len().next_multiple_of(4)];
    put(&mut usb, 0, body.len() as u32);
    usb[4..4 + body.len()].copy_from_slice(body);
    usb
}

pub(crate) fn center(ch: u8, width: ChannelWidth) -> Result<u8> {
    validate_channel_width(ch, width)?;
    let base = match ch {
        1..=14 => 1,
        36..=64 => 36,
        100..=144 => 100,
        _ => 149,
    };
    Ok(match width {
        ChannelWidth::Bw20 => ch,
        ChannelWidth::Bw40 if ch <= 13 => {
            if ch <= 9 {
                ch + 2
            } else {
                ch - 2
            }
        }
        ChannelWidth::Bw40 => base + (ch - base) / 8 * 8 + 2,
        ChannelWidth::Bw80 => base + (ch - base) / 16 * 16 + 6,
    })
}

fn header_len(frame: &[u8]) -> Option<usize> {
    let fc = u16::from_le_bytes(frame.get(..2)?.try_into().ok()?);
    if fc & 3 != 0 {
        return None;
    }
    let len = match (fc >> 2) & 3 {
        0 => 24 + 4 * usize::from(fc & 0x8000 != 0),
        1 if matches!((fc >> 4) & 15, 12 | 13) => 10,
        1 => 16,
        2 => {
            let qos = fc & 0x80 != 0;
            24 + 6 * usize::from(fc & 0x300 == 0x300)
                + 2 * usize::from(qos)
                + 4 * usize::from(qos && fc & 0x8000 != 0)
        }
        _ => return None,
    };
    (len <= frame.len()).then_some(len)
}

pub(crate) fn tx(frame: &[u8], rate: TxRate, width: ChannelWidth, streams: u8) -> Result<Vec<u8>> {
    let hdr = header_len(frame).ok_or(PhyError::InvalidFrame(frame.len()))?;
    if frame.len() > 11454 {
        return Err(PhyError::InvalidFrame(frame.len()));
    }
    let (code, bw, sgi) = match rate {
        TxRate::Ofdm6M => (0x4b, 0, false),
        TxRate::Ofdm12M => (0x4a, 0, false),
        TxRate::Ofdm24M => (0x49, 0, false),
        TxRate::Ofdm54M => (0x4c, 0, false),
        TxRate::HtMcs0 => (0x80, 0, false),
        TxRate::HtMcs7 => (0x87, 0, false),
        TxRate::Mcs {
            mcs,
            width: requested,
            short_gi,
        } => {
            if mcs >= streams * 8
                || requested == ChannelWidth::Bw80
                || (requested == ChannelWidth::Bw40 && width == ChannelWidth::Bw20)
            {
                return Err(error(
                    "unsupported HT rate for current bandwidth or antenna count",
                ));
            }
            (
                0x80 | u32::from(mcs),
                u32::from(requested == ChannelWidth::Bw40),
                short_gi,
            )
        }
    };
    let kind = (frame[0] >> 2) & 3;
    let sub = frame[0] >> 4;
    let flags = u32::from(kind) << 4 | u32::from(sub);
    let multicast = frame[4] & 1 != 0;
    let tid = if kind == 2 && sub & 8 != 0 {
        u32::from(frame[if frame[1] & 3 == 3 { 30 } else { 24 }] & 7)
    } else {
        0
    };
    // One allocation: the TXD and MPDU are written straight into the USB-framed buffer
    // (same layout as `wrap`), which the transport then sends without another copy.
    let n = 64 + frame.len();
    let mut usb = vec![0; 8 + n.next_multiple_of(4)];
    put(&mut usb, 0, n as u32);
    let body = &mut usb[4..4 + n];
    let len = n as u32;
    // AC_BE uses LMAC AC01 and the second bulk OUT pipe.
    put(body, 0, len | (1 << 23) | (1 << 25));
    put(
        body,
        4,
        0x8002_0000 | ((hdr as u32 / 2) << 11) | tid << 20,
    );
    // For raw Data, only advertise HT Control when the supplied QoS header contains it.
    let htc = kind != 2 || (sub & 8 != 0 && frame[1] & 0x80 != 0);
    put(
        body,
        8,
        (1 << 31) | (u32::from(htc) << 13) | (u32::from(multicast) << 10) | flags,
    );
    let mut dw3 = (1 << 28) | (15 << 11) | u32::from(multicast);
    if kind != 1 {
        let sn = u16::from_le_bytes([frame[22], frame[23]]) >> 4;
        dw3 |= 1 << 31 | u32::from(sn) << 16;
    }
    put(body, 12, dw3);
    put(
        body,
        24,
        (code << 16) | (u32::from(sgi) << 14) | 4 | bw,
    );
    put(body, 32, flags);
    body[64..].copy_from_slice(frame);
    Ok(usb)
}

// MT_DRV_RX_DMA_HDR: RXD0 begins at USB offset zero. Its byte count excludes USB padding.
pub(crate) fn packet(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let header = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    let len = (header & 0xffff) as usize;
    if len < 4 {
        return None;
    }
    Some((header, bytes.get(..len)?))
}

pub(crate) fn is_event(header: u32) -> bool {
    header >> 27 == 7 && (header >> 16) & 15 != 1
}

pub(crate) fn rx(bytes: &[u8], host_us: u64, streams: u8) -> Option<RxFrame> {
    let (header, data) = packet(bytes)?;
    if !(matches!(header >> 27, 2 | 8) || (header >> 27 == 7 && !is_event(header)))
        || data.len() < 24
    {
        return None;
    }
    let (groups, d2) = (word(data, 4), word(data, 8));
    let channel = (word(data, 12) >> 8) as u8;
    if groups & (0xf << 25) != 0
        // HDR_TRANS_ERROR (bit 25) also occurs on native MPDUs. Only HDR_TRANS
        // (bit 13) selects an Ethernet payload. Keep the length and A-MSDU checks.
        || d2 & ((3 << 23) | (1 << 13)) != 0
        || validate_channel_width(channel, ChannelWidth::Bw20).is_err()
    {
        return None;
    }
    let mut offset =
        24 + 16 * usize::from(groups & (1 << 14) != 0) + 16 * usize::from(groups & (1 << 11) != 0);
    let mut tsf_us = 0;
    if groups & (1 << 12) != 0 {
        tsf_us = word(data.get(offset..offset + 8)?, 0);
        offset += 8;
    }
    let mut rssi_dbm = 0;
    let mut rx_rate = None;
    if groups & (1 << 13) != 0 {
        let g3 = data.get(offset..offset + 8)?;
        rx_rate = Some(g3[0] & 0x7f);
        let mut rcpi = &g3[4..8];
        offset += 8;
        if groups & (1 << 15) != 0 {
            rcpi = data.get(offset + 24..offset + 28)?;
            offset += 72;
        }
        rssi_dbm = rcpi
            .iter()
            .take(streams as usize)
            .copied()
            .filter(|&v| (1..220).contains(&v))
            .max()
            .map_or(0, |v| (i16::from(v) / 2 - 110) as i8);
    } else if groups & (1 << 15) != 0 {
        return None;
    }
    offset += 2 * ((d2 >> 14) & 3) as usize;
    let mut payload = data.get(offset..)?.to_vec();
    let hdr = header_len(&payload)?;
    if word(data, 16) & 3 != 0 {
        if payload.len() < hdr + 2 {
            return None;
        }
        payload.drain(hdr..hdr + 2);
    }
    Some(RxFrame {
        payload,
        tsf_us,
        host_us,
        rssi_dbm,
        channel,
        rx_rate,
    })
}
