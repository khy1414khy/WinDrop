//! In-memory radio and offline classic pcap replay. Neither opens a radio device.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};

use radio_phy::{ChannelWidth, PhyError, RadioPhy, RxFrame, TxRate, validate_channel_width};

use crate::{AWDL_CHANNEL, MacAddr};
use crate::frame::min_mac_header_len;

// One undrained verification run submits 188 frames to the peer.
const SIM_RX_CAPACITY: usize = 256;
// Use the raw TX size limit of the RTL8188CU backend (bytes, without FCS).
const SIM_MAX_FRAME_LEN: usize = 2346;

/// A monitor-mode pair shares a synthetic microsecond clock. Rate and auto-ACK
/// have no effect. A frame is received on the peer's channel at transmit time.
/// A full peer queue returns `PhyError::Busy` until the peer reads a frame.
pub struct SimPhy {
    incoming: Receiver<RxFrame>,
    outgoing: SyncSender<RxFrame>,
    channel: Arc<AtomicU8>,
    peer_channel: Weak<AtomicU8>,
    clock: Arc<Mutex<u64>>,
}

impl SimPhy {
    pub fn pair() -> (Self, Self) {
        let (to_a, at_a) = mpsc::sync_channel(SIM_RX_CAPACITY);
        let (to_b, at_b) = mpsc::sync_channel(SIM_RX_CAPACITY);
        let a = Arc::new(AtomicU8::new(AWDL_CHANNEL));
        let b = Arc::new(AtomicU8::new(AWDL_CHANNEL));
        let clock = Arc::new(Mutex::new(0));
        (
            Self {
                incoming: at_a,
                outgoing: to_b,
                channel: a.clone(),
                peer_channel: Arc::downgrade(&b),
                clock: clock.clone(),
            },
            Self {
                incoming: at_b,
                outgoing: to_a,
                channel: b,
                peer_channel: Arc::downgrade(&a),
                clock,
            },
        )
    }
}

impl RadioPhy for SimPhy {
    fn tx(&mut self, frame: &[u8], _rate: TxRate) -> Result<(), PhyError> {
        let header_len = min_mac_header_len(frame);
        if !(header_len..=SIM_MAX_FRAME_LEN).contains(&frame.len()) {
            return Err(PhyError::InvalidFrame(frame.len()));
        }
        let channel = self.channel.load(Ordering::SeqCst);
        let peer = self.peer_channel.upgrade().ok_or(PhyError::NotReady)?;
        if channel == peer.load(Ordering::SeqCst) {
            let mut next_us = self.clock.lock().unwrap();
            let host_us = *next_us;
            self.outgoing
                .try_send(RxFrame {
                    payload: frame.to_vec(),
                    tsf_us: host_us as u32,
                    host_us,
                    rssi_dbm: -40,
                    rx_rate: None,
                    channel,
                })
                .map_err(|e| match e {
                    TrySendError::Full(_) => PhyError::Busy,
                    TrySendError::Disconnected(_) => PhyError::NotReady,
                })?;
            *next_us = host_us.wrapping_add(1);
        }
        Ok(())
    }

    fn rx(&mut self) -> Result<Option<RxFrame>, PhyError> {
        match self.incoming.try_recv() {
            Ok(frame) => Ok(Some(frame)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(PhyError::NotReady),
        }
    }

    fn set_channel(&mut self, channel: u8) -> Result<(), PhyError> {
        self.set_channel_width(channel, ChannelWidth::Bw20)
    }

    fn set_channel_width(&mut self, channel: u8, width: ChannelWidth) -> Result<(), PhyError> {
        validate_channel_width(channel, width)?;
        self.channel.store(channel, Ordering::SeqCst);
        Ok(())
    }

    fn set_mac_addr(&mut self, _mac: MacAddr) -> Result<(), PhyError> { Ok(()) }
}

const RAW_80211: u16 = 105;
const RADIOTAP: u16 = 127;
const MAX_PACKET: u32 = 262_144;

/// Replay one complete capture record per poll, without wall-clock delays.
/// Capture timestamps supply host time and the fallback TSF. When metadata
/// is absent, RX uses the configured channel and reports RSSI as zero.
pub struct PcapReplayPhy<R = File> {
    reader: BufReader<R>,
    word: fn([u8; 4]) -> u32,
    nanos: bool,
    snaplen: u32,
    link_type: u16,
    fcs_len: usize,
    channel: u8,
    finished: bool,
    last_host_us: u64,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

impl PcapReplayPhy<File> {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::from_reader(File::open(path)?)
    }
}

impl<R: Read> PcapReplayPhy<R> {
    pub fn from_reader(source: R) -> io::Result<Self> {
        let mut reader = BufReader::new(source);
        let mut header = [0; 24];
        reader.read_exact(&mut header)?;
        let (little, nanos) = match header[..4] {
            [0xd4, 0xc3, 0xb2, 0xa1] => (true, false),
            [0xa1, 0xb2, 0xc3, 0xd4] => (false, false),
            [0x4d, 0x3c, 0xb2, 0xa1] => (true, true),
            [0xa1, 0xb2, 0x3c, 0x4d] => (false, true),
            _ => return Err(invalid("unsupported pcap magic")),
        };
        let word = if little { u32::from_le_bytes } else { u32::from_be_bytes };
        let version = if little { [2, 0, 4, 0] } else { [0, 2, 0, 4] };
        if header[4..8] != version { return Err(invalid("expected pcap 2.4")); }
        let snaplen = word(header[16..20].try_into().unwrap());
        if snaplen == 0 { return Err(invalid("zero pcap snapshot length")); }
        let network = word(header[20..24].try_into().unwrap());
        let link_type = network as u16;
        if !matches!(link_type, RAW_80211 | RADIOTAP) {
            return Err(invalid("expected 802.11 or radiotap link type"));
        }
        // Classic pcap stores the optional FCS length in 16-bit words.
        let fcs_len = if network & (1 << 26) != 0 { (network >> 28) as usize * 2 } else { 0 };
        log::debug!("Opening classic pcap replay (link type {link_type}, snaplen {snaplen})");
        Ok(Self {
            reader, word, nanos, snaplen, link_type, fcs_len,
            channel: AWDL_CHANNEL,
            finished: false,
            last_host_us: 0,
        })
    }

