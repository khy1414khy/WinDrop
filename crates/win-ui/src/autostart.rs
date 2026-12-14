//! Windows 시작 시 자동 실행 등록(`HKCU\...\Run`) 및 탐색기 폴더 열기.

use std::path::Path;

#[cfg_attr(not(windows), allow(dead_code))]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg_attr(not(windows), allow(dead_code))]
const VALUE_NAME: &str = "WinDrop";
/// Windows 설정 > 앱 > 시작 프로그램 / 작업 관리자의 사용 안 함 상태를 저장하는 키.
#[cfg_attr(not(windows), allow(dead_code))]
const APPROVED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// `StartupApproved\Run` 바이너리 값이 자동 실행을 허용하는지 판정한다.
/// 값이 없으면 허용이고, 첫 바이트의 최하위 비트가 1(`03`, `07`…)이면 사용자가 비활성화한 상태다.
#[cfg_attr(not(windows), allow(dead_code))]
fn startup_approved(data: Option<&[u8]>) -> bool {
    data.and_then(|d| d.first()).is_none_or(|flags| flags & 1 == 0)
}

/// 이전 버전(v0.1 이전)에서 등록한 레거시 자동 실행 값 이름.
#[cfg_attr(not(windows), allow(dead_code))]
const LEGACY_VALUE_NAME: &str = "AGAirDrop";

/// `HKCU\...\Run`에 `WinDrop`(또는 레거시) 자동 실행 값이 등록되어 있는지 확인.
#[cfg(windows)]
pub fn is_enabled() -> bool {
    imp::is_enabled()
}

/// 자동 실행 등록(`enable = true`) 또는 해제.
/// `exe_path`는 공백이 있어도 안전하도록 `"C:\...\windrop-ui.exe"` 형태로 따옴표 처리된다.
/// 이미 해제된 상태에서 해제를 요청하면 성공으로 간주한다.
#[cfg(windows)]
pub fn set_enabled(enable: bool, exe_path: &Path) -> crate::Result<()> {
    imp::set_enabled(enable, exe_path)
}

/// Windows 탐색기로 폴더를 연다. 실패는 조용히 무시한다.
#[cfg(windows)]
pub fn open_folder(path: &Path) {
    imp::open_folder(path)
}

/// `http://` 또는 `https://` 스킴의 안전한 웹 URL인지 검사한다.
/// 임의의 셸 명령·로컬 파일(`file://`)·커스텀 스킴(`javascript:`, `ms-msdt:` 등) 실행을 차단한다.
pub fn is_safe_http_url(url: &str) -> bool {
    let s = url.trim();
    if s.len() > 4096 {
        return false;
    }
    // 스킴은 바이트 단위로 비교한다. `&s[..8]`처럼 문자열을 바로 자르면 한글·CJK·이모지 등
    // 멀티바이트 문자의 중간에서 패닉한다. ASCII 접두사가 일치한 뒤에는 그 길이가 항상 문자 경계다.
    let bytes = s.as_bytes();
    let rest = if bytes.get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"https://")) {
        &s[8..]
    } else if bytes.get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://")) {
        &s[7..]
    } else {
        return false;
    };
    if rest.is_empty() || rest.starts_with(['/', '\\', '?', '#']) {
        return false;
    }
    !s.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`'))
}

/// 안전한 `http://`·`https://` URL만 기본 브라우저로 연다.
#[cfg(windows)]
pub fn open_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if !is_safe_http_url(trimmed) {
        return false;
    }
    imp::open_http_url(trimmed)
}

/// 텍스트를 Windows 클립보드(`CF_UNICODETEXT`)에 복사한다.
#[cfg(windows)]
pub fn copy_text_to_clipboard(text: &str) -> bool {
    imp::copy_text_to_clipboard(text)
}

/// 지정한 소유자 HWND로 텍스트를 Windows 클립보드(`CF_UNICODETEXT`)에 복사한다.
#[cfg(windows)]
pub fn copy_text_to_clipboard_with_owner(owner_hwnd: Option<isize>, text: &str) -> bool {
    imp::copy_text_to_clipboard_with_owner(owner_hwnd, text)
}

/// 보낼 파일을 하나 이상 고르는 Windows 파일 선택 대화상자를 연다. 취소 시 빈 벡터.
#[cfg(windows)]
pub fn pick_files_to_send(title: &str, all_files_label: &str) -> Vec<std::path::PathBuf> {
    imp::pick_files_to_send(title, all_files_label)
}

