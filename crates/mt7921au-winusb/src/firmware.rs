//! Linux mt76_connac_mcu.h defines the big-endian patch and little-endian WM formats.
use crate::{Result, error, word};

pub(crate) const PATCH: &[u8] =
    include_bytes!("../../../assets/firmware/WIFI_MT7961_patch_mcu_1_2_hdr.bin");
pub(crate) const RAM: &[u8] = include_bytes!("../../../assets/firmware/WIFI_RAM_CODE_MT7961_1.bin");

#[derive(Debug)]
pub(crate) struct Region<'a> {
    pub addr: u32,
    pub mode: u32,
    pub bytes: &'a [u8],
}

const NEED_RESPONSE: u32 = 1 << 31;

pub(crate) fn patch(bytes: &[u8]) -> Result<Vec<Region<'_>>> {
    let bad = || error("invalid MT7961 patch header or section");
    let hdr = bytes.get(..96).ok_or_else(bad)?;
    let be = |s: &[u8], p| u32::from_be_bytes(s[p..p + 4].try_into().unwrap());
    if &hdr[16..20] != b"ALPS" || be(hdr, 32) != 0x44332211 {
        return Err(bad());
    }
    let n = be(hdr, 44) as usize;
    if n == 0 || n > (bytes.len() - 96) / 64 {
        return Err(bad());
    }
    let end = 96 + n * 64;
    bytes[96..end]
        .as_chunks::<64>()
        .0
        .iter()
        .map(|sec| {
            let offset = be(sec, 4) as usize;
            let size = be(sec, 8) as usize;
            let addr = be(sec, 12);
            let len = be(sec, 16);
            let key = be(sec, 20);
            if be(sec, 0) & 0xffff != 2
                || offset < end
                || len == 0
                || addr.checked_add(len - 1).is_none()
            {
                return Err(bad());
            }
            let data = bytes
                .get(offset..)
                .and_then(|s| s.get(..size))
                .and_then(|s| s.get(..len as usize))
                .ok_or_else(bad)?;
            let mode = match key >> 24 {
                _ if key == u32::MAX => 0,
                0 => 0,
                1 => 9 | ((key & 3) << 1),
                2 => 0x49,
                _ => return Err(bad()),
            };
            Ok(Region {
                addr,
                mode: NEED_RESPONSE | mode,
                bytes: data,
            })
        })
        .collect()
}

pub(crate) fn ram(bytes: &[u8]) -> Result<(Vec<Region<'_>>, u32)> {
    let bad = || error("invalid MT7961 RAM image or region table");
    let end = bytes.len().checked_sub(36).ok_or_else(bad)?;
    let hdr = &bytes[end..];
    if hdr[0] != 0x0d || hdr[2] == 0 || crc32fast::hash(&bytes[..bytes.len() - 4]) != word(hdr, 32)
    {
        return Err(bad());
    }
    let table = end.checked_sub(40 * usize::from(hdr[2])).ok_or_else(bad)?;
    let mut payload = &bytes[..table];
    let mut regions = Vec::new();
    let mut entry = 0;
    for r in bytes[table..end].as_chunks::<40>().0 {
        let (addr, len, flags) = (word(r, 16), word(r, 20), r[24]);
        let (data, rest) = payload.split_at_checked(len as usize).ok_or_else(bad)?;
        payload = rest;
        if flags & 0x40 != 0 {
            continue;
        }
        if len == 0 || addr.checked_add(len - 1).is_none() {
            return Err(bad());
        }
        if flags & 0x20 != 0 {
            entry = addr;
        }
        let mut mode = NEED_RESPONSE | u32::from(flags & 6);
        if flags & 1 != 0 {
            mode |= 9;
        }
        if flags & 16 != 0 {
            mode |= 64;
        }
        regions.push(Region {
            addr,
            mode,
            bytes: data,
        });
    }
    // Optional release information between the region data and descriptors is host-only.
    if regions.is_empty() {
        return Err(bad());
    }
    Ok((regions, entry))
}
