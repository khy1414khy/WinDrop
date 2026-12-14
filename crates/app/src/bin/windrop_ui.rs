//! `windrop-ui`: Dynamic Island 스타일 양방향 AirDrop GUI (트레이 상주, 콘솔 창 없음).
//!
//! - 화면 상단 중앙의 ARGB 레이어드 창에 GDI+로 플로팅 바(상단 팝업) UI를 60 FPS로 그린다.
//! - 수신 요청(Ask)은 확장된 상단 팝업의 `수락`/`거절` 버튼으로 응답한다.
//! - 동글이 없어도 `동글 미연결` 상태로 계속 실행되며, 주기적으로 다시 연결을 시도한다.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[path = "windrop_ui/dongle.rs"]
mod dongle;
#[path = "windrop_ui/model.rs"]
mod model;
#[path = "windrop_ui/strings.rs"]
mod strings;
#[path = "windrop_ui/prefs.rs"]
mod prefs;
#[cfg(windows)]
#[path = "windrop_ui/gfx.rs"]
mod gfx;
#[cfg(windows)]
#[path = "windrop_ui/logger.rs"]
mod logger;
#[cfg(windows)]
#[path = "windrop_ui/render.rs"]
mod render;
#[cfg(windows)]
#[path = "windrop_ui/showcase.rs"]
mod showcase;
#[cfg(windows)]
#[path = "windrop_ui/tray.rs"]
mod tray;
#[cfg(windows)]
#[path = "windrop_ui/window.rs"]
mod window;
#[cfg(windows)]
#[path = "windrop_ui/worker.rs"]
mod worker;

use std::ffi::{OsStr, OsString};
use std::iter::Peekable;
use std::path::PathBuf;
use std::process::ExitCode;
use std::slice::Iter;

pub use windrop::radio::PhyChoice;

/// `windrop-ui.exe` 명령행 옵션.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiArgs {
    pub phy: PhyChoice,
    pub fw: Option<PathBuf>,
    pub init_table: Option<PathBuf>,
    pub name: Option<String>,
    pub save_dir: Option<PathBuf>,
    pub no_ble: bool,
    /// 시작할 때의 표시 언어 (`--lang` > 저장된 언어 설정 > Windows 표시 언어).
    pub lang: strings::Lang,
    /// 트레이 `언어` 메뉴에 선택된 것으로 표시할 항목 (`--lang`이 있으면 그 언어, 없으면 저장된 설정).
    pub lang_pref: strings::LangPref,
}

fn split_option(arg: &OsStr) -> (Option<&str>, Option<&OsStr>) {
    let bytes = arg.as_encoded_bytes();
    if bytes.starts_with(b"--") && let Some(i) = bytes.iter().position(|&b| b == b'=') {
        // SAFETY: ASCII '=' is a character boundary in the OS string's self-synchronizing encoding.
        let value = unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[i + 1..]) };
        (std::str::from_utf8(&bytes[..i]).ok(), Some(value))
    } else {
        (arg.to_str(), None)
    }
}

const USAGE: &str = "\
Usage: windrop-ui [options]
       windrop-ui --render-icon [FILE]
       windrop-ui --render-showcase [DIR] [--lang all|en|ko|ja|zh]

  --phy <auto|rtl8812bu|rtl8188cu|rtl8821cu|rtl8812au|rtl8821au|rtl8832bu|mt7612u|mt7921au|sim>  Select the radio backend (default: auto)
  --fw <PATH>                          Use this dongle firmware file or directory
  --init-table <PATH>                  Use this initialization table
  --name <NAME>                        Set the AirDrop display name
  --save-dir <PATH>                    Save received files in this directory
  --no-ble                             Keep AWDL awake without BLE monitoring
  --lang <en|ko|ja|zh>                 Set the UI language for this run (default: the tray
                                       Language setting, or the Windows display language)
                                       Use all with --render-showcase to render every language
  -h, --help                           Print this help and exit";

#[derive(Debug, PartialEq, Eq)]
enum UiCommand {
    Help,
    Run(UiArgs),
    RenderIcon(PathBuf),
    RenderShowcase(PathBuf, Option<strings::Lang>),
}

