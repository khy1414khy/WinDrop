//! 데이터 기반 레지스터 초기화 시퀀스 로더.
//!
//! 전원 시퀀스/MAC/BB/RF 초기값은 재컴파일 없이 교체할 수 있도록 외부 파일(JSON 또는 바이너리)
//! 로 제공한다. GPL 파생 테이블과 클린룸 테이블을 같은 포맷으로 교체 가능하다.
//!
//! ## JSON
//! ```json
//! { "name": "example", "ops": [
//!     { "op": "write8",  "addr": "0x0005", "value": "0x00" },
//!     { "op": "poll8",   "addr": "0x0005", "mask": "0x01", "value": 0, "timeout_ms": 10 },
//!     { "op": "write32_mask", "addr": "0x0800", "mask": "0x1", "value": 0 },
//!     { "op": "rf_write", "path": 0, "addr": "0x18", "value": "0x00C06" },
//!     { "op": "llt_init", "last_tx_page": "0xF7", "last_entry": "0xFF" },
//!     { "op": "delay_us", "us": 100 },
//!     { "op": "load_firmware" } ] }
//! ```
//! 숫자는 정수 또는 `"0x.."` 16진 문자열 모두 허용.
//!
//! ## 바이너리 (little-endian)
//! 헤더 16바이트: `b"R8IT"`, `u16 version=1`, `u16 record_size=16`, `u32 count`, `u32 reserved`.
//! 레코드 16바이트: `u8 op`, `u8 path`, `u16 addr`, `u32 value`, `u32 mask`, `u32 extra`.

use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

use crate::error::{DriverError, Result};
use crate::io::{RegIo, poll_until};
use crate::regs::*;

pub const BIN_MAGIC: &[u8; 4] = b"R8IT";
pub const BIN_VERSION: u16 = 1;
pub const BIN_HEADER_LEN: usize = 16;
pub const BIN_RECORD_LEN: usize = 16;

#[derive(Debug, Error)]
pub enum InitTableError {
    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("binary table: {0}")]
    Binary(String),
    #[error("value 0x{value:X} out of range for {field}")]
    Range { field: &'static str, value: u64 },
    #[error("poll on 0x{addr:04X} timed out (mask 0x{mask:X}, want 0x{value:X})")]
    PollTimeout { addr: u16, mask: u32, value: u32 },
    #[error("LLT write at entry {0} timed out")]
    LltTimeout(u8),
}

/// 정수 또는 `"0x.."` 문자열을 받는 숫자.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Num(pub u64);

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            N(u64),
            S(String),
        }
        match Raw::deserialize(d)? {
            Raw::N(n) => Ok(Num(n)),
            Raw::S(s) => {
                let t = s.trim().replace('_', "");
                let r = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                    Some(h) => u64::from_str_radix(h, 16),
                    None => t.parse(),
                };
                r.map(Num).map_err(|_| serde::de::Error::custom(format!("invalid number {s:?}")))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum RawOp {
    Write8 { addr: Num, value: Num },
    Write16 { addr: Num, value: Num },
    Write32 { addr: Num, value: Num },
    Write32Mask { addr: Num, mask: Num, value: Num },
    RfWrite { path: Num, addr: Num, value: Num },
    DelayUs { us: Num },
    Poll8 { addr: Num, mask: Num, value: Num, timeout_ms: Num },
    Poll32 { addr: Num, mask: Num, value: Num, timeout_ms: Num },
    LltInit { last_tx_page: Num, last_entry: Num },
    LoadFirmware,
}

#[derive(Debug, Deserialize)]
struct RawTable {
    #[serde(default)]
    name: String,
    ops: Vec<RawOp>,
}

/// 검증된 초기화 명령.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitOp {
    Write8 { addr: u16, value: u8 },
    Write16 { addr: u16, value: u16 },
    Write32 { addr: u16, value: u32 },
    Write32Mask { addr: u16, mask: u32, value: u32 },
    RfWrite { path: u8, addr: u8, value: u32 },
    DelayUs(u32),
    Poll8 { addr: u16, mask: u8, value: u8, timeout_ms: u32 },
    Poll32 { addr: u16, mask: u32, value: u32, timeout_ms: u32 },
    LltInit { last_tx_page: u8, last_entry: u8 },
    /// 이 위치에서 펌웨어 다운로드를 수행한다.
    LoadFirmware,
}

