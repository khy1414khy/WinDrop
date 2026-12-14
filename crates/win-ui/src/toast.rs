//! Toast 알림 XML 생성, Start Menu AUMID 바로가기, 수락/거절 결정 채널.

/// 사용자의 수신 결정.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Decline,
}

impl Decision {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn from_arguments(s: &str) -> Option<Self> {
        match s {
            "accept" => Some(Self::Accept),
            "decline" => Some(Self::Decline),
            _ => None,
        }
    }
}

/// XML 텍스트/속성 값 이스케이프.
pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            // XML 1.0에서 허용되지 않는 문자: LoadXml 실패 방지
            '\u{FFFE}' | '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

/// 수락/거절 버튼이 있는 Toast XML 생성.
pub fn build_toast_xml(sender: &str, summary: &str) -> String {
    format!(
        "<toast scenario=\"reminder\"><visual><binding template=\"ToastGeneric\">\
<text>{}</text><text>{}</text></binding></visual>\
<actions>\
<action content=\"Accept\" arguments=\"accept\" activationType=\"foreground\"/>\
<action content=\"Decline\" arguments=\"decline\" activationType=\"foreground\"/>\
</actions></toast>",
        escape_xml(sender),
        escape_xml(summary)
    )
}

#[cfg(windows)]
pub use imp::{
    ToastPrompter, ensure_start_menu_shortcut, ensure_start_menu_shortcut_with_icon,
    prompt_accept_dialog,
};

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::Result;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Once};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{
        ToastActivatedEventArgs, ToastDismissedEventArgs, ToastFailedEventArgs, ToastNotification,
        ToastNotificationManager, ToastNotifier,
    };
    use windows::Win32::Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE};
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, IPersistFile,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
        SHChangeNotify, ShellLink,
    };
    use windows::core::{GUID, HSTRING, IInspectable, Interface, Ref};

    /// PKEY_AppUserModel_ID
    const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
        pid: 5,
    };

    struct ShellApartment;

    impl ShellApartment {
        fn enter() -> windows::core::Result<Option<Self>> {
            let status = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if status == RPC_E_CHANGED_MODE {
                // The caller already owns a different apartment on this thread.
                return Ok(None);
            }
            status.ok()?;
            Ok(Some(Self))
        }
    }

    impl Drop for ShellApartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    /// 현재 exe 를 가리키는 `.lnk` 를 Start Menu 에 만들고 AUMID 를 설정한다.
    /// 비패키지 exe 가 Toast 를 띄우려면 필요. 이미 있으면 덮어쓴다. 바로가기 경로 반환.
    pub fn ensure_start_menu_shortcut(app_name: &str, aumid: &str) -> Result<PathBuf> {
        ensure_start_menu_shortcut_with_icon(app_name, aumid, None)
    }

    /// 현재 exe 를 가리키는 `.lnk` 를 Start Menu 에 만들고 AUMID 와 아이콘(`.ico`)을 설정한다.
    pub fn ensure_start_menu_shortcut_with_icon(
        app_name: &str,
        aumid: &str,
        icon_ico: Option<&[u8]>,
    ) -> Result<PathBuf> {
        let _apartment = ShellApartment::enter()?;
        let exe = std::env::current_exe()?;
        let safe_name = crate::sanitize_file_name(app_name);
        let lnk = crate::save_dir::known_folder(&FOLDERID_Programs)?.join(format!("{safe_name}.lnk"));
        let existed = lnk.exists();
        let mut icon_changed = false;
        let icon_path = icon_ico.and_then(|bytes| {
            let base = crate::save_dir::known_folder(&FOLDERID_LocalAppData).ok()?;
            let dir = base.join("WinDrop");
            std::fs::create_dir_all(&dir).ok()?;
            let path = dir.join(format!("{safe_name}.ico"));
            // 내용이 이미 같으면 불필요한 디스크 쓰기를 피한다.
            if std::fs::read(&path).ok().as_deref() != Some(bytes) {
                std::fs::write(&path, bytes).ok()?;
                icon_changed = true;
            }
            Some(path)
        });
        let refresh = needs_icon_refresh(icon_path.is_some(), existed, icon_changed);
        create_shortcut(&exe, &lnk, aumid, icon_path.as_deref(), refresh)?;
        Ok(lnk)
    }

    /// `SHCNE_ASSOCCHANGED`는 탐색기 전체의 아이콘 캐시를 다시 읽게 해(바탕화면 깜박임·지연)
    /// 매 실행마다 보내면 안 된다. 바로가기가 새로 생겼거나 아이콘 내용이 바뀐 경우에만 보낸다.
    fn needs_icon_refresh(has_icon: bool, shortcut_existed: bool, icon_changed: bool) -> bool {
        has_icon && (!shortcut_existed || icon_changed)
    }

    fn create_shortcut(exe: &Path, lnk: &Path, aumid: &str, icon: Option<&Path>, refresh: bool) -> Result<()> {
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(exe.as_os_str()))?;
            if let Some(dir) = exe.parent() {
                link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
            }
            if let Some(ico) = icon {
                link.SetIconLocation(&HSTRING::from(ico.as_os_str()), 0)?;
            }
            let store: IPropertyStore = link.cast()?;
            let pv = PROPVARIANT::from(aumid);
            store.SetValue(&PKEY_APP_USER_MODEL_ID, &pv)?;
            store.Commit()?;
            let file: IPersistFile = link.cast()?;
            if let Some(parent) = lnk.parent() {
                std::fs::create_dir_all(parent)?;
            }
            file.Save(&HSTRING::from(lnk.as_os_str()), true)?;
            if refresh {
                SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
            }
        }
        Ok(())
    }

    /// Toast 로 수신 확인을 묻고 결정을 채널로 전달한다.
    pub struct ToastPrompter {
        notifier: ToastNotifier,
        tx: Sender<Decision>,
    }

    fn prompt_reply(tx: Sender<Decision>) -> impl Fn(Decision) + Clone {
        let once = Arc::new(Once::new());
        move |decision| once.call_once(|| { let _ = tx.send(decision); })
    }

    impl ToastPrompter {
        pub fn new(aumid: &str) -> Result<(Self, Receiver<Decision>)> {
            let notifier =
                ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(aumid))?;
            let (tx, rx) = channel();
            Ok((Self { notifier, tx }, rx))
        }

        /// Toast 를 표시한다. 사용자가 버튼을 누르면 `Decision` 이 전송되고, 닫으면 `Decline`.
        pub fn prompt(&self, sender: &str, summary: &str) -> Result<()> {
            let doc = XmlDocument::new()?;
            doc.LoadXml(&HSTRING::from(build_toast_xml(sender, summary)))?;
            let toast = ToastNotification::CreateToastNotification(&doc)?;

            let reply = prompt_reply(self.tx.clone());
            let activate = reply.clone();
            toast.Activated(&TypedEventHandler::new(move |_, args: Ref<IInspectable>| {
                let decision = args
                    .as_ref()
                    .and_then(|i| i.cast::<ToastActivatedEventArgs>().ok())
                    .and_then(|a| a.Arguments().ok())
                    .and_then(|s| Decision::from_arguments(&s.to_string()));
                activate(decision.unwrap_or(Decision::Decline));
                Ok(())
            }))?;
            let dismiss = reply.clone();
            toast.Dismissed(&TypedEventHandler::new(
                move |_, _: Ref<ToastDismissedEventArgs>| {
                    dismiss(Decision::Decline);
                    Ok(())
                },
            ))?;
            toast.Failed(&TypedEventHandler::new(move |_, _: Ref<ToastFailedEventArgs>| {
                reply(Decision::Decline);
                Ok(())
            }))?;
            self.notifier.Show(&toast)?;
            Ok(())
        }
    }

    /// Windows 10 집중 지원/알림 숨김과 무관하게 항상 화면 최상단에 수락/거절 창을 띄운다.
    /// `timeout` 경과 시 자동으로 닫히며 `Decision::Decline` 을 반환한다.
    pub fn prompt_accept_dialog(sender: &str, summary: &str, timeout: std::time::Duration) -> Decision {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBoxTimeoutW(
                hwnd: *mut core::ffi::c_void,
                text: *const u16,
                caption: *const u16,
                utype: u32,
                wlanguageid: u16,
                dwmilliseconds: u32,
            ) -> i32;
        }
        const MB_YESNO: u32 = 0x0000_0004;
        const MB_ICONQUESTION: u32 = 0x0000_0020;
        const MB_SETFOREGROUND: u32 = 0x0001_0000;
        const MB_TOPMOST: u32 = 0x0004_0000;
        const IDYES: i32 = 6;

        if timeout.is_zero() {
            return Decision::Decline;
        }
        let title = "WinDrop — Incoming AirDrop";
        let wide_msg = dialog_text(sender, summary);
        let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let ms = crate::timer::finite_timeout_ms(timeout);

        let ret = unsafe {
            MessageBoxTimeoutW(
                std::ptr::null_mut(),
                wide_msg.as_ptr(),
                wide_title.as_ptr(),
                MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND | MB_TOPMOST,
                0,
                ms,
            )
        };
        if ret == IDYES { Decision::Accept } else { Decision::Decline }
    }

    fn dialog_text(sender: &str, summary: &str) -> Vec<u16> {
        let clean = |field: &str| -> String {
            field.chars().map(|c| {
                if crate::is_bidi_control(c) || c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                    char::REPLACEMENT_CHARACTER
                } else {
                    c
                }
            }).collect()
        };
        format!("\"{}\" wants to send via AirDrop:\n\n{}\n\nAccept and save?", clean(sender), clean(summary))
            .encode_utf16().chain([0]).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Com::COINIT_MULTITHREADED;

        #[test]
        fn balances_com_initialization_and_preserves_an_existing_apartment() {
            std::thread::spawn(|| unsafe {
                {
                    let _first = ShellApartment::enter().unwrap().unwrap();
                    let _nested = ShellApartment::enter().unwrap().unwrap();
                }
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
                assert!(ShellApartment::enter().unwrap().is_none());
                assert_eq!(CoInitializeEx(None, COINIT_APARTMENTTHREADED), RPC_E_CHANGED_MODE);
                CoUninitialize();
            }).join().unwrap();
        }

        #[test]
        fn shell_icon_cache_is_refreshed_only_when_the_shortcut_icon_changes() {
            assert!(!needs_icon_refresh(false, false, false));
            assert!(!needs_icon_refresh(true, true, false), "unchanged launch must not flush Explorer");
            assert!(needs_icon_refresh(true, false, false));
            assert!(needs_icon_refresh(true, true, true));
        }

        #[test]
        fn delivers_only_one_decision_per_toast() {
            let (tx, rx) = channel();
            let reply = prompt_reply(tx);
            let dismiss = reply.clone();
            reply(Decision::Accept);
            dismiss(Decision::Decline);
            assert_eq!(rx.try_recv(), Ok(Decision::Accept));
            assert!(rx.try_recv().is_err());
        }

        #[test]
        fn dialog_text_replaces_untrusted_controls_and_preserves_its_layout() {
            let message = dialog_text("민수\0📱\n\u{2066}س\u{2069}", "사진\u{202e}gpj.exe\r\t\u{85}\u{2028}\u{2029}");
            let (terminator, text) = message.split_last().unwrap();
            assert_eq!(*terminator, 0);
            assert_eq!(String::from_utf16(text).unwrap(),
                "\"민수�📱��س�\" wants to send via AirDrop:\n\n사진�gpj.exe�����\n\nAccept and save?");
        }

        #[test]
        fn dialog_declines_when_the_deadline_has_passed() {
            assert_eq!(prompt_accept_dialog("", "", std::time::Duration::ZERO), Decision::Decline);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_special_chars() {
        assert_eq!(escape_xml("a<b>&\"'"), "a&lt;b&gt;&amp;&quot;&apos;");
        assert_eq!(escape_xml("x\u{0}y"), "xy");
        assert_eq!(escape_xml("김철수"), "김철수");
    }

    #[test]
    fn strips_xml_noncharacters() {
        assert_eq!(escape_xml("a\u{FFFE}b\u{FFFF}c"), "abc");
    }

    #[test]
    fn builds_xml_with_buttons_and_escaping() {
        let x = build_toast_xml("<iPhone & co>", "photo \"1\".jpg");
        assert!(x.contains("&lt;iPhone &amp; co&gt;"));
        assert!(x.contains("photo &quot;1&quot;.jpg"));
        assert!(x.contains("content=\"Accept\" arguments=\"accept\" activationType=\"foreground\""));
        assert!(x.contains("content=\"Decline\" arguments=\"decline\" activationType=\"foreground\""));
        assert!(!x.contains("<iPhone"));
    }

    #[test]
    fn decision_mapping() {
        assert_eq!(Decision::from_arguments("accept"), Some(Decision::Accept));
        assert_eq!(Decision::from_arguments("decline"), Some(Decision::Decline));
        assert_eq!(Decision::from_arguments("x"), None);
    }
}