    fn next_record(&mut self) -> io::Result<Option<RxFrame>> {
        if self.reader.fill_buf()?.is_empty() { return Ok(None); }
        let mut record = [0; 16];
        self.reader.read_exact(&mut record)?;
        let field = |i| (self.word)(record[i..i + 4].try_into().unwrap());
        let (sec, frac, len, original) = (field(0), field(4), field(8), field(12));
        if len == 0 || len > self.snaplen || len > MAX_PACKET || len != original {
            return Err(invalid("invalid or truncated pcap packet length"));
        }
        let subsec_us = if self.nanos { frac / 1000 } else { frac };
        if subsec_us >= 1_000_000 { return Err(invalid("invalid pcap timestamp")); }
        let capture_us = u64::from(sec) * 1_000_000 + u64::from(subsec_us);
        let mut payload = vec![0; len as usize];
        self.reader.read_exact(&mut payload)?;
        // File order is authoritative even when the capture clock steps back.
        self.last_host_us = self.last_host_us.max(capture_us);
        let mut frame = RxFrame {
            payload,
            tsf_us: capture_us as u32,
            host_us: self.last_host_us,
            rssi_dbm: 0,
            rx_rate: None,
            channel: self.channel,
        };
        let (start, fcs, padded) = if self.link_type == RADIOTAP {
            read_radiotap(&mut frame, self.fcs_len)?
        } else { (0, self.fcs_len, false) };
        if frame.payload.len() <= start + fcs { return Err(invalid("empty or truncated MAC frame")); }
        frame.payload.truncate(frame.payload.len() - fcs);
        frame.payload.drain(..start);
        if padded && frame.payload[0] & 0x0c == 0x08 {
            let flags = *frame.payload.get(1).ok_or_else(|| invalid("truncated data frame"))?;
            let mac_len = crate::frame::data_mac_header_len(frame.payload[0], flags);
            let aligned = mac_len.next_multiple_of(4);
            if aligned > frame.payload.len() { return Err(invalid("truncated padded MAC header")); }
            frame.payload.drain(mac_len..aligned);
        }
        Ok(Some(frame))
    }
}

// Read only the standard prefix through antenna signal. Later radiotap
// arguments can be skipped together using the declared header length.
fn read_radiotap(frame: &mut RxFrame, default_fcs: usize) -> io::Result<(usize, usize, bool)> {
    let bytes = &frame.payload;
    if bytes.len() < 8 || bytes[0] != 0 { return Err(invalid("invalid radiotap header")); }
    let size = u16::from_le_bytes([bytes[2], bytes[3]]) as usize;
    let header = bytes.get(..size).ok_or_else(|| invalid("truncated radiotap header"))?;
    let mut offset = 4;
    let fields = bytes[4];
    loop {
        let bitmap = header.get(offset..offset + 4)
            .ok_or_else(|| invalid("truncated radiotap presence bitmap"))?;
        offset += 4;
        if bitmap[3] & 0x80 == 0 { break; }
    }
    let mut fcs = default_fcs;
    let mut padded = false;
    for (bit, (align, length)) in [(8, 8), (1, 1), (1, 1), (2, 4), (2, 2), (1, 1)].into_iter().enumerate() {
        if fields & (1 << bit) == 0 { continue; }
        offset = offset.next_multiple_of(align);
        let data = header.get(offset..offset + length)
            .ok_or_else(|| invalid("truncated radiotap field"))?;
        match bit {
            0 => frame.tsf_us = u64::from_le_bytes(data.try_into().unwrap()) as u32,
            1 => {
                padded = data[0] & 0x20 != 0;
                if data[0] & 0x10 != 0 { fcs = 4; }
            }
            3 => {
                let mhz = u16::from_le_bytes([data[0], data[1]]);
                frame.channel = match mhz {
                    2412..=2472 if (mhz - 2407) % 5 == 0 => ((mhz - 2407) / 5) as u8,
                    2484 => 14,
                    5005..=5895 if mhz % 5 == 0 => ((mhz - 5000) / 5) as u8,
                    5955..=7115 if (mhz - 5950) % 5 == 0 => ((mhz - 5950) / 5) as u8,
                    _ => return Err(invalid("unsupported radiotap channel frequency")),
                };
            }
            5 => frame.rssi_dbm = data[0] as i8,
            _ => {}
        }
        offset += length;
    }
    Ok((size, fcs, padded))
}

impl<R: Read + Send> RadioPhy for PcapReplayPhy<R> {
    fn tx(&mut self, _frame: &[u8], _rate: TxRate) -> Result<(), PhyError> {
        Err(PhyError::Transport("pcap replay is receive-only".into()))
    }

    fn rx(&mut self) -> Result<Option<RxFrame>, PhyError> {
        if self.finished { return Ok(None); }
        let result = self.next_record();
        self.finished = !matches!(result, Ok(Some(_)));
        result.map_err(|e| PhyError::Transport(e.to_string()))
    }

    fn set_channel(&mut self, channel: u8) -> Result<(), PhyError> {
        self.channel = channel;
        Ok(())
    }

    fn set_mac_addr(&mut self, _mac: MacAddr) -> Result<(), PhyError> { Ok(()) }
}
