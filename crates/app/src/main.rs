//! `windrop`: USB Wi-Fi(WinUSB) + 유저모드 AWDL로 iPhone과 양방향 AirDrop을 주고받는 Windows CLI.

mod cli_log;
use cli_log::console_text;

use std::ffi::{OsStr, OsString};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windrop::pipeline::{AskMode, Pipeline, PipelineConfig, PipelineEvent, TxGating, fmt_mac};
use windrop::{persistent_mac, preferred_computer_name, sanitize_device_name};
use airdrop_stack::ReceiverEvent;
use awdl_core::{MacAddr, PcapReplayPhy, SimPhy};
use radio_phy::RadioPhy;
use windrop::radio::{self, PhyChoice, RadioAssets};
use windrop::chipset_db::{self, ChipsetFamily, SupportTier};
use win_ui::SaveDir;

const USAGE: &str = "\
Usage: windrop [options]

  --phy <auto|rtl8812bu|rtl8188cu|rtl8821cu|rtl8812au|rtl8821au|rtl8832bu|mt7612u|mt7921au|sim|pcap:PATH>  Radio backend (default: auto)
  --fw <FIRMWARE_BIN>                             Firmware file or directory (required with --phy rtl8188cu)
  --init-table <INIT_JSON_OR_BIN>                 Initialization table (required for explicit rtl8188cu unless bypassed)
  --allow-uninitialized                           Allow RTL8188CU to skip the initialization table
  --name <COMPUTER_NAME>                          AirDrop display name (default: computer name)
  --save-dir <PATH>                               Save directory (default: Downloads\\AirDrop)
  --no-ble                                        Keep AWDL awake without BLE monitoring
  --no-toast                                      Accept all requests automatically (headless testing only)
  --send <FILE>                                   Send one file (default: first discovered peer)
  --peer <MDNS_ID>                                With --send, wait for this full advertised AirDrop ID
  -h, --help                                      Show this help";

const AUMID: &str = "WinDrop.Receiver";

#[derive(Debug, Clone, PartialEq, Eq)]
enum PhyKind {
    Radio(PhyChoice),
    Pcap(PathBuf),
}

fn split_once_ascii(arg: &OsStr, separator: u8) -> Option<(&str, &OsStr)> {
    assert!(separator.is_ascii());
    let bytes = arg.as_encoded_bytes();
    let split = bytes.iter().position(|&byte| byte == separator)?;
    let prefix = std::str::from_utf8(&bytes[..split]).ok()?;
    // SAFETY: The suffix starts immediately after an ASCII character in the original OS string.
    let suffix = unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[split + 1..]) };
    Some((prefix, suffix))
}

impl PhyKind {
    fn parse(value: &OsStr) -> Result<Self, String> {
        if let Some(("pcap", path)) = split_once_ascii(value, b':') {
            if path.to_str().is_some_and(|s| s.trim().is_empty()) {
                return Err("--phy pcap: requires a capture file path".into());
            }
            return Ok(Self::Pcap(path.into()));
        }
        Ok(Self::Radio(value.to_str().ok_or("Invalid --phy value")?.parse()?))
    }
}

#[derive(Debug)]
struct Args {
    phy: PhyKind,
    fw: Option<PathBuf>,
    init_table: Option<PathBuf>,
    allow_uninitialized: bool,
    name: Option<String>,
    save_dir: Option<PathBuf>,
    no_ble: bool,
    no_toast: bool,
    send: Option<PathBuf>,
    peer: Option<String>,
}