fn option_value<'a>(
    inline: Option<&'a OsStr>,
    rest: &mut Peekable<Iter<'a, OsString>>,
) -> Option<&'a OsStr> {
    inline.or_else(|| {
        rest.next_if(|arg| !arg.as_encoded_bytes().starts_with(b"--") && *arg != "-h")
            .map(OsString::as_os_str)
    })
}

/// `saved_lang`(저장된 언어 설정)은 `--lang` 없이 GUI를 시작할 때만, `detect_lang`(Windows 표시 언어)은
/// 설정이 `Auto`이거나 `--lang` 없이 쇼케이스를 그릴 때만 호출한다.
fn parse_ui_args(
    raw: &[OsString],
    saved_lang: impl FnOnce() -> strings::LangPref,
    detect_lang: impl FnOnce() -> strings::Lang,
) -> Result<UiCommand, String> {
    let mut args = UiArgs {
        phy: PhyChoice::Auto,
        fw: None,
        init_table: None,
        name: None,
        save_dir: None,
        no_ble: false,
        lang: strings::Lang::default(),
        lang_pref: strings::LangPref::default(),
    };
    let mut lang = None;
    let mut render = None;
    let mut gui_option = None;
    let mut help = false;
    let mut it = raw.iter().peekable();
    while let Some(arg) = it.next() {
        let (flag, inline) = split_option(arg);
        let flag = flag.ok_or("Option name is not valid Unicode")?;
        let mut value = || {
            option_value(inline, &mut it)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match flag {
            "-h" | "--help" | "--no-ble" if inline.is_some() => {
                return Err(format!("{flag} does not take a value"));
            }
            "-h" | "--help" => help = true,
            "--render-icon" | "--render-showcase" => {
                if render.is_some() {
                    return Err("Choose only one render mode".into());
                }
                let default = if flag == "--render-icon" { "assets/windrop.ico" } else { "docs/assets" };
                let path = option_value(inline, &mut it).unwrap_or(OsStr::new(default));
                if path.is_empty() {
                    return Err(format!("{flag} requires a non-empty path"));
                }
                render = Some((flag, PathBuf::from(path)));
            }
            "--lang" => {
                let code = value()?.to_str().ok_or("Invalid --lang value")?;
                lang = Some(if code == "all" {
                    None
                } else {
                    Some(strings::Lang::from_str_opt(code)
                        .ok_or_else(|| format!("Unsupported --lang value: {code}"))?)
                });
            }
            _ => {
                gui_option = Some(flag);
                match flag {
                    "--no-ble" => args.no_ble = true,
                    "--phy" => {
                        let phy = value()?;
                        args.phy = phy.to_str().ok_or("Invalid --phy value")?.parse()?;
                    }
                    "--fw" => args.fw = Some(value()?.into()),
                    "--init-table" => args.init_table = Some(value()?.into()),
                    "--save-dir" => {
                        let path = value()?;
                        if path.to_str().is_some_and(|s| s.trim().is_empty()) {
                            return Err("--save-dir requires a non-blank path".into());
                        }
                        args.save_dir = Some(path.into());
                    }
                    "--name" => {
                        args.name = Some(value()?.to_str()
                            .and_then(windrop::sanitize_device_name)
                            .ok_or("--name requires a non-empty Unicode device name")?);
                    }
                    _ => return Err(format!("Unknown option: {flag}")),
                }
            }
        }
    }

    let command = if let Some((mode, path)) = render {
        if let Some(flag) = gui_option {
            return Err(format!("{flag} cannot be used with {mode}"));
        }
        if mode == "--render-icon" {
            if lang.is_some() {
                return Err("--lang cannot be used with --render-icon".into());
            }
            UiCommand::RenderIcon(path)
        } else {
            UiCommand::RenderShowcase(path, lang.unwrap_or_else(|| Some(detect_lang())))
        }
    } else {
        let cli = lang.map(|lang| lang.ok_or("--lang all requires --render-showcase")).transpose()?;
        (args.lang_pref, args.lang) = strings::LangPref::startup(cli, saved_lang, detect_lang);
        UiCommand::Run(args)
    };
    Ok(if help { UiCommand::Help } else { command })
}

// GUI subsystem programs launched from a terminal may have no standard handles.
// Keep redirected handles intact; attach to the parent only for a missing stream.
fn write_message(message: &str, error: bool) -> std::io::Result<()> {
    use std::io::{self, Write};
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(process_id: u32) -> i32;
        }
        let handle = if error { io::stderr().as_raw_handle() } else { io::stdout().as_raw_handle() };
        if handle.is_null() || handle as isize == -1 {
            // SAFETY: ATTACH_PARENT_PROCESS takes no pointers or owned handles.
            unsafe { AttachConsole(u32::MAX); }
        }
    }
    if error { writeln!(io::stderr().lock(), "{message}") }
    else { writeln!(io::stdout().lock(), "{message}") }
}

