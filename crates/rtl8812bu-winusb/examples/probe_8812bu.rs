use std::ffi::OsString;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use radio_phy::{ChannelWidth, RadioPhy, validate_channel_width};
use rtl8812bu_winusb::driver::FirmwareSource;
use rtl8812bu_winusb::io::BulkIo;
use rtl8812bu_winusb::{PhyConfig, Rtl8812buPhy, Rtw8822bTables};

const CHANNELS: [u8; 7] = [36, 44, 149, 153, 157, 161, 6];
const USAGE: &str = "Usage: probe_8812bu [--channel N] [--dwell-ms N]
Default sweep: 36, 44, 149, 153, 157, 161, 6 (20 MHz).
Capture time per channel: 100..=15000 ms (default 1500).";
const POLL_INTERVAL: Duration = Duration::from_millis(1);
const MAX_SAMPLES: usize = 5;

fn options(args: &[OsString]) -> Result<(Option<u8>, Duration), String> {
    let mut channel = None;
    let mut dwell_ms = None;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args.next().and_then(|s| s.to_str());
        match flag.to_str() {
            Some("--channel") if channel.is_none() => {
                let ch = value.and_then(|s| s.parse().ok()).ok_or("--channel requires a channel number")?;
                validate_channel_width(ch, ChannelWidth::Bw20).map_err(|e| e.to_string())?;
                channel = Some(ch);
            }
            Some("--dwell-ms") if dwell_ms.is_none() => {
                dwell_ms = Some(value.and_then(|s| s.parse().ok()).filter(|n| (100..=15000).contains(n))
                    .ok_or("--dwell-ms requires 100..=15000 ms")?);
            }
            _ => return Err(format!("unknown or repeated option {flag:?}")),
        }
    }
    Ok((channel, Duration::from_millis(dwell_ms.unwrap_or(1500))))
}

fn is_awdl_action(frame: &[u8]) -> bool {
    frame.first() == Some(&0xD0)
        && frame.get(16..22) == Some(&[0x00, 0x25, 0x00, 0xFF, 0x94, 0x73])
        && frame.get(24..29) == Some(&[0x7F, 0x00, 0x17, 0xF2, 0x08])
}

fn capture(
    radio: &mut Rtl8812buPhy,
    channel: u8,
    dwell: Duration,
) -> Result<(), radio_phy::PhyError> {
    radio.set_channel_width(channel, ChannelWidth::Bw20)?;

    // Let queued USB data from initialization or the previous channel drain.
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_millis(50) {
        if radio.rx()?.is_none() {
            thread::sleep(POLL_INTERVAL);
        }
    }

    let band = if channel <= 14 { "2.4 GHz" } else { "5 GHz" };
    println!("Capturing on channel {channel} ({band}, Bw20) for {} ms...", dwell.as_millis());
    let mut frames = 0u64;
    let mut actions = 0u64;
    let mut samples = Vec::with_capacity(MAX_SAMPLES);
    let start = Instant::now();
    while start.elapsed() < dwell {
        let Some(frame) = radio.rx()? else {
            thread::sleep(POLL_INTERVAL);
            continue;
        };
        if frame.channel != channel {
            continue;
        }
        frames += 1;
        if is_awdl_action(&frame.payload) {
            actions += 1;
        }
        if samples.len() < MAX_SAMPLES {
            samples.push((frame.rssi_dbm, frame.rx_rate));
        }
    }

    println!("Channel {channel}: 802.11 frames={frames}, AWDL Action frames={actions}");
    if samples.is_empty() {
        println!("  No RSSI/rate samples");
    }
    for (index, (rssi, rate)) in samples.into_iter().enumerate() {
        let rssi = if rssi == 0 { "n/a".into() } else { format!("{rssi} dBm") };
        let rate = rate.map_or_else(|| "n/a".into(), |code| format!("0x{code:02X}"));
        println!("  Sample {}: RSSI={rssi}, RX rate code={rate}", index + 1);
    }
    Ok(())
}

fn run(channel: Option<u8>, dwell: Duration) -> Result<(), Box<dyn std::error::Error>> {
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let firmware = FirmwareSource::File(assets.join("firmware/rtw8822b_fw.bin"));
    let tables = Rtw8822bTables::from_file(assets.join("rtw8822b_tables.json"))?;
    println!("Opening a supported RTL8812BU/RTL8822BU WLAN interface...");
    let channels = channel.as_ref().map_or(CHANNELS.as_slice(), std::slice::from_ref);
    let mut config = PhyConfig::new(firmware, tables);
    config.channel = channels[0];
    let mut radio = Rtl8812buPhy::open(config)?;
    let speed = radio.transport().usb_speed();
    let e = radio.efuse();
    println!("chip_cut=0x{:X} rfe_option=0x{:02X} (profile {}) crystal_cap=0x{:02X} (applied 0x{:02X})",
        radio.chip_cut(), e.raw_rfe_option, e.rfe_option, e.raw_crystal_cap, e.crystal_cap & 0x3f);
    println!("efuse.mac_addr={:02X?} mac_addr={:02X?} usb_speed={speed:?}", e.mac_addr, radio.mac_addr());
    for &channel in channels {
        capture(&mut radio, channel, dwell).map_err(|e| format!("channel {channel} (Bw20): {e}"))?;
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if matches!(args.as_slice(), [flag] if flag == "--help" || flag == "-h") {
        println!("{USAGE}");
        return std::process::ExitCode::SUCCESS;
    }
    let (channel, dwell) = match options(&args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            return std::process::ExitCode::from(2);
        }
    };
    match run(channel, dwell) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Probe failed: {}", error.to_string().escape_default());
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_channels_and_dwell_before_opening_usb() {
        let parse = |args: &[&str]| options(&args.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(parse(&[]).unwrap(), (None, Duration::from_millis(1500)));
        for (ch, ms) in [(14, 100), (165, 15000)] {
            let args = ["--dwell-ms", &ms.to_string(), "--channel", &ch.to_string()];
            assert_eq!(parse(&args).unwrap(), (Some(ch), Duration::from_millis(ms)));
        }
        for args in [
            &["--channel", "38"][..], &["--dwell-ms", "99"], &["--dwell-ms", "15001"],
            &["--channel"], &["--other"], &["--channel", "6", "--channel", "44"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
}