fn parse_args(mut it: impl Iterator<Item = OsString>) -> Result<Option<Args>, String> {
    let mut args = Args {
        phy: PhyKind::Radio(PhyChoice::Auto),
        fw: None,
        init_table: None,
        allow_uninitialized: false,
        name: None,
        save_dir: None,
        no_ble: false,
        no_toast: false,
        send: None,
        peer: None,
    };
    while let Some(arg) = it.next() {
        let (flag, inline) = match split_once_ascii(&arg, b'=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (arg.to_str().ok_or("Option name is not valid Unicode")?, None),
        };
        if inline.is_some() && matches!(flag, "--allow-uninitialized" | "--no-ble" | "--no-toast" | "--help" | "-h") {
            return Err(format!("{flag} does not take a value"));
        }
        let mut value = || {
            let v = if let Some(inline) = inline {
                Some(OsString::from(inline))
            } else {
                it.next().filter(|v| !v.as_encoded_bytes().starts_with(b"--") && v != "-h")
            };
            v.filter(|v| v.to_str().is_none_or(|s| !s.trim().is_empty()))
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match flag {
            "--phy" => args.phy = PhyKind::parse(&value()?)?,
            "--fw" => args.fw = Some(value()?.into()),
            "--init-table" => args.init_table = Some(value()?.into()),
            "--allow-uninitialized" => args.allow_uninitialized = true,
            "--name" => {
                let name = value()?;
                args.name = Some(
                    name.to_str()
                        .and_then(sanitize_device_name)
                        .ok_or("--name requires a non-empty Unicode device name")?,
                );
            }
            "--save-dir" => args.save_dir = Some(value()?.into()),
            "--no-ble" => args.no_ble = true,
            "--no-toast" => args.no_toast = true,
            "--send" => args.send = Some(value()?.into()),
            "--peer" => {
                if args.peer.is_some() {
                    return Err("--peer may be specified only once".into());
                }
                let id = value()?.into_string().map_err(|_| "--peer requires a Unicode mDNS ID")?;
                if id.len() > 63 || id.contains('.') || id.chars().any(char::is_control) {
                    return Err("--peer requires one mDNS ID of up to 63 bytes without dots or control characters".into());
                }
                args.peer = Some(id);
            }
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("Unknown option: {other}")),
        }
    }
    if args.phy == PhyKind::Radio(PhyChoice::Hardware(ChipsetFamily::Rtl8188cu)) {
        if args.fw.is_none() {
            return Err("--phy rtl8188cu requires --fw".into());
        }
        if args.init_table.is_none() && !args.allow_uninitialized {
            return Err("--phy rtl8188cu requires --init-table unless --allow-uninitialized is set".into());
        }
    }
    if args.peer.is_some() && args.send.is_none() {
        return Err("--peer requires --send".into());
    }
    Ok(Some(args))
}

type OpenedPhy = (Box<dyn RadioPhy>, Option<MacAddr>, Option<SimPhy>);