fn report_error(message: &str, status: u8) -> ExitCode {
    let _ = write_message(&format!("windrop-ui: {message}"), true);
    ExitCode::from(status)
}

#[cfg(windows)]
fn run_ui(args: UiArgs) -> ExitCode {
    // 기존 인스턴스만 로그 파일을 관리한다.
    let Some(_instance_guard) = window::acquire_single_instance() else {
        return ExitCode::SUCCESS;
    };
    logger::init();
    log::info!("windrop-ui starting: {args:?}");
    const APP_ICON_ICO: &[u8] = include_bytes!("../../../../assets/windrop.ico");
    if let Err(e) = win_ui::ensure_start_menu_shortcut_with_icon("WinDrop", "WinDrop.Receiver", Some(APP_ICON_ICO)) {
        log::warn!("Start Menu shortcut creation failed: {e}");
    }
    let status = window::run(args);
    if status != ExitCode::SUCCESS {
        let _ = write_message(r"WinDrop GUI failed. See %LOCALAPPDATA%\WinDrop\ui.log for details.", true);
    }
    status
}

#[cfg(any(windows, test))]
fn prepare_save_dir(args: &UiArgs) -> Result<(), String> {
    if let Some(path) = &args.save_dir {
        win_ui::SaveDir::new(path).map_err(|e| format!("Cannot use --save-dir {}: {e}", path.display()))?;
    }
    Ok(())
}

#[cfg(windows)]
fn run_command(command: UiCommand, raw: &[OsString], launch: bool) -> ExitCode {
    use std::process::{Command, Stdio};
    let result = match command {
        UiCommand::Run(args) => {
            if let Err(e) = prepare_save_dir(&args) {
                return report_error(&e, 1);
            }
            if !launch {
                return run_ui(args);
            }
            std::env::current_exe().and_then(|exe| {
                Command::new(exe).args(raw)
                    .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
                    .spawn()
            }).map(|_| ()).map_err(|e| format!("Could not start the GUI: {e}"))
        }
        UiCommand::RenderIcon(path) => showcase::export_app_icon(&path),
        UiCommand::RenderShowcase(path, Some(lang)) => showcase::export_showcase(&path, lang),
        UiCommand::RenderShowcase(path, None) => showcase::export_all_locales(&path),
        UiCommand::Help => unreachable!(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => report_error(&e, 1),
    }
}

#[cfg(not(windows))]
fn run_command(_: UiCommand, _: &[OsString], _: bool) -> ExitCode {
    report_error("This interface requires Windows. Use windrop instead.", 1)
}

fn dispatch(
    raw: &[OsString],
    run: impl FnOnce(UiCommand, &[OsString], bool) -> ExitCode,
) -> ExitCode {
    let (launch, raw) = match raw.split_first() {
        Some((first, rest)) if first == "--launch" => (true, rest),
        _ => (false, raw),
    };
    #[cfg(windows)]
    if raw.iter().any(|a| a == "--install-winusb" || a == "--restore-wifi") {
        let invalid = ExitCode::from(strings::helper_exit::INVALID_INSTANCE_ID as u8);
        let Some(args) = raw.iter().map(|arg| arg.to_str().map(str::to_owned)).collect::<Option<Vec<_>>>() else {
            return invalid;
        };
        return dongle::dispatch_helper(&args).unwrap_or(invalid);
    }
    match parse_ui_args(raw, strings::LangPref::load, strings::Lang::detect) {
        Ok(UiCommand::Help) => match write_message(USAGE, false) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => report_error(&format!("Could not write help: {e}"), 1),
        },
        Ok(command) => run(command, raw, launch),
        Err(e) => report_error(&format!("{e}\nUse --help for usage."), 2),
    }
}

