use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Result};

use crate::gfx::{Fonts, Surface};
use crate::{render, strings::{Lang, LangPref, Strings}};

pub const CALLBACK: u32 = WM_APP + 1;
pub const SHOW_HIDE: usize = 1;
pub const OPEN: usize = 2;
pub const AUTOSTART: usize = 3;
pub const SOUND: usize = 4;
pub const EXIT: usize = 6;
pub const SEND: usize = 7;
pub const DONGLE: usize = 8;
pub const HW_BA_BETA: usize = 9;
pub const RENAME: usize = 10;
/// `언어` 하위 메뉴의 첫 명령 ID. [`LANG_CHOICES`] 순서대로 연속된 ID를 써서 라디오 묶음으로 다룬다.
pub const LANG_AUTO: usize = 20;
const LANG_CHOICES: [LangPref; 5] = [
    LangPref::Auto,
    LangPref::Fixed(Lang::En),
    LangPref::Fixed(Lang::Ko),
    LangPref::Fixed(Lang::Ja),
    LangPref::Fixed(Lang::Zh),
];

/// 트레이 명령 ID가 `언어` 하위 메뉴 항목이면 그 설정을 돌려준다.
pub fn lang_choice(id: usize) -> Option<LangPref> {
    LANG_CHOICES.get(id.checked_sub(LANG_AUTO)?).copied()
}

/// 언어 이름은 UI 언어와 무관하게 그 언어로 적고, `자동` 항목만 현재 UI 언어를 따른다.
fn lang_label(pref: LangPref, t: &Strings) -> &'static str {
    match pref {
        LangPref::Auto => t.tray_lang_auto,
        LangPref::Fixed(lang) => lang.native_name(),
    }
}

fn icon_id(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn register_icon(mut notify: impl FnMut(NOTIFY_ICON_MESSAGE) -> bool) -> bool {
    // A failed tooltip update can leave our icon registered in Explorer.
    if !notify(NIM_ADD) && !notify(NIM_MODIFY) {
        return false;
    }
    notify(NIM_SETVERSION);
    true
}

pub struct Tray {
    data: NOTIFYICONDATAW,
    installed: bool,
    retry: Instant,
}

fn icon_surface(fonts: &Fonts, width: i32, height: i32) -> Option<Surface> {
    let width = if width > 0 { width } else { 16 };
    let height = if height > 0 { height } else { 16 };
    let surface = Surface::new(width, height)?;
    let scale = width.min(height) as f32 / 32.0;
    render::emblem(&surface.canvas(fonts, scale)?, width as f32 / (2.0 * scale),
        height as f32 / (2.0 * scale), 15.0, 1.0, 0.0);
    Some(surface)
}

fn menu_flags(drop_alignment: i32) -> TRACK_POPUP_MENU_FLAGS {
    let alignment = if drop_alignment == 0 { TPM_LEFTALIGN } else { TPM_RIGHTALIGN };
    TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | alignment
}

impl Tray {
    pub fn new(hwnd: HWND, fonts: &Fonts) -> Option<Self> {
        let (width, height) = unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
        let icon = icon_surface(fonts, width, height)?.icon()?;
        Some(Self {
            data: NOTIFYICONDATAW {
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
                uCallbackMessage: CALLBACK,
                hIcon: icon,
                Anonymous: NOTIFYICONDATAW_0 { uVersion: NOTIFYICON_VERSION_4 },
                ..icon_id(hwnd)
            },
            installed: false,
            retry: Instant::now(),
        })
    }

    pub fn tooltip(&mut self, label: &str) {
        let mut tip = [0; 128];
        let mut len = 0;
        for c in label.chars() {
            if len + c.len_utf16() >= tip.len() { break }
            len += c.encode_utf16(&mut tip[len..]).len();
        }
        self.data.szTip = tip;
        if self.installed {
            self.installed = unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data) }.as_bool();
        }
    }

    pub fn reset(&mut self) {
        self.installed = false;
        self.retry = Instant::now();
    }

    pub fn ensure(&mut self, now: Instant) {
        if !self.installed && now >= self.retry {
            self.installed = register_icon(|msg| unsafe { Shell_NotifyIconW(msg, &self.data) }.as_bool());
            self.retry = now + Duration::from_secs(2);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
            let _ = DestroyIcon(self.data.hIcon);
        }
    }
}