fn open_hardware(args: &Args, choice: PhyChoice) -> Result<OpenedPhy, String> {
    use nusb::MaybeFuture;
    let devices = nusb::list_devices().wait().map_err(|e| format!("Cannot enumerate USB devices: {e}"))?;
    let mut targets = Vec::new();
    for info in devices {
        let Some(chip) = chipset_db::lookup(info.vendor_id(), info.product_id()) else { continue };
        if matches!(chip.tier, SupportTier::Supported5G | SupportTier::Supported24G)
            && choice.family().is_none_or(|family| family == chip.family)
        {
            targets.push((chip.tier, info));
        }
    }
    targets.sort_by_key(|(tier, _)| *tier == SupportTier::Supported24G);
    let assets = RadioAssets {
        firmware: args.fw.as_deref(),
        init_table: args.init_table.as_deref(),
        allow_uninitialized: args.allow_uninitialized,
        explicit_8188cu: choice == PhyChoice::Hardware(ChipsetFamily::Rtl8188cu),
        // The CLI keeps its environment opt-in (`WINDROP_MT7921_HW_BA` / `WINDROP_RTL8832_HW_BA`).
        hw_ba_beta: false,
    };
    let mut errors = Vec::new();
    for (_, info) in targets {
        match radio::open(info, None, &assets) {
            Ok(radio) => {
                log::info!("{} ready", radio.driver);
                return Ok((radio.phy, radio.mac, None));
            }
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() {
        Err(format!("No supported USB dongle found for {choice:?}"))
    } else {
        Err(errors.join("; "))
    }
}

/// PHY를 열고, 하드웨어 MAC이 있으면 함께 반환한다.
fn open_phy(args: &Args) -> Result<OpenedPhy, String> {
    match &args.phy {
        PhyKind::Radio(PhyChoice::Sim) => {
            // 상대편은 연결 유지용으로만 보관한다 (drop 시 RX가 NotReady가 됨)
            let (local, peer) = SimPhy::pair();
            Ok((Box::new(local), None, Some(peer)))
        }
        PhyKind::Radio(choice) => open_hardware(args, *choice),
        PhyKind::Pcap(path) => {
            let phy = PcapReplayPhy::open(path).map_err(|e| format!("Could not open pcap ({}): {e}", path.display()))?;
            Ok((Box::new(phy), None, None))
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    if let Some(path) = &args.send {
        let meta = std::fs::metadata(path).map_err(|e| format!("--send {}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("--send: Only regular files can be sent: {}", path.display()));
        }
    }
    let save_dir = match &args.save_dir {
        Some(dir) => SaveDir::new(dir).map_err(|e| format!("--save-dir {}: {e}", dir.display()))?,
        None => SaveDir::default_location().map_err(|e| format!("Could not prepare the default save directory: {e}"))?,
    };
    let (phy, hw_mac, _sim_peer) = open_phy(&args)?;
    let mac = hw_mac.unwrap_or_else(persistent_mac);

    let mut config = PipelineConfig::new(mac, args.name.clone().unwrap_or_else(preferred_computer_name), save_dir);
    config.ble_wakeup = !args.no_ble;
    config.require_mdns_id = args.peer.is_some();
    config.tx_gating = match args.phy {
        PhyKind::Radio(PhyChoice::Sim) | PhyKind::Pcap(_) => TxGating::Always,
        PhyKind::Radio(_) => TxGating::AvailabilityWindow,
    };
    config.ask_mode = if args.no_toast {
        log::warn!("--no-toast is enabled: ALL incoming AirDrop requests will be auto-accepted (testing only)");
        AskMode::AutoAccept
    } else {
        toast_mode()?
    };
    log::info!(
        "Name \"{}\" (host {}), MAC {}, save_dir {}",
        config.computer_name,
        config.hostname,
        fmt_mac(&mac),
        config.save_dir.path().display()
    );

    let pipeline = Pipeline::start(phy, config).map_err(|e| e.to_string())?;
    log::info!("Listening on [{}]:8770 (Ctrl+C to stop)", pipeline.link_local());

    let interrupted = Arc::new(AtomicBool::new(false));
    let flag = interrupted.clone();
    pipeline.runtime_handle().spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            flag.store(true, Ordering::SeqCst);
        }
    });

    let mut send_started = false;
    if let Some(ref send_path) = args.send {
        log::info!(
            "Sending {}: waiting for {}",
            send_path.display(),
            args.peer.as_deref().unwrap_or("the first discovered peer")
        );
        pipeline.set_browsing(true);
    }

    let result = loop {
        if interrupted.load(Ordering::SeqCst) {
            if args.send.is_some() {
                pipeline.cancel_send();
                break Err("Send interrupted".into());
            }
            break Ok(());
        }
        let event = match pipeline.events().recv_timeout(Duration::from_millis(200)) {
            Ok(event) => event,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if pipeline.is_running() => continue,
            Err(_) if args.send.is_some() => break Err("Engine stopped before send completed".into()),
            Err(_) => break Ok(()),
        };
        report(&event);
        if let Some(ref send_path) = args.send {
            if let Some(result) = send_result(&event) {
                break result;
            }
            if let PipelineEvent::PeerDiscovered(peer) = event
                && !send_started
                && matches_peer(args.peer.as_deref(), &peer.id)
            {
                send_started = true;
                pipeline.set_browsing(false);
                log::info!("Auto-sending {} to {}", send_path.display(), peer.display_name());
                pipeline.send_files(peer, vec![send_path.clone()], None, Arc::new(AtomicBool::new(false)));
            }
        }
    };
    while let Ok(event) = pipeline.events().try_recv() {
        report(&event);
    }
    let stats = pipeline.stop().map_err(|e| e.to_string())?;
    log::info!("Stopped: {stats:?}");
    result
}

fn matches_peer(selected_id: Option<&str>, discovered_id: &str) -> bool {
    selected_id.is_none_or(|id| id.eq_ignore_ascii_case(discovered_id))
}

fn send_result(event: &PipelineEvent) -> Option<Result<(), String>> {
    match event {
        PipelineEvent::SendCompleted { .. } => Some(Ok(())),
        PipelineEvent::SendFailed(e) => Some(Err(e.to_string())),
        _ => None,
    }
}

#[cfg(windows)]
fn toast_mode() -> Result<AskMode, String> {
    const APP_ICON_ICO: &[u8] = include_bytes!("../../../assets/windrop.ico");
    match win_ui::ensure_start_menu_shortcut_with_icon("WinDrop", AUMID, Some(APP_ICON_ICO)) {
        Ok(path) => log::debug!("Start Menu shortcut: {}", path.display()),
        Err(e) => log::warn!("Start Menu shortcut creation failed: {e}"),
    }
    Ok(AskMode::Toast { aumid: AUMID.into() })
}

#[cfg(not(windows))]
fn toast_mode() -> Result<AskMode, String> {
    let _ = AUMID;
    Err("Toast is unavailable on this platform. Use --no-toast".into())
}

fn report(event: &PipelineEvent) {
    match event {
        PipelineEvent::Receiver(ReceiverEvent::UploadCompleted(summary, _)) => {
            for file in &summary.files {
                let shown = file.display().to_string();
                let shown = shown.strip_prefix(r"\\?\").unwrap_or(&shown);
                println!("Saved: {}", console_text(shown));
            }
        }
        PipelineEvent::Receiver(ReceiverEvent::ItemsAccepted(items)) => {
            for item in items {
                println!("Received item: {}", console_text(item));
            }
        }
        PipelineEvent::Receiver(ReceiverEvent::UploadFailed(e)) => eprintln!("Receive failed: {}", console_text(e)),
        PipelineEvent::EngineStopped(Some(e)) => eprintln!("AWDL engine stopped with error: {}", console_text(e)),
        PipelineEvent::Receiver(ReceiverEvent::UploadProgress { .. })
        | PipelineEvent::BleWakeup(_)
        | PipelineEvent::AddbaDeclined { .. } => log::debug!("{event:?}"),
        other => log::info!("{other:?}"),
    }
}

fn pause_if_double_clicked(no_cli_args: bool) {
    if no_cli_args && std::io::stdin().is_terminal() {
        eprintln!("\nPress Enter to close...");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }
}

fn main() -> ExitCode {
    cli_log::init_logger(log::LevelFilter::Info);
    cli(std::env::args_os().skip(1))
}

fn cli(args: impl ExactSizeIterator<Item = OsString>) -> ExitCode {
    let no_cli_args = args.len() == 0;
    let args = match parse_args(args) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{}\n\n{USAGE}", console_text(&e));
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {}", console_text(&e));
            if no_cli_args {
                eprintln!("\n[Hardware Check] Run WinDrop GUI (start_windrop.bat) -> Tray -> Wi-Fi Dongle Settings for 1-click WinUSB setup.");
            }
            pause_if_double_clicked(no_cli_args);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(v: &[&str]) -> Result<Option<Args>, String> {
        parse_args(v.iter().map(OsString::from))
    }

    #[test]
    fn parses_all_options() {
        let a = parse(&[
            "--phy", "pcap:cap.pcap", "--fw=fw.bin", "--init-table", "init.json", "--name", "My PC",
            "--save-dir", "out", "--no-ble", "--no-toast", "--send", "photo.jpg", "--peer=0123abcdef45",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(a.phy, PhyKind::Pcap("cap.pcap".into()));
        assert_eq!(a.fw, Some("fw.bin".into()));
        assert_eq!(a.init_table, Some("init.json".into()));
        assert_eq!(a.name.as_deref(), Some("My PC"));
        assert_eq!(a.save_dir, Some("out".into()));
        assert_eq!(a.send, Some("photo.jpg".into()));
        assert_eq!(a.peer.as_deref(), Some("0123abcdef45"));
        assert!(a.no_ble && a.no_toast);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse(&["--phy", "usb"]).is_err());
        assert!(parse(&["--phy", "pcap:"]).is_err());
        assert!(parse(&["--name"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--help"]).unwrap().is_none());
        assert_eq!(parse(&["--phy", "sim"]).unwrap().unwrap().phy, PhyKind::Radio(PhyChoice::Sim));
        for args in [&["--no-toast=false"][..], &["--no-ble=no"], &["--send="], &["--send", "--no-toast"]] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        assert_eq!(parse(&["--send=--sample"]).unwrap().unwrap().send, Some("--sample".into()));
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn native_path_values_survive_separate_and_inline_arguments() {
        #[cfg(windows)]
        let path = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[b'x' as u16, 0xd800])
        };
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![b'x', 0xff])
        };
        assert!(path.to_str().is_none());
        for inline in [false, true] {
            let mut raw = Vec::new();
            for (flag, prefix) in [("--save-dir", ""), ("--send", ""), ("--phy", "pcap:")] {
                let mut value = OsString::new();
                if inline {
                    value.push(flag);
                    value.push("=");
                } else {
                    raw.push(OsString::from(flag));
                }
                value.push(prefix);
                value.push(&path);
                raw.push(value);
            }
            let args = parse_args(raw.into_iter()).unwrap().unwrap();
            let expected = PathBuf::from(&path);
            assert_eq!(args.save_dir.as_ref(), Some(&expected));
            assert_eq!(args.send.as_ref(), Some(&expected));
            assert_eq!(args.phy, PhyKind::Pcap(expected));
        }
    }

    #[test]
    fn send_requires_a_regular_file_before_starting_the_radio() {
        let dir = tempfile::tempdir().unwrap();
        let args = parse(&["--send", dir.path().to_str().unwrap()]).unwrap().unwrap();
        assert!(run(args).unwrap_err().contains("Only regular files"));
    }

    #[test]
    fn help_and_invalid_options_exit_before_radio_setup() {
        for flag in ["--help", "-h"] {
            assert_eq!(cli([OsString::from(flag)].into_iter()), ExitCode::SUCCESS);
        }
        for argv in [
            &["--invalid"][..], &["--phy=pcap: "], &["--name=\u{1b}"], &["--save-dir=   "],
            &["--send", "--no-ble"], &["--peer=0123abcdef45"], &["--send=x", "--peer="],
            &["--send=x", "--peer=   "], &["--send=x", "--peer=a.b"], &["--send=x", "--peer=a\nb"],
            &["--send=x", "--peer=first", "--peer=second"],
        ] {
            assert_eq!(cli(argv.iter().map(OsString::from)), ExitCode::from(2), "{argv:?}");
        }
    }

    #[test]
    fn paths_report_the_failing_option_and_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new_in(&dir).unwrap();
        for (flag, path) in [("--send", dir.path().join("missing")), ("--save-dir", file.path().to_owned())] {
            let raw = [OsString::from(flag), path.clone().into_os_string()];
            let args = parse_args(raw.clone().into_iter()).unwrap().unwrap();
            let error = run(args).unwrap_err();
            assert!(error.contains(flag) && error.contains(&path.display().to_string()), "{error}");
            assert_eq!(cli(raw.into_iter()), ExitCode::FAILURE);
        }
    }

    #[test]
    fn peer_selection_matches_the_full_id() {
        assert!(matches_peer(None, "another-device"));
        assert!(matches_peer(Some("0123ABCDEF45"), "0123abcdef45"));
        assert!(!matches_peer(Some("0123abcd"), "0123abcdef45"));
        assert!(!matches_peer(Some("0123abcdef45"), "0123abcdef46"));
        let too_long = "가".repeat(22);
        assert!(parse(&["--send=x", "--peer", &too_long]).unwrap_err().contains("--peer"));
    }

    #[test]
    fn explicit_options_override_launcher_defaults() {
        let args = parse(&["--phy", "auto", "--phy=sim", "--name=  작업실 PC  ", "--send=x"]).unwrap().unwrap();
        assert_eq!(args.phy, PhyKind::Radio(PhyChoice::Sim));
        assert_eq!(args.name.as_deref(), Some("작업실 PC"));
        assert!(args.peer.is_none());
    }

    #[test]
    fn one_shot_send_returns_the_transfer_result() {
        let failed = PipelineEvent::SendFailed(windrop::pipeline::SendError::PeerDeclined);
        assert_eq!(send_result(&failed), Some(Err("Transfer declined by peer".into())));
        let completed = PipelineEvent::SendCompleted { peer_name: "phone".into(), file_count: 1, bytes: 1, elapsed: Duration::from_secs(1) };
        assert_eq!(send_result(&completed), Some(Ok(())));
        assert_eq!(send_result(&PipelineEvent::Awake), None);
    }

    #[test]
    fn console_preserves_ascii_paths_and_escapes_unicode() {
        assert!(USAGE.is_ascii());
        assert_eq!(console_text("line\r\n\x1b"), r"line\r\n\u{1b}");
        assert_eq!(console_text(r"C:\사진.jpg"), r"C:\\u{c0ac}\u{c9c4}.jpg");
    }

    #[test]
    fn hardware_requires_init_table_unless_explicitly_bypassed() {
        assert_eq!(parse(&[]).unwrap().unwrap().phy, PhyKind::Radio(PhyChoice::Auto));
        assert_eq!(parse(&["--phy", "auto"]).unwrap().unwrap().phy, PhyKind::Radio(PhyChoice::Auto));
        assert!(parse(&["--phy", "rtl8188cu", "--fw", "fw.bin"]).unwrap_err().contains("--init-table"));
        assert!(parse(&["--phy=rtl8188cu", "--fw=fw.bin", "--init-table=init.json"]).is_ok());
        assert!(parse(&["--phy=rtl8188cu", "--fw=fw.bin", "--allow-uninitialized"]).is_ok());
        assert!(parse(&["--allow-uninitialized=false"]).is_err());
        assert!(parse(&["--phy=pcap:cap.pcap"]).is_ok());
    }

    #[test]
    fn missing_explicit_firmware_fails_before_creating_the_save_directory() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("out");
        for table in ["--init-table=init.json", "--allow-uninitialized"] {
            let raw = ["--phy=rtl8188cu".into(), table.into(), "--save-dir".into(), save_dir.clone().into_os_string()];
            assert!(parse_args(raw.clone().into_iter()).unwrap_err().contains("--fw"));
            assert_eq!(cli(raw.into_iter()), ExitCode::from(2));
            assert!(!save_dir.exists());
        }
    }


}