fn fit<T: TryFrom<u64>>(field: &'static str, n: Num) -> std::result::Result<T, InitTableError> {
    T::try_from(n.0).map_err(|_| InitTableError::Range { field, value: n.0 })
}

impl TryFrom<RawOp> for InitOp {
    type Error = InitTableError;
    fn try_from(r: RawOp) -> std::result::Result<Self, InitTableError> {
        if let RawOp::Poll8 { value, mask, .. } | RawOp::Poll32 { value, mask, .. } = &r
            && value.0 & !mask.0 != 0
        {
            return Err(InitTableError::Range { field: "masked poll value", value: value.0 });
        }
        Ok(match r {
            RawOp::Write8 { addr, value } => InitOp::Write8 { addr: fit("addr", addr)?, value: fit("value", value)? },
            RawOp::Write16 { addr, value } => InitOp::Write16 { addr: fit("addr", addr)?, value: fit("value", value)? },
            RawOp::Write32 { addr, value } => InitOp::Write32 { addr: fit("addr", addr)?, value: fit("value", value)? },
            RawOp::Write32Mask { addr, mask, value } => InitOp::Write32Mask {
                addr: fit("addr", addr)?,
                mask: fit("mask", mask)?,
                value: fit("value", value)?,
            },
            RawOp::RfWrite { path, addr, value } => {
                let path: u8 = fit("path", path)?;
                if path > 1 {
                    return Err(InitTableError::Range { field: "path", value: path as u64 });
                }
                let addr: u8 = fit("rf addr", addr)?;
                if addr > 0x3F {
                    return Err(InitTableError::Range { field: "rf addr", value: addr as u64 });
                }
                if value.0 > RF_DATA_MASK as u64 {
                    return Err(InitTableError::Range { field: "rf value", value: value.0 });
                }
                InitOp::RfWrite { path, addr, value: value.0 as u32 }
            }
            RawOp::DelayUs { us } => InitOp::DelayUs(fit("us", us)?),
            RawOp::Poll8 { addr, mask, value, timeout_ms } => InitOp::Poll8 {
                addr: fit("addr", addr)?,
                mask: fit("mask", mask)?,
                value: fit("value", value)?,
                timeout_ms: fit("timeout_ms", timeout_ms)?,
            },
            RawOp::Poll32 { addr, mask, value, timeout_ms } => InitOp::Poll32 {
                addr: fit("addr", addr)?,
                mask: fit("mask", mask)?,
                value: fit("value", value)?,
                timeout_ms: fit("timeout_ms", timeout_ms)?,
            },
            RawOp::LltInit { last_tx_page, last_entry } => {
                let last_tx_page: u8 = fit("last_tx_page", last_tx_page)?;
                let last_entry: u8 = fit("last_entry", last_entry)?;
                validate_llt(last_tx_page, last_entry)?;
                InitOp::LltInit { last_tx_page, last_entry }
            }
            RawOp::LoadFirmware => InitOp::LoadFirmware,
        })
    }
}

mod opcode {
    pub const WRITE8: u8 = 0x01;
    pub const WRITE16: u8 = 0x02;
    pub const WRITE32: u8 = 0x03;
    pub const WRITE32_MASK: u8 = 0x04;
    pub const RF_WRITE: u8 = 0x05;
    pub const DELAY_US: u8 = 0x06;
    pub const POLL8: u8 = 0x07;
    pub const POLL32: u8 = 0x08;
    pub const LLT_INIT: u8 = 0x09;
    pub const LOAD_FIRMWARE: u8 = 0x0A;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InitTable {
    pub name: String,
    pub ops: Vec<InitOp>,
}

impl InitTable {
    pub fn from_json(s: &str) -> std::result::Result<Self, InitTableError> {
        let raw: RawTable = serde_json::from_str(s)?;
        let ops = raw.ops.into_iter().map(InitOp::try_from).collect::<std::result::Result<_, _>>()?;
        Ok(Self { name: raw.name, ops })
    }

