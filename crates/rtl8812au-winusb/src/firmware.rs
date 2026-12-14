use crate::{Chip, DriverError, Result, io::RegIo};
pub(crate) const MCUFW: u16 = 0x80;
pub(crate) const READY: u8 = 0xc6;

/// Legacy 8051 image. The 32-byte header is never sent to chip RAM.
pub(crate) fn payload(chip: Chip, image: &[u8]) -> Result<&[u8]> {
    let (h, body) = image
        .split_at_checked(32)
        .ok_or_else(|| DriverError::Firmware("short legacy header".into()))?;
    let signature = u16::from_le_bytes([h[0], h[1]]) & 0xfff0;
    let expected = match chip {
        Chip::Rtl8812au => 0x9500,
        Chip::Rtl8821au => 0x2100,
    };
    if signature != expected
        || body.is_empty()
        || body.len() > 8 * 4096
        || usize::from(u16::from_le_bytes([h[12], h[13]])) != body.len()
    {
        return Err(DriverError::Firmware(format!(
            "invalid {chip:?} image, signature {signature:#06x}, {} payload bytes",
            body.len()
        )));
    }
    Ok(body)
}
pub(crate) fn download(io: &mut impl RegIo, chip: Chip, body: &[u8]) -> Result<()> {
    crate::mac::reset_8051(io, chip)?;
    io.write8_set(MCUFW, 1)?;
    let write_result = (|| {
        for attempt in 0..10 {
            if io.read8(MCUFW)? & 1 != 0 {
                break;
            }
            if attempt == 9 {
                return Err(DriverError::Timeout("MCU download enable".into()));
            }
            io.write8_set(MCUFW, 1)?;
            io.delay_us(20_000);
        }
        io.write8_clr(MCUFW + 2, 8)?;
        io.write8_set(MCUFW, 4)?; // W1C previous checksum report
        for (page, data) in body.chunks(4096).enumerate() {
            io.write8_mask(MCUFW + 2, 7, page as u8)?;
            let mut offset = 0;
            while offset < data.len() {
                let n = match data.len() - offset {
                    196.. => 196,
                    8.. => 8,
                    _ => 1,
                };
                io.write_block(0x1000 + offset as u16, &data[offset..offset + n])?;
                offset += n;
            }
        }
        if !io.check_hw_ready(MCUFW, 4, 1)? {
            return Err(DriverError::Timeout("MCU firmware checksum".into()));
        }
        Ok(())
    })();
    let disable = io.write8_clr(MCUFW, 1);
    write_result.and(disable)?;
    let value = io.read8(MCUFW)?;
    io.write8(MCUFW, (value | 2) & !0x40)?;
    crate::mac::reset_8051(io, chip)?;
    let mut status = 0;
    for _ in 0..10 {
        status = io.read8(MCUFW)?;
        if status != 0xff && status & READY == READY {
            return Ok(());
        }
        io.delay_us(20_000);
    }
    Err(DriverError::Timeout(format!(
        "8051 firmware start (MCUFWDL={status:#04x})"
    )))
}

// A mailbox becoming free only acknowledges receipt. Wait for C2H 0x11.
pub(crate) fn calibrate_8821a(
    io: &mut impl crate::io::Transport,
    b: &crate::efuse::Board,
    t: crate::channel::Tuning,
) -> Result<()> {
    use radio_phy::ChannelWidth::*;
    if !io.check_hw_ready(crate::regs::REG_HMETFR, 1, 0)? {
        return Err(DriverError::Timeout("IQK mailbox busy".into()));
    }
    let bandwidth = match t.width {
        Bw20 => 1,
        Bw40 => 2,
        Bw80 => 4,
    };
    let band = if t.center > 14 { 0x20 } else { 0x10 };
    let pa5 = (b.amps >> 3) & 1;
    let rf = pa5 | ((b.amps & 4) >> 1);
    io.write_block(0x1d0, &[0x45, t.center, band | bandwidth, rf])?;
    for _ in 0..500 {
        if io
            .poll_rx_with(crate::packets::iqk_finished)?
            .unwrap_or(false)
        {
            return Ok(());
        }
        io.delay_us(1000);
    }
    Err(DriverError::Timeout(
        "firmware IQ calibration completion".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundled_legacy_headers_match_chip_and_declared_size() {
        for (chip, len, version) in [(Chip::Rtl8812au, 27030, 52), (Chip::Rtl8821au, 31898, 42)] {
            let image = chip.firmware();
            assert_eq!(image.len(), len);
            assert_eq!(u16::from_le_bytes([image[4], image[5]]), version);
            assert_eq!(payload(chip, image).unwrap().len(), len - 32);
            let other = if chip == Chip::Rtl8812au {
                Chip::Rtl8821au
            } else {
                Chip::Rtl8812au
            };
            assert!(payload(other, image).is_err());
            for bad in [&image[..8], &image[..32], &image[..len - 1]] {
                assert!(payload(chip, bad).is_err());
            }
            let mut oversized = image[..32].to_vec();
            oversized.resize(32 + 32769, 0);
            oversized[12..14].copy_from_slice(&32769u16.to_le_bytes());
            assert!(payload(chip, &oversized).is_err());
        }
    }
}

