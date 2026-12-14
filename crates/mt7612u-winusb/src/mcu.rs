//! MCU 명령 (Linux `mt76x02_usb_mcu.c`, `mt76x02_mcu.c`, `mt76x2/mcu.c`).
//!
//! USB 버퍼는 `mt76x02u_skb_dma_info` 형식(TXINFO + payload + 정렬 + 4바이트 0)이며
//! 응답은 IN[1] 에서 `MT_RX_FCE_INFO` 의 seq/event 로 확인한다.

use std::time::Duration;

use crate::error::{DriverError, Result};
use crate::io::UsbIo;

pub const WLAN_PORT: u32 = 0;
pub const CPU_TX_PORT: u32 = 2;
pub const MCU_MSG_TYPE_CMD: u32 = 1 << 30;
const EVT_CMD_DONE: u32 = 0;
const EVT_CMD_ERROR: u32 = 1;

pub const CMD_FUN_SET_OP: u8 = 1;
pub const CMD_LOAD_CR: u8 = 2;
pub const CMD_INIT_GAIN_OP: u8 = 3;
pub const CMD_POWER_SAVING_OP: u8 = 20;
pub const CMD_SWITCH_CHANNEL_OP: u8 = 30;
pub const CMD_CALIBRATION_OP: u8 = 31;

pub const Q_SELECT: u32 = 1;
pub const RADIO_OFF: u32 = 0x30;
pub const RADIO_ON: u32 = 0x31;
pub const RF_BBP_CR: u8 = 2;

/// `enum mcu_calibration`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cal {
    R = 1,
    TempSensor = 2,
    RxDcoc = 3,
    Rc = 4,
    Lc = 6,
    TxLoft = 7,
    TxIq = 8,
    RxIqcFi = 12,
    TxShaping = 15,
}

/// `mt76x02u_skb_dma_info`: TXINFO(len = 4바이트 정렬 길이) + payload + 0 패딩 + 4바이트 0.
pub fn dma_packet(payload: &[u8], port: u32, flags: u32) -> Vec<u8> {
    dma_packet_parts(&[payload], port, flags)
}

