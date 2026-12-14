//! mt792x_usb.c and mt792x_regs.h, Linux v6.14. Register addresses are physical USB addresses.
use crate::{Result, error, usb::Io};
use std::{
    thread::sleep,
    time::{Duration, Instant},
};

pub(crate) const CHIP: u32 = 0x7001_0200;
pub(crate) const CONN: u32 = 0x7c06_00f0;
pub(crate) const DL: u32 = 0x7400_0008;

fn register(io: &mut dyn Io, addr: u32, data: &mut [u8; 4], write: bool, uhw: bool) -> Result<()> {
    let (kind, request) = match (write, uhw) {
        (false, false) => (0xdf, 0x63),
        (true, false) => (0x5f, 0x66),
        (false, true) => (0xde, 1),
        (true, true) => (0x5e, 2),
    };
    io.control(kind, request, (addr >> 16) as u16, addr as u16, data)
}

pub(crate) fn read(io: &mut dyn Io, addr: u32) -> Result<u32> {
    let mut b = [0; 4];
    register(io, addr, &mut b, false, false)?;
    Ok(u32::from_le_bytes(b))
}

fn write(io: &mut dyn Io, addr: u32, val: u32) -> Result<()> {
    register(io, addr, &mut val.to_le_bytes(), true, false)
}

pub(crate) fn update(io: &mut dyn Io, addr: u32, clear: u32, set: u32) -> Result<()> {
    let value = read(io, addr)? & !clear | set;
    write(io, addr, value)
}

fn uhw_update(io: &mut dyn Io, addr: u32, clear: u32, set: u32) -> Result<()> {
    let mut b = [0; 4];
    register(io, addr, &mut b, false, true)?;
    let value = u32::from_le_bytes(b) & !clear | set;
    register(io, addr, &mut value.to_le_bytes(), true, true)
}

fn poll(io: &mut dyn Io, addr: u32, mask: u32, value: u32, ms: u64, uhw: bool) -> Result<()> {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        let mut b = [0; 4];
        register(io, addr, &mut b, false, uhw)?;
        if u32::from_le_bytes(b) & mask == value {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(error(format!(
                "timeout polling register {addr:#010x} for {value:#x} (mask {mask:#x})"
            )));
        }
        sleep(Duration::from_millis(2));
    }
}

pub(crate) fn firmware_ready(io: &mut dyn Io) -> Result<()> {
    poll(io, CONN, 3, 3, 1500, false)
}

const EP_RESET: u32 = 0x7401_1890;
const RESET_MASK: u32 = 0x0070_03f0;

/// mt792xu_epctl_rst_opt(false). Linux uses the UHW request (bmRequestType 0x5e/0xde),
/// whose recipient bits WinUSB decodes as "endpoint" and validates wIndex 0x1890 as
/// endpoint 0x90, failing with ERROR_INVALID_PARAMETER. The regular vendor request
/// reaches the same SSUSB register (hardware read-back verified on 0E8D:7961).
fn ep_reset_opt_off(io: &mut dyn Io) -> Result<()> {
    update(io, EP_RESET, RESET_MASK, 0)
}

pub(crate) fn wfsys_reset(io: &mut dyn Io) -> Result<()> {
    ep_reset_opt_off(io)?;
    let reset = 0x7000_2600;
    uhw_update(io, reset, 0, 1)?;
    sleep(Duration::from_micros(20));
    uhw_update(io, reset, 1, 0)?;
    register(io, 0x7400_0a24, &mut [0; 4], true, true)?;
    poll(io, 0x7400_0a20, 1 << 22, 1 << 22, 2000, true)
}

pub(crate) fn dma_init(io: &mut dyn Io) -> Result<()> {
    if read(io, CHIP)? & 0xffff != 0x7961 {
        return Err(error("unexpected MT7961 chip ID"));
    }
    if read(io, CONN)? & 3 != 0 {
        wfsys_reset(io)?;
    }
    io.control(0x5f, 4, 0, 1, &mut [])?;
    poll(io, CONN, 1, 1, 500, false)?;
    for (idx, base) in [
        (0, 0x80),
        (1, 0xc0),
        (2, 0x100),
        (3, 0x140),
        (4, 0x180),
        (16, 0x280),
        (17, 0x2c0),
    ] {
        update(io, 0x7c02_4600 + idx * 4, 0xffff00ff, base << 16 | 4)?;
    }
    let glo = 0x7c02_4208;
    update(io, glo, 1 << 27, (1 << 28) | (1 << 21) | (1 << 9) | 5)?;
    let sched = 0x7c02_6000;
    update(io, sched + 0x10, 0xffff0000, 0xffe00000)?;
    update(io, sched + 0x0c, 1 << 16, 0)?;
    update(io, sched + 0x1c, 0x0fff0fff, 1)?;
    for i in 0..16 {
        write(io, sched + 0x20 + i * 4, if i < 5 { 0x0fff0003 } else { 0 })?;
    }
    for (i, v) in [
        0x32013201, 0x32013201, 0x55555444, 0x55555444, 0x76540132, 0xfedcba98,
    ]
    .into_iter()
    .enumerate()
    {
        write(io, sched + 0x60 + i as u32 * 4, v)?;
    }
    update(io, 0x5400_0120, 0, 2)?;
    // One RXD per transfer. Disable USB aggregation and its size/time thresholds.
    update(io, 0x7400_0018, (1 << 21) | (1 << 19) | 0xffff, 0x00d40000)?;
    update(io, 0x7400_000c, 0xff, 0)?;
    poll(io, glo, 8, 0, 1000, false)?;
    update(io, glo, 4, 0)?;
    update(io, 0x7c02_7030, 0, 1 << 6)?;
    update(io, glo, 0, 4)?;
    ep_reset_opt_off(io)?;
    write(io, 0x0041_f23c, 0)
}

pub(crate) fn monitor_mac(io: &mut dyn Io) -> Result<()> {
    // Raw MPDUs must keep their 802.11 header and A-MSDU contents.
    update(io, 0x820c_d000, (1 << 19) | (1 << 15), 0)?;
    update(io, 0x820c_d004, 0xfff8, 1536 << 3)?;
    for idx in 0..20 {
        update(io, 0x820d_4230, 0x3ff, idx | 1 << 12)?;
        poll(io, 0x820d_4230, 1 << 31, 0, 50, false)?;
    }
    update(io, 0x820e_9008, 0xc3000000, 0x03000000)?;
    update(io, 0x820e_7000, 0xfff8, 1536 << 3 | 1 << 23)?;
    update(io, 0x820e_40f4, 0x3f, 0x6003f)
}

pub(crate) fn timing(io: &mut dyn Io, ch: u8) -> Result<()> {
    let arb = 0x820e_3080;
    update(io, arb, 0, 0x300)?;
    sleep(Duration::from_micros(1));
    let result = (|| {
        write(io, 0x820e_4090, 48 << 16 | 231)?;
        write(io, 0x820e_4094, 28 << 16 | 60)?;
        let sifs = if ch <= 14 { 10 } else { 16 };
        write(io, 0x820e_40a4, 9 << 24 | sifs << 16 | 2 << 10 | 360)?;
        update(io, 0x820e_2084, 0x3fff, 0x49)
    })();
    let resume = update(io, arb, 0x300, 0);
    result.and(resume)
}