/// `언어` 하위 메뉴를 만들어 `menu`에 붙이고 현재 선택에 라디오 표시를 한다.
/// 붙은 뒤에는 `menu`와 함께 파괴된다.
fn append_language_menu(menu: HMENU, selected: LangPref, t: &Strings) -> Result<()> {
    let sub = unsafe { CreatePopupMenu()? };
    let result = (|| unsafe {
        for (i, pref) in LANG_CHOICES.into_iter().enumerate() {
            AppendMenuW(sub, MF_STRING, LANG_AUTO + i, &HSTRING::from(lang_label(pref, t)))?;
        }
        let first = LANG_AUTO as u32;
        let checked = LANG_CHOICES.iter().position(|pref| *pref == selected).unwrap_or(0) as u32;
        CheckMenuRadioItem(sub, first, first + LANG_CHOICES.len() as u32 - 1, first + checked, MF_BYCOMMAND.0)?;
        AppendMenuW(menu, MF_POPUP, sub.0 as usize, &HSTRING::from(t.tray_language))
    })();
    if result.is_err() {
        unsafe { let _ = DestroyMenu(sub); }
    }
    result
}

/// 트레이 메뉴를 그릴 때의 앱 상태.
#[derive(Debug, Clone, Copy)]
pub struct MenuState {
    pub visible: bool,
    pub sound: bool,
    /// 실험적 고속 HW Block Ack 설정 (`hw_block_ack_beta`).
    pub hw_ba_beta: bool,
    /// 선택·전송 중이 아니어서 파이프라인을 다시 시작해도 되는가.
    pub can_start: bool,
    pub lang: LangPref,
}

fn fill_menu(menu: HMENU, state: MenuState, autostart: bool, t: &Strings) -> Result<()> {
    let MenuState { visible, sound, hw_ba_beta, can_start, lang } = state;
    unsafe {
        let checked = |on| if on { MF_CHECKED } else { MF_UNCHECKED };
        let available = if can_start { MF_STRING } else { MF_STRING | MF_GRAYED };
        AppendMenuW(menu, MF_STRING, SHOW_HIDE, &HSTRING::from(if visible { t.tray_hide } else { t.tray_show }))?;
        AppendMenuW(menu, available, SEND, &HSTRING::from(t.tray_send))?;
        AppendMenuW(menu, MF_STRING, OPEN, &HSTRING::from(t.tray_open))?;
        AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
        AppendMenuW(menu, available, DONGLE, &HSTRING::from(t.tray_dongle))?;
        AppendMenuW(menu, available, RENAME, &HSTRING::from(t.tray_rename))?;
        AppendMenuW(menu, checked(autostart), AUTOSTART, &HSTRING::from(t.tray_autostart))?;
        AppendMenuW(menu, checked(sound), SOUND, &HSTRING::from(t.tray_sound))?;
        // 켜고 끌 때 동글을 다시 열므로 전송 중에는 바꿀 수 없다.
        AppendMenuW(menu, available | checked(hw_ba_beta), HW_BA_BETA, &HSTRING::from(t.tray_hw_ba_beta))?;
    }
    append_language_menu(menu, lang, t)?;
    unsafe {
        AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
        AppendMenuW(menu, MF_STRING, EXIT, &HSTRING::from(t.tray_exit))
    }
}