/// 기기 이름 등 짧은 텍스트를 입력받는 네이티브 Windows 입력 대화상자를 연다. 취소 시 `None`.
#[cfg(windows)]
pub fn prompt_text_input(
    title: &str,
    prompt: &str,
    initial: &str,
    ok_label: &str,
    cancel_label: &str,
) -> Option<String> {
    imp::prompt_text_input(title, prompt, initial, ok_label, cancel_label)
}

#[cfg(not(windows))]
pub fn is_enabled() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_enabled(_enable: bool, _exe_path: &Path) -> crate::Result<()> {
    Err(crate::Error::Other("Autostart registration is only supported on Windows".into()))
}

#[cfg(not(windows))]
pub fn open_folder(_path: &Path) {}

#[cfg(not(windows))]
pub fn open_http_url(url: &str) -> bool {
    let _ = is_safe_http_url(url);
    false
}

#[cfg(not(windows))]
pub fn copy_text_to_clipboard(_text: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn copy_text_to_clipboard_with_owner(_owner_hwnd: Option<isize>, _text: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn pick_files_to_send(_title: &str, _all_files_label: &str) -> Vec<std::path::PathBuf> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn prompt_text_input(
    _title: &str,
    _prompt: &str,
    _initial: &str,
    _ok_label: &str,
    _cancel_label: &str,
) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::{is_safe_http_url, startup_approved};

    /// 작업 관리자/설정에서 끈 항목(`03 00…`)은 Run 값이 있어도 비활성으로 본다.
    #[test]
    fn startup_approved_flags_follow_task_manager_state() {
        assert!(startup_approved(None));
        assert!(startup_approved(Some(&[])));
        assert!(startup_approved(Some(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(startup_approved(Some(&[0x06, 0, 0, 0])));
        assert!(!startup_approved(Some(&[0x03, 0, 0, 0, 0x8C, 0x1D, 0, 0, 0, 0, 0, 0])));
        assert!(!startup_approved(Some(&[0x07])));
    }

    /// 스킴 길이(7·8바이트)가 멀티바이트 문자 중간에 걸리는 입력에서도 패닉 없이 거부한다.
    #[test]
    fn url_validator_never_panics_on_multibyte_text() {
        let not_urls = [
            "안녕하세요 반갑습니다",
            "안녕",
            "한",
            "こんにちは、世界。お元気ですか",
            "你好，世界！很高兴认识你",
            "😀😃😄😁🎉",
            "👨‍👩‍👧‍👦 가족 🇰🇷",
            // ASCII 6·7바이트 뒤에 멀티바이트 문자가 와서 7·8번째 바이트가 문자 경계가 아닌 경우
            "http:/한국어",
            "https:/한국어",
            "https:日本語",
            "abc😀def",
            "ftp://한글.example/경로",
            // 스킴은 맞지만 공백이 있어 거부
            "https://한국어 띄어쓰기.example",
            "http://例え.jp/パス　全角スペース",
        ];
        for s in not_urls {
            assert!(!is_safe_http_url(s), "{s:?}");
            // 앞뒤 공백·줄바꿈이 붙어도 마찬가지
            assert!(!is_safe_http_url(&format!("  {s}\n")), "{s:?}");
        }
        // 모든 문자 경계에서 잘라낸 접두사도 (결과와 무관하게) 패닉하지 않는다
        for s in not_urls {
            for (i, _) in s.char_indices() {
                let _ = is_safe_http_url(&s[..i]);
            }
        }
    }

    #[test]
    fn url_validator_accepts_http_urls_with_multibyte_text() {
        assert!(is_safe_http_url("https://ko.wikipedia.org/wiki/한국어"));
        assert!(is_safe_http_url("http://例え.jp/パス"));
        assert!(is_safe_http_url("https://example.com/你好?q=世界"));
        assert!(is_safe_http_url("HTTP://example.com/😀"));
        assert!(is_safe_http_url("https://한"));
        assert!(!is_safe_http_url("http://"));
        assert!(!is_safe_http_url("https://"));
    }
}

#[cfg(windows)]
mod imp {
    use super::{APPROVED_KEY, LEGACY_VALUE_NAME, RUN_KEY, VALUE_NAME, startup_approved};
    use crate::Result;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
        REG_SAM_FLAGS, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
        RegQueryValueExW, RegSetValueExW,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};

    /// Drop 시 `RegCloseKey`를 호출하는 키 핸들.
    struct RunKey(HKEY);

    impl RunKey {
        fn open(access: REG_SAM_FLAGS) -> windows::core::Result<Self> {
            Self::open_path(RUN_KEY, access)
        }

        fn open_path(path: &str, access: REG_SAM_FLAGS) -> windows::core::Result<Self> {
            let mut hkey = HKEY::default();
            // SAFETY: 유효한 미리 정의된 루트 키와 NUL 종료 문자열, 출력 포인터를 전달한다.
            unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(path),
                    None,
                    access,
                    &mut hkey,
                )
            }
            .ok()?;
            Ok(Self(hkey))
        }

        fn create() -> windows::core::Result<Self> {
            let mut key = HKEY::default();
            unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(RUN_KEY),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut key,
                    None,
                )
            }
            .ok()?;
            Ok(Self(key))
        }

        fn remove_value(&self, name: &str) -> windows::core::Result<()> {
            let status = unsafe { RegDeleteValueW(self.0, &HSTRING::from(name)) };
            if status == ERROR_FILE_NOT_FOUND { Ok(()) } else { status.ok() }
        }

        fn has_value(&self, name: &str) -> bool {
            // SAFETY: 데이터 버퍼 없이 값의 존재 여부만 조회한다.
            unsafe { RegQueryValueExW(self.0, &HSTRING::from(name), None, None, None, None) }.is_ok()
        }

        /// 작은 바이너리 값을 읽는다(없거나 너무 크면 `None`).
        fn binary_value(&self, name: &str) -> Option<Vec<u8>> {
            let mut buf = [0u8; 64];
            let mut len = buf.len() as u32;
            // SAFETY: buf와 len은 호출 동안 유효하며 len은 buf 크기를 넘지 않는다.
            unsafe {
                RegQueryValueExW(self.0, &HSTRING::from(name), None, None, Some(buf.as_mut_ptr()), Some(&mut len))
            }
            .ok()
            .ok()?;
            Some(buf[..(len as usize).min(buf.len())].to_vec())
        }
    }

    impl Drop for RunKey {
        fn drop(&mut self) {
            // SAFETY: open()에서 성공적으로 연 핸들이며 한 번만 닫힌다.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    /// Run 값이 있고, 작업 관리자/설정의 `StartupApproved`가 그 값을 끄지 않았을 때만 활성으로 본다.
    pub fn is_enabled() -> bool {
        let Ok(key) = RunKey::open(KEY_QUERY_VALUE) else {
            return false;
        };
        let approved = RunKey::open_path(APPROVED_KEY, KEY_QUERY_VALUE).ok();
        [VALUE_NAME, LEGACY_VALUE_NAME].into_iter().any(|name| {
            key.has_value(name)
                && startup_approved(approved.as_ref().and_then(|a| a.binary_value(name)).as_deref())
        })
    }

    /// 작업 관리자에서 남긴 사용 안 함 표시를 지운다. 값이 없으면 기본값(허용)으로 동작한다.
    fn clear_startup_approval() -> windows::core::Result<()> {
        let key = match RunKey::open_path(APPROVED_KEY, KEY_SET_VALUE) {
            Ok(key) => key,
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(()),
            Err(e) => return Err(e),
        };
        key.remove_value(VALUE_NAME)?;
        key.remove_value(LEGACY_VALUE_NAME)
    }

    pub fn set_enabled(enable: bool, exe_path: &Path) -> Result<()> {
        let key = if enable {
            let data = quoted_reg_sz(exe_path)?;
            let key = RunKey::create()?;
            // SAFETY: data는 NUL 종료된 UTF-16LE REG_SZ 바이트열이다.
            unsafe { RegSetValueExW(key.0, &HSTRING::from(VALUE_NAME), None, REG_SZ, Some(&data)) }
                .ok()?;
            key
        } else {
            let key = match RunKey::open(KEY_SET_VALUE) {
                Ok(key) => key,
                Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            key.remove_value(VALUE_NAME)?;
            key
        };
        // 새 명령 기록에 실패하면 기존 버전의 등록을 보존한다.
        key.remove_value(LEGACY_VALUE_NAME)?;
        // 켜기: 작업 관리자의 "사용 안 함"이 남아 있으면 Run 값을 써도 실행되지 않는다.
        // 끄기: 다음에 다시 켤 때 오래된 상태가 섞이지 않게 함께 정리한다.
        // 끄기에서는 Run 값이 이미 지워졌으므로 정리 실패를 무시한다.
        if let Err(e) = clear_startup_approval()
            && enable
        {
            return Err(e.into());
        }
        Ok(())
    }

    /// `"<exe_path>"\0`를 UTF-16LE 바이트로 변환(REG_SZ 데이터).
    fn quoted_reg_sz(exe_path: &Path) -> Result<Vec<u8>> {
        let quote = u16::from(b'"');
        let wide = exe_path.as_os_str().encode_wide();
        if !exe_path.is_absolute() || wide.clone().any(|c| c == 0 || c == quote) {
            return Err(crate::Error::Other("Invalid autostart executable path".into()));
        }
        let data: Vec<u8> = std::iter::once(quote)
            .chain(wide)
            .chain([quote, 0])
            .flat_map(u16::to_le_bytes)
            .collect();
        Ok(data)
    }

    pub fn open_folder(path: &Path) {
        // SAFETY: 모든 문자열 인자는 호출 동안 유효한 NUL 종료 UTF-16이다.
        unsafe {
            let _ = ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(path),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn open_http_url(url: &str) -> bool {
        // SAFETY: 호출 전 `is_safe_http_url`로 스킴과 제어문자를 검증했다.
        let h = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(url),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        (h.0 as usize) > 32
    }

    pub fn copy_text_to_clipboard(text: &str) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        // Win32 계약상 NULL 소유자로 EmptyClipboard()를 부르면 SetClipboardData()가 실패할 수 있으므로
        // 호출자가 HWND를 넘기지 않은 공개 경로에서는 임시 message-only 창을 소유자로 사용한다.
        let Ok(tmp) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }) else {
            return false;
        };
        struct TempWindow(HWND);
        impl Drop for TempWindow {
            fn drop(&mut self) {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let _guard = TempWindow(tmp);
        copy_text_to_clipboard_with_owner(Some(tmp.0 as isize), text)
    }

    pub fn copy_text_to_clipboard_with_owner(owner_hwnd: Option<isize>, text: &str) -> bool {
        use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
        use windows::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
        };
        use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

        const CF_UNICODETEXT: u32 = 13;

        // 유효한 소유자 HWND 없이는 EmptyClipboard로 기존 클립보드를 비우지 않는다.
        let Some(owner) = owner_hwnd
            .filter(|&h| h != 0)
            .map(|h| HWND(h as *mut core::ffi::c_void))
        else {
            return false;
        };

        // 메모리 할당·복사를 먼저 끝낸 뒤에만 클립보드를 비워, 할당 실패 시 기존 클립보드 내용이
        // 지워지지 않도록 한다.
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let Some(byte_len) = wide.len().checked_mul(size_of::<u16>()) else {
            return false;
        };
        let Ok(hmem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) }) else {
            return false;
        };
        let ptr = unsafe { GlobalLock(hmem) } as *mut u16;
        if ptr.is_null() {
            let _ = unsafe { GlobalFree(Some(hmem)) };
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(hmem);
        }

        let mut opened = false;
        for _ in 0..3 {
            if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            let _ = unsafe { GlobalFree(Some(hmem)) };
            return false;
        }
        struct ClipboardGuard;
        impl Drop for ClipboardGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseClipboard();
                }
            }
        }
        let _guard = ClipboardGuard;

        if unsafe { EmptyClipboard() }.is_err() {
            let _ = unsafe { GlobalFree(Some(hmem)) };
            return false;
        }
        // 성공하면 클립보드가 hmem 소유권을 가져간다. 실패 시 직접 해제한다.
        let set_res = unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0))) };
        if set_res.is_err() {
            let _ = unsafe { GlobalFree(Some(HGLOBAL(hmem.0))) };
            return false;
        }
        true
    }

    pub fn pick_files_to_send(title: &str, all_files_label: &str) -> Vec<std::path::PathBuf> {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use std::path::PathBuf;
        use windows::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
            OFN_NOCHANGEDIR, OPENFILENAMEW,
        };
        use windows::core::PWSTR;

        let mut buf = vec![0u16; 32 * 1024];
        let clean_label = all_files_label.replace('\0', "");
        let clean_title = title.replace('\0', "");
        let filter_str = format!("{clean_label} (*.*)\0*.*\0\0");
        let filter: Vec<u16> = filter_str.encode_utf16().collect();
        let title_w: Vec<u16> = clean_title.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ofn = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            lpstrFile: PWSTR(buf.as_mut_ptr()),
            nMaxFile: buf.len() as u32,
            lpstrTitle: PCWSTR(title_w.as_ptr()),
            Flags: OFN_ALLOWMULTISELECT | OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR,
            ..Default::default()
        };
        if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
            return Vec::new();
        }
        // 단일 선택: "C:\dir\file.jpg\0\0"
        // 다중 선택: "C:\dir\0file1.jpg\0file2.jpg\0\0"
        let mut parts = Vec::new();
        let mut start = 0usize;
        while start < buf.len() {
            let Some(rel) = buf[start..].iter().position(|&c| c == 0) else { break };
            if rel == 0 {
                break;
            }
            parts.push(OsString::from_wide(&buf[start..start + rel]));
            start += rel + 1;
        }
        match parts.as_slice() {
            [] => Vec::new(),
            [single] => vec![PathBuf::from(single)],
            [dir, files @ ..] => {
                let base = PathBuf::from(dir);
                files.iter().map(|f| base.join(f)).collect()
            }
        }
    }

    pub fn prompt_text_input(
        title: &str,
        prompt: &str,
        initial: &str,
        ok_label: &str,
        cancel_label: &str,
    ) -> Option<String> {
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
        use windows::Win32::Graphics::Gdi::{
            CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_BTNFACE, CreateFontW, DEFAULT_CHARSET,
            DEFAULT_PITCH, DeleteObject, FF_DONTCARE, FW_NORMAL, HBRUSH, OUT_DEFAULT_PRECIS,
        };
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::HiDpi::GetDpiForSystem;
        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
        use windows::Win32::UI::WindowsAndMessaging::*;

        const INPUT_CLASS: PCWSTR = w!("WinDrop.TextInputDialog");
        const BS_PUSHBUTTON_STYLE: u32 = 0x0000_0000;
        const BS_DEFPUSHBUTTON_STYLE: u32 = 0x0000_0001;
        const ES_AUTOHSCROLL_STYLE: u32 = 0x0080;
        const EM_SETSEL_MSG: u32 = 0x00B1;
        const EM_SETLIMITTEXT_MSG: u32 = 0x00C5;

        struct DialogState {
            edit: HWND,
            result: Option<String>,
            done: bool,
        }

        unsafe extern "system" fn dlg_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut DialogState;
            match msg {
                WM_COMMAND if !ptr.is_null() => {
                    let id = (wp.0 & 0xffff) as i32;
                    if id == IDOK.0 {
                        let state = unsafe { &mut *ptr };
                        let len = unsafe { GetWindowTextLengthW(state.edit) }.max(0) as usize;
                        let mut buf = vec![0u16; len + 1];
                        let copied = unsafe { GetWindowTextW(state.edit, &mut buf) }.max(0) as usize;
                        state.result = Some(String::from_utf16_lossy(&buf[..copied.min(buf.len())]));
                        state.done = true;
                        unsafe { let _ = DestroyWindow(hwnd); }
                        return LRESULT(0);
                    } else if id == IDCANCEL.0 {
                        let state = unsafe { &mut *ptr };
                        state.done = true;
                        unsafe { let _ = DestroyWindow(hwnd); }
                        return LRESULT(0);
                    }
                }
                WM_CLOSE if !ptr.is_null() => {
                    let state = unsafe { &mut *ptr };
                    state.done = true;
                    unsafe { let _ = DestroyWindow(hwnd); }
                    return LRESULT(0);
                }
                WM_DESTROY => {
                    unsafe { PostQuitMessage(0); }
                    return LRESULT(0);
                }
                _ => {}
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let instance = unsafe { GetModuleHandleW(None) }.ok()?.into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(dlg_proc),
            hInstance: instance,
            lpszClassName: INPUT_CLASS,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as *mut _),
            ..Default::default()
        };
        let _ = unsafe { RegisterClassW(&wc) };

        let scale = (unsafe { GetDpiForSystem() } as f32 / 96.0).clamp(1.0, 4.0);
        let px = |v: f32| (v * scale).round() as i32;
        let client_w = px(360.0);
        let client_h = px(132.0);
        let style = WS_CAPTION | WS_SYSMENU | WS_POPUP;
        let ex_style = WS_EX_TOPMOST | WS_EX_DLGMODALFRAME;
        let mut rect = RECT { left: 0, top: 0, right: client_w, bottom: client_h };
        let _ = unsafe { AdjustWindowRectEx(&mut rect, style, false, ex_style) };
        let win_w = rect.right - rect.left;
        let win_h = rect.bottom - rect.top;
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let x = ((screen_w - win_w) / 2).max(0);
        let y = ((screen_h - win_h) / 3).max(0);

        let dlg = unsafe {
            CreateWindowExW(
                ex_style,
                INPUT_CLASS,
                &HSTRING::from(title),
                style,
                x,
                y,
                win_w,
                win_h,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;

        let font = unsafe {
            CreateFontW(
                -px(14.0),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Segoe UI"),
            )
        };
        let apply_font = |ctrl: HWND| {
            if !font.is_invalid() {
                unsafe { let _ = SendMessageW(ctrl, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1))); }
            }
        };

        let label = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                &HSTRING::from(prompt),
                WS_CHILD | WS_VISIBLE,
                px(16.0),
                px(14.0),
                px(328.0),
                px(22.0),
                Some(dlg),
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;
        apply_font(label);

        let edit = unsafe {
            CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                &HSTRING::from(initial),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL_STYLE),
                px(16.0),
                px(40.0),
                px(328.0),
                px(28.0),
                Some(dlg),
                None,
                Some(instance),
                None,
            )
        }
        .ok()?;
        apply_font(edit);
        unsafe {
            let _ = SendMessageW(edit, EM_SETLIMITTEXT_MSG, Some(WPARAM(40)), Some(LPARAM(0)));
            let _ = SendMessageW(edit, EM_SETSEL_MSG, Some(WPARAM(0)), Some(LPARAM(-1)));
        }

        let ok_btn = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                &HSTRING::from(ok_label),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON_STYLE),
                px(178.0),
                px(86.0),
                px(78.0),
                px(30.0),
                Some(dlg),
                Some(HMENU(IDOK.0 as isize as *mut _)),
                Some(instance),
                None,
            )
        }
        .ok()?;
        apply_font(ok_btn);

        let cancel_btn = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                &HSTRING::from(cancel_label),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON_STYLE),
                px(266.0),
                px(86.0),
                px(78.0),
                px(30.0),
                Some(dlg),
                Some(HMENU(IDCANCEL.0 as isize as *mut _)),
                Some(instance),
                None,
            )
        }
        .ok()?;
        apply_font(cancel_btn);

        let mut state = Box::new(DialogState { edit, result: None, done: false });
        unsafe {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, (&raw mut *state) as isize);
            let _ = ShowWindow(dlg, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(dlg);
            let _ = SetFocus(Some(edit));
        }

        let mut msg = MSG::default();
        while !state.done && unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            if !unsafe { IsDialogMessageW(dlg, &msg) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        unsafe {
            if !font.is_invalid() {
                let _ = DeleteObject(font.into());
            }
        }
        state.result
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reg_sz_is_quoted_and_nul_terminated() {
            let bytes = quoted_reg_sz(Path::new(r"C:\Program Files\WinDrop\windrop-ui.exe")).unwrap();
            let wide: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            let (last, text) = wide.split_last().unwrap();
            assert_eq!(*last, 0);
            assert_eq!(
                String::from_utf16(text).unwrap(),
                r#""C:\Program Files\WinDrop\windrop-ui.exe""#
            );
        }

        #[test]
        fn reg_sz_rejects_relative_or_ambiguous_executable_paths() {
            for path in ["windrop-ui.exe", r#"C:\Win"Drop\app.exe"#, "C:\\Win\0Drop.exe"] {
                assert!(quoted_reg_sz(Path::new(path)).is_err(), "{path:?}");
            }
        }

        #[test]
        fn url_validator_allows_only_safe_http_and_https() {
            use super::super::is_safe_http_url;

            assert!(is_safe_http_url("https://apple.com"));
            assert!(is_safe_http_url("http://example.com/path?q=1&b=2#top"));
            assert!(is_safe_http_url("  HTTPS://GITHUB.COM/windrop  "));
            assert!(!is_safe_http_url("javascript:alert(1)"));
            assert!(!is_safe_http_url("file:///C:/Windows/System32/calc.exe"));
            assert!(!is_safe_http_url("ms-msdt:/id"));
            assert!(!is_safe_http_url("cmd.exe"));
            assert!(!is_safe_http_url("https://"));
            assert!(!is_safe_http_url("https:///only-path"));
            assert!(!is_safe_http_url("https://example.com/a b"));
            assert!(!is_safe_http_url("https://example.com/a\r\nb"));
            assert!(!is_safe_http_url("https://example.com/\"quoted\""));
        }
    }
}