    pub fn from_binary(b: &[u8]) -> std::result::Result<Self, InitTableError> {
        let bad = |m: String| InitTableError::Binary(m);
        if b.len() < BIN_HEADER_LEN || &b[0..4] != BIN_MAGIC {
            return Err(bad("missing R8IT header".into()));
        }
        let version = u16::from_le_bytes([b[4], b[5]]);
        let rec_len = u16::from_le_bytes([b[6], b[7]]) as usize;
        let count = u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as usize;
        if version != BIN_VERSION {
            return Err(bad(format!("unsupported version {version}")));
        }
        if rec_len != BIN_RECORD_LEN {
            return Err(bad(format!("unsupported record size {rec_len}")));
        }
        let body = &b[BIN_HEADER_LEN..];
        if count.checked_mul(rec_len) != Some(body.len()) {
            return Err(bad(format!("record count {count} does not match body length {}", body.len())));
        }
        let mut ops = Vec::with_capacity(count);
        for (i, r) in body.as_chunks::<BIN_RECORD_LEN>().0.iter().enumerate() {
            let path = r[1] as u64;
            let addr = Num(u16::from_le_bytes([r[2], r[3]]) as u64);
            let value = Num(u32::from_le_bytes([r[4], r[5], r[6], r[7]]) as u64);
            let mask = Num(u32::from_le_bytes([r[8], r[9], r[10], r[11]]) as u64);
            let extra = Num(u32::from_le_bytes([r[12], r[13], r[14], r[15]]) as u64);
            let raw = match r[0] {
                opcode::WRITE8 => RawOp::Write8 { addr, value },
                opcode::WRITE16 => RawOp::Write16 { addr, value },
                opcode::WRITE32 => RawOp::Write32 { addr, value },
                opcode::WRITE32_MASK => RawOp::Write32Mask { addr, mask, value },
                opcode::RF_WRITE => RawOp::RfWrite { path: Num(path), addr, value },
                opcode::DELAY_US => RawOp::DelayUs { us: value },
                opcode::POLL8 => RawOp::Poll8 { addr, mask, value, timeout_ms: extra },
                opcode::POLL32 => RawOp::Poll32 { addr, mask, value, timeout_ms: extra },
                opcode::LLT_INIT => RawOp::LltInit { last_tx_page: value, last_entry: mask },
                opcode::LOAD_FIRMWARE => RawOp::LoadFirmware,
                op => return Err(bad(format!("record {i}: unknown opcode 0x{op:02X}"))),
            };
            ops.push(InitOp::try_from(raw)?);
        }
        Ok(Self { name: String::new(), ops })
    }

    /// 확장자/매직으로 포맷 자동 판별.
    pub fn from_file(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let data = std::fs::read(path)?;
        Ok(Self::from_bytes(&data)?)
    }

    pub fn from_bytes(data: &[u8]) -> std::result::Result<Self, InitTableError> {
        if data.starts_with(BIN_MAGIC) {
            Self::from_binary(data)
        } else {
            let s = std::str::from_utf8(data).map_err(|e| InitTableError::Binary(e.to_string()))?;
            Self::from_json(s)
        }
    }