pub fn menu(hwnd: HWND, pos: POINT, state: MenuState, t: &Strings) -> Result<usize> {
    let menu = unsafe { CreatePopupMenu()? };
    let result = fill_menu(menu, state, win_ui::autostart::is_enabled(), t).map(|()| unsafe {
        let _ = SetForegroundWindow(hwnd);
        let choice = TrackPopupMenu(menu, menu_flags(GetSystemMetrics(SM_MENUDROPALIGNMENT)), pos.x, pos.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = Shell_NotifyIconW(NIM_SETFOCUS, &icon_id(hwnd));
        choice.0 as usize
    });
    unsafe { let _ = DestroyMenu(menu); }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_renders_at_the_requested_small_icon_dimensions() {
        let _graphics = crate::gfx::Gdiplus::startup().unwrap();
        let fonts = Fonts::new();
        for (width, height, expected) in [
            (16, 16, (16, 16)), (24, 24, (24, 24)), (48, 40, (48, 40)), (0, 0, (16, 16)),
        ] {
            let surface = icon_surface(&fonts, width, height).unwrap();
            assert_eq!((surface.width, surface.height), expected);
        }
    }

    #[test]
    fn language_submenu_is_localized_and_radio_checks_the_selection() {
        use crate::strings::strings;

        fn text(menu: HMENU, item: u32, by: MENU_ITEM_FLAGS) -> String {
            let mut buf = [0u16; 64];
            let len = unsafe { GetMenuStringW(menu, item, Some(&mut buf), by) };
            String::from_utf16_lossy(&buf[..len.max(0) as usize])
        }

        for (lang, title, auto) in [
            (Lang::En, "Language", "Auto (Windows)"),
            (Lang::Ko, "언어", "자동 (Windows)"),
            (Lang::Ja, "言語", "自動 (Windows)"),
            (Lang::Zh, "语言", "自动 (Windows)"),
        ] {
            for (selected_index, selected) in LANG_CHOICES.into_iter().enumerate() {
                // 화면에 띄우지 않고 실제 팝업 메뉴 객체만 만들어 검사한다.
                let menu = unsafe { CreatePopupMenu() }.unwrap();
                let state = MenuState { visible: true, sound: true, hw_ba_beta: false, can_start: true, lang: selected };
                fill_menu(menu, state, false, strings(lang)).unwrap();
                let count = unsafe { GetMenuItemCount(Some(menu)) };
                let (pos, sub) = (0..count)
                    .map(|pos| (pos, unsafe { GetSubMenu(menu, pos) }))
                    .find(|(_, sub)| !sub.0.is_null())
                    .expect("language submenu");
                assert_eq!(text(menu, pos as u32, MF_BYPOSITION), title);
                assert_eq!(text(menu, EXIT as u32, MF_BYCOMMAND), strings(lang).tray_exit);
                assert_eq!(unsafe { GetMenuItemCount(Some(sub)) }, 5);
                let labels: Vec<_> = (0..5).map(|i| text(sub, (LANG_AUTO + i) as u32, MF_BYCOMMAND)).collect();
                assert_eq!(labels, [auto, "English", "한국어", "日本語", "中文"], "{lang:?}");
                for (i, choice) in LANG_CHOICES.into_iter().enumerate() {
                    let mut item = MENUITEMINFOW {
                        cbSize: size_of::<MENUITEMINFOW>() as u32,
                        fMask: MENU_ITEM_MASK(MIIM_FTYPE.0 | MIIM_STATE.0),
                        ..Default::default()
                    };
                    unsafe { GetMenuItemInfoW(sub, (LANG_AUTO + i) as u32, false, &mut item) }.unwrap();
                    let is_selected = i == selected_index;
                    assert_eq!(item.fState.0 & MFS_CHECKED.0 != 0, is_selected, "{lang:?} {selected:?} item {i}");
                    assert_eq!(item.fType.0 & MFT_RADIOCHECK.0 != 0, is_selected, "{lang:?} {selected:?} item {i}");
                    assert_eq!(lang_choice(LANG_AUTO + i), Some(choice));
                }
                unsafe { DestroyMenu(menu) }.unwrap();
            }
        }
        for id in [0, SHOW_HIDE, RENAME, EXIT, LANG_AUTO - 1, LANG_AUTO + 5, usize::MAX] {
            assert_eq!(lang_choice(id), None, "{id}");
        }
    }

    #[test]
    fn hw_block_ack_beta_item_is_localized_checked_and_locked_during_transfers() {
        use crate::strings::strings;

        for lang in [Lang::En, Lang::Ko, Lang::Ja, Lang::Zh] {
            for (hw_ba_beta, can_start) in [(false, true), (true, true), (true, false), (false, false)] {
                let menu = unsafe { CreatePopupMenu() }.unwrap();
                let state = MenuState { visible: true, sound: true, hw_ba_beta, can_start, lang: LangPref::Auto };
                fill_menu(menu, state, false, strings(lang)).unwrap();
                let mut buf = [0u16; 64];
                let len = unsafe { GetMenuStringW(menu, HW_BA_BETA as u32, Some(&mut buf), MF_BYCOMMAND) };
                assert_eq!(String::from_utf16_lossy(&buf[..len.max(0) as usize]), strings(lang).tray_hw_ba_beta);
                let mut item = MENUITEMINFOW {
                    cbSize: size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_STATE,
                    ..Default::default()
                };
                unsafe { GetMenuItemInfoW(menu, HW_BA_BETA as u32, false, &mut item) }.unwrap();
                assert_eq!(item.fState.0 & MFS_CHECKED.0 != 0, hw_ba_beta, "{lang:?}");
                assert_eq!(item.fState.0 & MFS_GRAYED.0 != 0, !can_start, "{lang:?}");
                unsafe { DestroyMenu(menu) }.unwrap();
            }
        }
        assert_eq!(lang_choice(HW_BA_BETA), None);
    }

    #[test]
    fn tray_menu_follows_system_drop_alignment() {
        let base = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        assert_eq!(menu_flags(0), base | TPM_LEFTALIGN);
        assert_eq!(menu_flags(1), base | TPM_RIGHTALIGN);
    }

    #[test]
    fn tray_registration_recovers_an_existing_icon_and_retries_if_explorer_is_absent() {
        for (added, modified, expected) in [
            (true, false, vec![NIM_ADD, NIM_SETVERSION]),
            (false, true, vec![NIM_ADD, NIM_MODIFY, NIM_SETVERSION]),
            (false, false, vec![NIM_ADD, NIM_MODIFY]),
        ] {
            let mut calls = Vec::new();
            let installed = register_icon(|msg| {
                calls.push(msg);
                (msg == NIM_ADD && added) || (msg == NIM_MODIFY && modified)
            });
            assert_eq!(calls, expected);
            assert_eq!(installed, added || modified);
        }
    }
}