pub(crate) fn dma_packet_parts(parts: &[&[u8]], port: u32, flags: u32) -> Vec<u8> {
    let len = parts.iter().map(|part| part.len()).sum::<usize>().next_multiple_of(4);
    let info = (len as u32 & 0xffff) | ((port & 7) << 27) | flags;
    let mut out = Vec::with_capacity(len + 8);
    out.extend_from_slice(&info.to_le_bytes());
    for part in parts {
        out.extend_from_slice(part);
    }
    out.resize(len + 8, 0);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelMsg {
    /// Center channel of the whole bandwidth.
    pub center: u8,
    pub scan: bool,
    /// 0 = 20 MHz, 1 = 40 MHz, 2 = 80 MHz.
    pub bw: u8,
    pub bw_index: u8,
    pub chainmask: u16,
}

#[derive(Debug, Default)]
pub struct Mcu {
    seq: u8,
}

impl Mcu {
    pub fn next_seq(&mut self) -> u8 {
        loop {
            self.seq = self.seq.wrapping_add(1);
            if self.seq & 0xf != 0 {
                return self.seq & 0xf;
            }
        }
    }

    pub fn send_msg<I: UsbIo + ?Sized>(&mut self, io: &mut I, cmd: u8, payload: &[u8], wait: bool) -> Result<()> {
        let seq = if wait { self.next_seq() } else { 0 };
        let flags = (u32::from(seq) << 16) | ((u32::from(cmd) & 0x7f) << 20) | MCU_MSG_TYPE_CMD;
        io.send_cmd(&dma_packet(payload, CPU_TX_PORT, flags))?;
        if wait { wait_resp(io, cmd, seq) } else { Ok(()) }
    }

    pub fn function_select<I: UsbIo + ?Sized>(&mut self, io: &mut I, func: u32, val: u32) -> Result<()> {
        self.send_msg(io, CMD_FUN_SET_OP, &words(&[func, val]), func != Q_SELECT)
    }

    pub fn set_radio_state<I: UsbIo + ?Sized>(&mut self, io: &mut I, on: bool) -> Result<()> {
        self.send_msg(io, CMD_POWER_SAVING_OP, &words(&[if on { RADIO_ON } else { RADIO_OFF }, 0]), false)
    }

    /// `mt76x2_mcu_load_cr`.
    pub fn load_cr<I: UsbIo + ?Sized>(&mut self, io: &mut I, nic_conf0: u16, nic_conf1: u16) -> Result<()> {
        let cfg = (1u32 << 31) | (u32::from(nic_conf0 >> 8) & 0xff) | ((u32::from(nic_conf1) << 8) & 0xff00);
        let mut msg = vec![RF_BBP_CR, 0, 0, 0];
        msg.extend_from_slice(&cfg.to_le_bytes());
        self.send_msg(io, CMD_LOAD_CR, &msg, true)
    }

    /// `mt76x2_mcu_set_channel`: 먼저 확장 채널 정보 없이, 이어서 `ext_chan = 0xe0 + bw_index`.
    pub fn set_channel<I: UsbIo + ?Sized>(&mut self, io: &mut I, ch: &ChannelMsg) -> Result<()> {
        let mut msg = [ch.center, u8::from(ch.scan), ch.bw, 0, 0, 0, 0, 0];
        msg[4..6].copy_from_slice(&ch.chainmask.to_le_bytes());
        self.send_msg(io, CMD_SWITCH_CHANNEL_OP, &msg, true)?;
        io.delay_us(5_000);
        msg[6] = 0xe0 + ch.bw_index;
        self.send_msg(io, CMD_SWITCH_CHANNEL_OP, &msg, true)
    }

    pub fn init_gain<I: UsbIo + ?Sized>(&mut self, io: &mut I, channel: u8, gain: u32, force: bool) -> Result<()> {
        let ch = u32::from(channel) | if force { 1 << 31 } else { 0 };
        self.send_msg(io, CMD_INIT_GAIN_OP, &words(&[ch, gain]), true)
    }

    pub fn calibrate<I: UsbIo + ?Sized>(&mut self, io: &mut I, cal: Cal, param: u32) -> Result<()> {
        self.send_msg(io, CMD_CALIBRATION_OP, &words(&[cal as u32, param]), true)
    }
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn wait_resp<I: UsbIo + ?Sized>(io: &mut I, cmd: u8, seq: u8) -> Result<()> {
    for _ in 0..5 {
        let Some(resp) = io.recv_cmd_resp(Duration::from_millis(300))? else { continue };
        let Some(head) = resp.get(..4) else { continue };
        let rxfce = u32::from_le_bytes(head.try_into().unwrap());
        let (rseq, evt) = (((rxfce >> 16) & 0xf) as u8, (rxfce >> 20) & 0xf);
        match (rseq == seq, evt) {
            (true, EVT_CMD_DONE) => return Ok(()),
            (true, EVT_CMD_ERROR) => return Err(DriverError::Mcu(format!("command {cmd} (seq {seq}) failed"))),
            _ => log::warn!("unexpected MCU response evt {evt} seq {rseq} (want {seq})"),
        }
    }
    Err(DriverError::Timeout(format!("MCU command {cmd} response (seq {seq})")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::mock::MockUsb;

    #[test]
    fn dma_packet_pads_and_terminates() {
        let p = dma_packet(&[9; 6], WLAN_PORT, 1 << 19);
        assert_eq!(p.len(), 4 + 8 + 4);
        assert_eq!(u32::from_le_bytes(p[..4].try_into().unwrap()), 8 | (1 << 19));
        assert_eq!(dma_packet(&[0; 8], CPU_TX_PORT, 0).len(), 16);
        assert_eq!(u32::from_le_bytes(dma_packet(&[], CPU_TX_PORT, 0)[..4].try_into().unwrap()) >> 27, 2);
    }

    #[test]
    fn sequence_skips_zero() {
        let mut mcu = Mcu::default();
        let seqs: Vec<_> = (0..17).map(|_| mcu.next_seq()).collect();
        assert_eq!(seqs[..15], (1..=15).collect::<Vec<u8>>()[..]);
        assert_eq!(seqs[15..], [1, 2]);
    }

    #[test]
    fn messages_and_responses() {
        let mut io = MockUsb::new();
        let mut mcu = Mcu::default();
        mcu.function_select(&mut io, Q_SELECT, 1).unwrap();
        mcu.set_radio_state(&mut io, true).unwrap();
        mcu.calibrate(&mut io, Cal::RxDcoc, 36).unwrap();
        let cmds = io.mcu_cmds();
        assert_eq!(cmds[0], (CMD_FUN_SET_OP, 0, words(&[1, 1])));
        assert_eq!(cmds[1], (CMD_POWER_SAVING_OP, 0, words(&[RADIO_ON, 0])));
        assert_eq!(cmds[2], (CMD_CALIBRATION_OP, 1, words(&[3, 36])));
        assert!(io.resp.is_empty());
    }

    #[test]
    fn channel_switch_sends_two_messages() {
        let mut io = MockUsb::new();
        let mut mcu = Mcu::default();
        let ch = ChannelMsg { center: 42, scan: false, bw: 2, bw_index: 1, chainmask: 0x0202 };
        mcu.set_channel(&mut io, &ch).unwrap();
        let cmds = io.mcu_cmds();
        assert_eq!(cmds[0].2, [42, 0, 2, 0, 2, 2, 0, 0]);
        assert_eq!(cmds[1].2, [42, 0, 2, 0, 2, 2, 0xe1, 0]);
    }

    #[test]
    fn missing_mismatched_or_error_responses_fail() {
        let mut io = MockUsb::new();
        io.auto_resp = false;
        let mut mcu = Mcu::default();
        assert!(matches!(mcu.calibrate(&mut io, Cal::R, 0), Err(DriverError::Timeout(_))));
        // seq 2 expected: a stale seq 1 is skipped, then an error event for seq 2.
        io.resp.push_back((1u32 << 16).to_le_bytes().to_vec());
        io.resp.push_back(((2u32 << 16) | (1 << 20)).to_le_bytes().to_vec());
        assert!(matches!(mcu.calibrate(&mut io, Cal::R, 0), Err(DriverError::Mcu(_))));
        io.resp.push_back((3u32 << 16).to_le_bytes().to_vec());
        mcu.load_cr(&mut io, 0x1200, 0x0034).unwrap();
        let (_, _, msg) = io.mcu_cmds().pop().unwrap();
        assert_eq!(msg, [RF_BBP_CR, 0, 0, 0, 0x12, 0x34, 0, 0x80]);
    }
}