fn main() -> ExitCode {
    let raw: Vec<_> = std::env::args_os().skip(1).collect();
    dispatch(&raw, run_command)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<UiCommand, String> {
        // 테스트는 사용자의 실제 언어 설정 파일을 읽지 않는다.
        parse_ui_args(
            &args.iter().map(OsString::from).collect::<Vec<_>>(),
            strings::LangPref::default,
            strings::Lang::detect,
        )
    }

    #[test]
    fn defaults_to_hardware() {
        let UiCommand::Run(args) = parse(&[]).unwrap() else { panic!("expected GUI") };
        assert_eq!(args.phy, PhyChoice::Auto);
    }

    #[test]
    fn gui_and_showcase_default_to_detected_language() {
        use strings::{Lang, LangPref};

        let UiCommand::Run(args) = parse_ui_args(&[], LangPref::default, || Lang::Ja).unwrap() else {
            panic!("expected GUI");
        };
        assert_eq!((args.lang, args.lang_pref), (Lang::Ja, LangPref::Auto));
        // 쇼케이스 렌더는 GUI 언어 설정을 읽지 않고 Windows 표시 언어만 따른다.
        let showcase_ignores_setting = || -> LangPref { panic!("showcase must not read the Language setting") };
        assert_eq!(
            parse_ui_args(&["--render-showcase".into()], showcase_ignores_setting, || Lang::Ko),
            Ok(UiCommand::RenderShowcase("docs/assets".into(), Some(Lang::Ko))),
        );
    }

    #[test]
    fn gui_language_prefers_cli_then_saved_setting_then_windows() {
        use strings::{Lang, LangPref};

        let run = |raw: &[&str], saved: Option<LangPref>, windows: Option<Lang>| {
            let raw: Vec<OsString> = raw.iter().map(OsString::from).collect();
            let command = parse_ui_args(
                &raw,
                || saved.expect("--lang must not read the saved setting"),
                || windows.expect("an explicit language must not detect Windows"),
            );
            let Ok(UiCommand::Run(args)) = command else { panic!("expected GUI") };
            (args.lang_pref, args.lang)
        };
        // 1. --lang이 저장된 설정과 Windows 언어보다 우선한다 (둘 다 읽지 않는다).
        assert_eq!(run(&["--lang", "ko"], None, None), (LangPref::Fixed(Lang::Ko), Lang::Ko));
        assert_eq!(run(&["--lang=zh", "--no-ble"], None, None), (LangPref::Fixed(Lang::Zh), Lang::Zh));
        // 2. --lang이 없으면 저장된 고정 언어가 Windows 언어보다 우선한다.
        assert_eq!(run(&[], Some(LangPref::Fixed(Lang::Ja)), None), (LangPref::Fixed(Lang::Ja), Lang::Ja));
        assert_eq!(run(&["--phy", "sim"], Some(LangPref::Fixed(Lang::En)), None), (LangPref::Fixed(Lang::En), Lang::En));
        // 3. 저장된 설정이 Auto(기본값)면 Windows 표시 언어를 따른다.
        assert_eq!(run(&[], Some(LangPref::Auto), Some(Lang::Zh)), (LangPref::Auto, Lang::Zh));
        assert_eq!(run(&[], Some(LangPref::default()), Some(Lang::Ko)), (LangPref::Auto, Lang::Ko));
    }

    #[test]
    fn explicit_language_skips_detection() {
        use strings::Lang;

        let unexpected_detection = || panic!("explicit --lang must skip detection");
        let unexpected_setting = || -> strings::LangPref { panic!("explicit --lang must skip the saved setting") };
        for (code, lang) in [("en", Lang::En), ("ko", Lang::Ko), ("ja", Lang::Ja), ("zh", Lang::Zh)] {
            let raw = ["--lang".into(), code.into()];
            let UiCommand::Run(args) = parse_ui_args(&raw, unexpected_setting, unexpected_detection).unwrap() else {
                panic!("expected GUI");
            };
            assert_eq!((args.lang, args.lang_pref), (lang, strings::LangPref::Fixed(lang)));
            let raw = ["--render-showcase".into(), format!("--lang={code}").into()];
            assert_eq!(
                parse_ui_args(&raw, unexpected_setting, unexpected_detection),
                Ok(UiCommand::RenderShowcase("docs/assets".into(), Some(lang))),
            );
        }
        assert_eq!(
            parse_ui_args(&["--render-showcase".into(), "--lang=all".into()], unexpected_setting, unexpected_detection),
            Ok(UiCommand::RenderShowcase("docs/assets".into(), None)),
        );
    }

    #[test]
    fn parses_sim_and_paths() {
        let UiCommand::Run(args) = parse(&[
            "--phy", "sim", "--fw=firmware file", "--init-table", "init.json",
            "--name", " Alex PC ", "--save-dir=--received files", "--lang=ko", "--no-ble",
        ]).unwrap() else { panic!("expected GUI") };
        assert_eq!(args.phy, PhyChoice::Sim);
        assert_eq!(args.fw, Some("firmware file".into()));
        assert_eq!(args.init_table, Some("init.json".into()));
        assert_eq!(args.save_dir, Some("--received files".into()));
        assert_eq!(args.name.as_deref(), Some("Alex PC"));
        assert_eq!(args.lang, strings::Lang::Ko);
        assert!(args.no_ble);
    }

    #[test]
    fn help_and_render_are_one_shot_commands() {
        assert_eq!(parse(&["--help"]), Ok(UiCommand::Help));
        assert_eq!(parse(&["-h"]), Ok(UiCommand::Help));
        assert_eq!(parse(&["--render-icon"]), Ok(UiCommand::RenderIcon("assets/windrop.ico".into())));
        assert_eq!(parse(&["--render-showcase", "--lang", "all"]),
            Ok(UiCommand::RenderShowcase("docs/assets".into(), None)));
        assert_eq!(parse(&["--lang=ko", "--render-showcase", "test images"]),
            Ok(UiCommand::RenderShowcase("test images".into(), Some(strings::Lang::Ko))));
    }

    #[test]
    fn invalid_options_cannot_start_the_gui_or_renderer() {
        for args in [
            &["--bogus"][..], &["--phy", "usb"], &["--lang", "all"], &["--lang=xx"],
            &["--fw"], &["--init-table", "-h"], &["--save-dir="], &["--save-dir", "--no-ble"],
            &["--save-dir=   "], &["--save-dir", " \t "],
            &["--name", "  "], &["--name", "--help"], &["--no-ble=false"], &["--help=1"],
            &["--render-icon="], &["--render-showcase", "--lang"], &["--render-showcase", "--bogus"],
            &["--render-icon", "--render-showcase"], &["--no-ble", "--render-icon"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn launcher_returns_help_or_usage_error_without_running_a_command() {
        for (arg, expected) in [
            ("--help", ExitCode::SUCCESS),
            ("--bogus", ExitCode::from(2)),
            ("--launch", ExitCode::from(2)),
        ] {
            let raw = ["--launch".into(), arg.into()];
            let status = dispatch(&raw, |_, _, _| panic!("unexpected command for {arg}"));
            assert_eq!(status, expected, "{arg}");
        }
    }

    #[test]
    fn launcher_forwards_gui_arguments_without_changing_paths() {
        let raw = ["--launch".into(), "--save-dir".into(), "  received files  ".into()];
        let status = dispatch(&raw, |command, forwarded, launch| {
            let UiCommand::Run(args) = command else { panic!("expected GUI") };
            assert!(launch);
            assert_eq!(forwarded, &raw[1..]);
            assert_eq!(args.save_dir, Some("  received files  ".into()));
            ExitCode::SUCCESS
        });
        assert_eq!(status, ExitCode::SUCCESS);
    }

    #[test]
    fn save_dir_rejects_existing_file_before_launch() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let raw = ["--save-dir".into(), file.path().as_os_str().into()];
        let UiCommand::Run(args) = parse_ui_args(&raw, strings::LangPref::default, strings::Lang::detect).unwrap() else { panic!("expected GUI") };
        assert!(prepare_save_dir(&args).unwrap_err().contains("--save-dir"));
        assert!(file.path().is_file());
    }
}