    pub fn to_binary(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(BIN_HEADER_LEN + self.ops.len() * BIN_RECORD_LEN);
        out.extend_from_slice(BIN_MAGIC);
        out.extend_from_slice(&BIN_VERSION.to_le_bytes());
        out.extend_from_slice(&(BIN_RECORD_LEN as u16).to_le_bytes());
        out.extend_from_slice(&(self.ops.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        for op in &self.ops {
            let (code, path, addr, value, mask, extra): (u8, u8, u16, u32, u32, u32) = match *op {
                InitOp::Write8 { addr, value } => (opcode::WRITE8, 0, addr, value as u32, 0, 0),
                InitOp::Write16 { addr, value } => (opcode::WRITE16, 0, addr, value as u32, 0, 0),
                InitOp::Write32 { addr, value } => (opcode::WRITE32, 0, addr, value, 0, 0),
                InitOp::Write32Mask { addr, mask, value } => (opcode::WRITE32_MASK, 0, addr, value, mask, 0),
                InitOp::RfWrite { path, addr, value } => (opcode::RF_WRITE, path, addr as u16, value, 0, 0),
                InitOp::DelayUs(us) => (opcode::DELAY_US, 0, 0, us, 0, 0),
                InitOp::Poll8 { addr, mask, value, timeout_ms } => {
                    (opcode::POLL8, 0, addr, value as u32, mask as u32, timeout_ms)
                }
                InitOp::Poll32 { addr, mask, value, timeout_ms } => (opcode::POLL32, 0, addr, value, mask, timeout_ms),
                InitOp::LltInit { last_tx_page, last_entry } => {
                    (opcode::LLT_INIT, 0, 0, last_tx_page as u32, last_entry as u32, 0)
                }
                InitOp::LoadFirmware => (opcode::LOAD_FIRMWARE, 0, 0, 0, 0, 0),
            };
            out.push(code);
            out.push(path);
            out.extend_from_slice(&addr.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
            out.extend_from_slice(&mask.to_le_bytes());
            out.extend_from_slice(&extra.to_le_bytes());
        }
        out
    }

    /// 테이블 실행. `LoadFirmware` 위치에서 `on_firmware` 를 호출하며, 테이블에 마커가 없으면
    /// 마지막에 호출한다. `on_firmware` 가 `None` 이면 마커는 무시된다.
    #[allow(clippy::type_complexity)]
    pub fn apply<R: RegIo + ?Sized>(
        &self,
        io: &mut R,
        mut on_firmware: Option<&mut dyn FnMut(&mut R) -> Result<()>>,
    ) -> Result<()> {
        let mut fw_done = false;
        for op in &self.ops {
            match *op {
                InitOp::LoadFirmware => {
                    if let Some(f) = on_firmware.as_mut() {
                        f(io)?;
                    }
                    fw_done = true;
                }
                other => apply_op(io, other)?,
            }
        }
        if !fw_done
            && let Some(f) = on_firmware.as_mut()
        {
            f(io)?;
        }
        Ok(())
    }
}

pub(crate) fn apply_op<R: RegIo + ?Sized>(io: &mut R, op: InitOp) -> Result<()> {
    match op {
        InitOp::Write8 { addr, value } => io.write8(addr, value),
        InitOp::Write16 { addr, value } => io.write16(addr, value),
        InitOp::Write32 { addr, value } => io.write32(addr, value),
        InitOp::Write32Mask { addr, mask, value } => io.write32_mask(addr, mask, value),
        InitOp::RfWrite { path, addr, value } => crate::phy::rf_write(io, path as usize, addr, value),
        InitOp::DelayUs(us) => {
            io.delay_us(us);
            Ok(())
        }
        InitOp::Poll8 { addr, mask, value, timeout_ms } => {
            if poll_until(io, u64::from(timeout_ms) * 1000, 100, |io| Ok(io.read8(addr)? & mask == value))? {
                Ok(())
            } else {
                Err(InitTableError::PollTimeout { addr, mask: mask as u32, value: value as u32 }.into())
            }
        }
        InitOp::Poll32 { addr, mask, value, timeout_ms } => {
            if poll_until(io, u64::from(timeout_ms) * 1000, 100, |io| Ok(io.read32(addr)? & mask == value))? {
                Ok(())
            } else {
                Err(InitTableError::PollTimeout { addr, mask, value }.into())
            }
        }
        InitOp::LltInit { last_tx_page, last_entry } => llt_init(io, last_tx_page, last_entry),
        InitOp::LoadFirmware => Ok(()),
    }
}

fn validate_llt(last_tx_page: u8, last_entry: u8) -> std::result::Result<(), InitTableError> {
    if last_tx_page == 0 || last_tx_page >= last_entry {
        return Err(InitTableError::Range { field: "last_tx_page", value: last_tx_page as u64 });
    }
    Ok(())
}

fn llt_write<R: RegIo + ?Sized>(io: &mut R, address: u8, data: u8) -> Result<()> {
    io.write32(REG_LLT_INIT, LLT_OP_WRITE | ((address as u32) << 8) | data as u32)?;
    if io.poll32(REG_LLT_INIT, LLT_OP_MASK, 0, 2_000, 10)? {
        Ok(())
    } else {
        Err(DriverError::InitTable(InitTableError::LltTimeout(address)))
    }
}

/// TX 버퍼 페이지 링크드 리스트(LLT) 초기화: `0..=last_tx_page` 는 선형 체인,
/// 그 뒤 `last_tx_page+1..=last_entry` 는 RX/예약 영역 링 버퍼.
pub fn llt_init<R: RegIo + ?Sized>(io: &mut R, last_tx_page: u8, last_entry: u8) -> Result<()> {
    validate_llt(last_tx_page, last_entry)?;
    for i in 0..last_tx_page {
        llt_write(io, i, i + 1)?;
    }
    llt_write(io, last_tx_page, 0xFF)?;
    for i in (last_tx_page + 1)..last_entry {
        llt_write(io, i, i + 1)?;
    }
    llt_write(io, last_entry, last_tx_page + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::mock::MockDevice;

    const JSON: &str = r#"{
        "name": "test",
        "ops": [
            { "op": "write8", "addr": "0x0005", "value": 0 },
            { "op": "write16", "addr": 1538, "value": "0xFFFF" },
            { "op": "write32", "addr": "0x0608", "value": "0x7000_380F" },
            { "op": "write32_mask", "addr": "0x0800", "mask": "0x1", "value": "0x0" },
            { "op": "delay_us", "us": 250 },
            { "op": "poll8", "addr": "0x0006", "mask": "0x02", "value": "0x02", "timeout_ms": 1 },
            { "op": "load_firmware" },
            { "op": "rf_write", "path": 0, "addr": "0x18", "value": "0x00C06" }
        ]
    }"#;

    #[test]
    fn json_parses_hex_and_decimal() {
        let t = InitTable::from_json(JSON).unwrap();
        assert_eq!(t.name, "test");
        assert_eq!(t.ops.len(), 8);
        assert_eq!(t.ops[1], InitOp::Write16 { addr: 0x0602, value: 0xFFFF });
        assert_eq!(t.ops[2], InitOp::Write32 { addr: 0x0608, value: 0x7000_380F });
        assert_eq!(t.ops[7], InitOp::RfWrite { path: 0, addr: 0x18, value: 0xC06 });
    }

    #[test]
    fn json_rejects_bad_input() {
        assert!(InitTable::from_json(r#"{"ops":[{"op":"write8","addr":"0x10000","value":0}]}"#).is_err());
        assert!(InitTable::from_json(r#"{"ops":[{"op":"write8","addr":1,"value":256}]}"#).is_err());
        assert!(InitTable::from_json(r#"{"ops":[{"op":"frobnicate"}]}"#).is_err());
        assert!(InitTable::from_json(r#"{"ops":[{"op":"rf_write","path":2,"addr":0,"value":0}]}"#).is_err());
        assert!(InitTable::from_json(r#"{"ops":[{"op":"write8","addr":"0xZZ","value":0}]}"#).is_err());
    }

    #[test]
    fn binary_roundtrip_and_autodetect() {
        let t = InitTable::from_json(JSON).unwrap();
        let bin = t.to_binary();
        assert_eq!(&bin[..4], BIN_MAGIC);
        assert_eq!(bin.len(), BIN_HEADER_LEN + 8 * BIN_RECORD_LEN);
        let back = InitTable::from_bytes(&bin).unwrap();
        assert_eq!(back.ops, t.ops);
        assert_eq!(InitTable::from_bytes(JSON.as_bytes()).unwrap().ops, t.ops);
    }

    #[test]
    fn binary_rejects_malformed() {
        let mut bin = InitTable::from_json(JSON).unwrap().to_binary();
        assert!(InitTable::from_binary(&bin[..bin.len() - 1]).is_err()); // 잘린 레코드
        assert!(InitTable::from_binary(b"R8I").is_err());
        bin[BIN_HEADER_LEN] = 0xEE; // 알 수 없는 opcode
        assert!(InitTable::from_binary(&bin).is_err());
    }

    #[test]
    fn apply_executes_in_order_with_firmware_marker() {
        let t = InitTable::from_json(JSON).unwrap();
        let mut dev = MockDevice::new();
        dev.set32(0x0800, 0xFFFF_FFFF);
        dev.mem.insert(0x0006, 0x02);
        let mut fw_calls = Vec::new();
        let mut cb = |d: &mut MockDevice| {
            fw_calls.push(d.writes.len());
            Ok(())
        };
        t.apply(&mut dev, Some(&mut cb)).unwrap();
        assert_eq!(dev.get8(0x0005), 0);
        assert_eq!(dev.get32(0x0608), 0x7000_380F);
        assert_eq!(dev.get32(0x0800), 0xFFFF_FFFE);
        assert_eq!(dev.delayed_us, 250);
        // 펌웨어는 RF write 이전, write 4건(w8, w16, w32, w32_mask) 이후 호출
        assert_eq!(fw_calls, vec![4]);
        assert_eq!(dev.get32(0x0840), (0x18 << 20) | 0xC06);
    }

    #[test]
    fn poll_timeout_is_error() {
        let t = InitTable::from_json(r#"{"ops":[{"op":"poll8","addr":6,"mask":1,"value":1,"timeout_ms":2}]}"#)
            .unwrap();
        let mut dev = MockDevice::new();
        let err = t.apply(&mut dev, None).unwrap_err();
        assert!(matches!(err, DriverError::InitTable(InitTableError::PollTimeout { addr: 6, .. })));
    }

    #[test]
    fn firmware_called_at_end_without_marker() {
        let t = InitTable { name: String::new(), ops: vec![InitOp::Write8 { addr: 1, value: 2 }] };
        let mut dev = MockDevice::new();
        let mut called = false;
        let mut cb = |_: &mut MockDevice| {
            called = true;
            Ok(())
        };
        t.apply(&mut dev, Some(&mut cb)).unwrap();
        assert!(called);
    }

    #[test]
    fn invalid_llt_bounds_are_rejected_before_register_writes() {
        let mut dev = MockDevice::new();
        for (tx, last) in [(0, 1), (3, 3), (0xFF, 0xFE)] {
            assert!(llt_init(&mut dev, tx, last).is_err());
        }
        assert!(dev.writes.is_empty());
    }

    #[test]
    fn malformed_poll_and_binary_counts_are_rejected() {
        for op in ["poll8", "poll32"] {
            let json = format!(r#"{{"ops":[{{"op":"{op}","addr":6,"mask":1,"value":2,"timeout_ms":1}}]}}"#);
            assert!(matches!(InitTable::from_json(&json), Err(InitTableError::Range { .. })));
        }
        let mut bin = InitTable::default().to_binary();
        bin[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(InitTable::from_binary(&bin), Err(InitTableError::Binary(_))));
    }

    #[test]
    fn polls_check_the_deadline_and_zero_timeout_never_sleeps() {
        let mut dev = MockDevice::new();
        for op in [
            InitOp::Poll8 { addr: 6, mask: 1, value: 1, timeout_ms: 0 },
            InitOp::Poll32 { addr: 6, mask: 1, value: 1, timeout_ms: 0 },
        ] {
            assert!(apply_op(&mut dev, op).is_err());
            assert_eq!(dev.delayed_us, 0);
        }
        assert!(poll_until(&mut dev, 51, 50, |io| Ok(io.delayed_us == 51)).unwrap());
        assert_eq!(dev.delayed_us, 51);
    }

    #[test]
    fn llt_init_chain() {
        let mut dev = MockDevice::new();
        llt_init(&mut dev, 3, 6).unwrap();
        let w: Vec<u32> = dev
            .writes_to(REG_LLT_INIT)
            .iter()
            .map(|d| u32::from_le_bytes([d[0], d[1], d[2], d[3]]) & 0xFFFF)
            .collect();
        // (addr<<8)|data
        assert_eq!(w, vec![0x0001, 0x0102, 0x0203, 0x03FF, 0x0405, 0x0506, 0x0604]);
    }
}
