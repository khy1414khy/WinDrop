//! WinDrop GUI 4개 언어(EN / KO / JA / ZH-CN) 문자열 테이블.
//!
//! - 고정 문구는 [`Strings`] 필드로, 값이 끼어드는 문구는 `fmt_*` 헬퍼로 제공한다.
//! - 언어는 [`Lang::detect`](Windows UI 언어) 또는 [`Lang::from_str_opt`](`--lang` 등)로 고른다.

/// GUI 표시 언어.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    Ko,
    Ja,
    Zh,
}

impl Lang {
    /// `"ko"`, `"ja-JP"`, `"zh_CN"` 같은 언어 태그를 해석한다 (대소문자 무시, `_`는 `-`로 취급).
    pub fn from_str_opt(s: &str) -> Option<Self> {
        let tag = s.trim().to_ascii_lowercase().replace('_', "-");
        match tag.as_str() {
            "en" | "en-us" => Some(Self::En),
            "ko" | "ko-kr" => Some(Self::Ko),
            "ja" | "ja-jp" => Some(Self::Ja),
            "zh" | "zh-cn" | "zh-hans" | "zh-tw" => Some(Self::Zh),
            _ => None,
        }
    }

    /// Win32 `LANGID`의 주 언어 ID(하위 10비트)로 언어를 고른다.
    pub const fn from_lang_id(lang_id: u16) -> Self {
        const LANG_KOREAN: u16 = 0x12;
        const LANG_JAPANESE: u16 = 0x11;
        const LANG_CHINESE: u16 = 0x04;

        match lang_id & 0x3FF {
            LANG_KOREAN => Self::Ko,
            LANG_JAPANESE => Self::Ja,
            LANG_CHINESE => Self::Zh,
            _ => Self::En,
        }
    }

    /// 사용자의 표시 언어를 감지한다. 사용자 설정이 없으면 Windows가 시스템 언어를 반환한다.
    #[cfg(windows)]
    pub fn detect() -> Self {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        // SAFETY: 인수가 없고 실패하지 않는 kernel32 함수이며 `LANGID`(u16)만 돌려준다.
        Self::from_lang_id(unsafe { GetUserDefaultUILanguage() })
    }

    /// 현재 사용자의 Windows 표시 언어를 감지한다. Windows가 아니면 영어.
    #[cfg(not(windows))]
    pub fn detect() -> Self {
        Self::En
    }

    /// 언어 코드 (`"en"`, `"ko"`, `"ja"`, `"zh"`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ko => "ko",
            Self::Ja => "ja",
            Self::Zh => "zh",
        }
    }

    /// 그 언어로 적은 언어 이름 (언어 선택 메뉴용).
    pub const fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Ko => "한국어",
            Self::Ja => "日本語",
            Self::Zh => "中文",
        }
    }
}

/// 사용자가 고른 GUI 언어 설정. `Auto`는 Windows 표시 언어([`Lang::detect`])를 따른다.
///
/// 기기 이름(`device_name.txt`)과 같은 방식으로 `%LOCALAPPDATA%\WinDrop\language.txt`에
/// `auto` / `en` / `ko` / `ja` / `zh` 한 줄로 저장한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LangPref {
    #[default]
    Auto,
    Fixed(Lang),
}

impl LangPref {
    const FILE: &'static str = "language.txt";

    /// 설정 값(`auto` 또는 언어 태그)을 해석한다. 그 밖의 값은 `None`.
    pub fn parse(s: &str) -> Option<Self> {
        // 메모장이 붙인 UTF-8 BOM은 공백으로 취급되지 않으므로 따로 뗀다.
        let s = s.trim_start_matches('\u{feff}').trim();
        if s.eq_ignore_ascii_case("auto") { Some(Self::Auto) } else { Lang::from_str_opt(s).map(Self::Fixed) }
    }

    /// 저장용 코드 (`"auto"`, `"en"`, `"ko"`, `"ja"`, `"zh"`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Fixed(lang) => lang.code(),
        }
    }

    /// 실제 표시 언어. `Auto`일 때만 `detect`를 부른다.
    pub fn resolve(self, detect: impl FnOnce() -> Lang) -> Lang {
        match self {
            Self::Auto => detect(),
            Self::Fixed(lang) => lang,
        }
    }

    /// 시작 시 언어 결정: `--lang`(명시) > 저장된 설정 > Windows 표시 언어.
    /// 함께 돌려주는 설정은 트레이 `언어` 메뉴에 선택된 것으로 표시할 항목이다.
    pub fn startup(cli: Option<Lang>, saved: impl FnOnce() -> Self, detect: impl FnOnce() -> Lang) -> (Self, Lang) {
        let pref = cli.map_or_else(saved, Self::Fixed);
        (pref, pref.resolve(detect))
    }

    /// `dir\language.txt`를 읽는다. 파일이 없거나 읽을 수 없거나 값이 잘못되면 `Auto`.
    pub fn load_in(dir: &std::path::Path) -> Self {
        std::fs::read_to_string(dir.join(Self::FILE)).ok().and_then(|s| Self::parse(&s)).unwrap_or_default()
    }

    pub fn save_in(self, dir: &std::path::Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join(Self::FILE), format!("{}\n", self.code()))
    }

    /// 저장된 설정 (`%LOCALAPPDATA%\WinDrop\language.txt`, 없으면 `Auto`).
    pub fn load() -> Self {
        windrop::config_dir().map_or(Self::Auto, |dir| Self::load_in(&dir))
    }

    pub fn save(self) -> std::io::Result<()> {
        let dir = windrop::config_dir()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "LOCALAPPDATA not set"))?;
        self.save_in(&dir)
    }
}

/// 관리자 권한 드라이버 헬퍼(`--install-winusb` / `--restore-wifi`)의 종료 코드 규약.
/// 헬퍼는 결과를 종료 코드로만 돌려주고, GUI는 [`Strings::fmt_driver_exit_error`]로 문구를 만든다.
pub mod helper_exit {
    /// 장치 인스턴스 ID 형식 오류.
    pub const INVALID_INSTANCE_ID: u32 = 10;
    /// 장치 노드를 열지 못함.
    pub const DEVICE_OPEN_FAILED: u32 = 11;
    /// Windows 내장 `winusb.inf` 드라이버를 찾지 못함.
    pub const WINUSB_INF_NOT_FOUND: u32 = 12;
    /// WinUSB 드라이버 선택·적용 실패.
    pub const DRIVER_INSTALL_FAILED: u32 = 13;
    /// `DeviceInterfaceGUIDs` 레지스트리 기록 실패.
    pub const REGISTRY_WRITE_FAILED: u32 = 14;
    /// `pnputil /restart-device` 실패.
    pub const DEVICE_RESTART_FAILED: u32 = 15;
    /// `pnputil /remove-device` 실패.
    pub const DEVICE_REMOVE_FAILED: u32 = 16;
    /// `pnputil /scan-devices` 실패.
    pub const DEVICE_RESCAN_FAILED: u32 = 17;
    pub const REBOOT_REQUIRED: u32 = 18;
    pub const WIFI_DRIVER_FAILED: u32 = 19;
    pub const DEVICE_BUSY: u32 = 20;
    pub const ROLLBACK_FAILED: u32 = 21;
    /// `pnputil` 실행 시간 초과. 헬퍼가 반환하는 종료 코드.
    pub const PNPUTIL_TIMEOUT: u32 = 22;
    /// UAC 승인 취소 (Win32 `ERROR_CANCELLED`). 헬퍼가 아니라 호출 측에서 만드는 의사 코드.
    pub const UAC_CANCELLED: u32 = 1223;
    /// 헬퍼 응답 시간 초과 (Win32 `WAIT_TIMEOUT`). 호출 측에서 만드는 의사 코드.
    pub const HELPER_TIMEOUT: u32 = 258;
}

/// [`Strings`]를 선언하면서, 모든 고정 문구를 선언 순서대로 내주는 `fixed()`를 함께 만든다.
macro_rules! string_table {
    ($(#[$meta:meta])* pub struct $name:ident { pub lang: Lang, $(pub $field:ident: &'static str,)* }) => {
        $(#[$meta])*
        pub struct $name {
            pub lang: Lang,
            $(pub $field: &'static str,)*
        }

        impl $name {
            /// 모든 고정 문구 (선언 순서). 언어가 달라도 같은 자리는 같은 항목이다.
            fn fixed(&self) -> impl Iterator<Item = &'static str> {
                [$(self.$field),*].into_iter()
            }
        }
    };
}

string_table! {
/// 한 언어의 GUI 문구 전체.
#[derive(Debug)]
pub struct Strings {
    pub lang: Lang,

    // 링크 상태 / 오프라인 상세 사유
    pub status_starting: &'static str,
    pub status_ready: &'static str,
    pub status_offline: &'static str,
    pub status_stopped: &'static str,
    pub offline_driver_switch: &'static str,
    pub offline_reconnecting: &'static str,
    pub offline_auto_reset: &'static str,
    pub offline_unstable: &'static str,
    pub notice_unstable: &'static str,
    pub offline_pipeline_failed: &'static str,
    pub picker_title: &'static str,
    pub picker_all_files: &'static str,

    // Awake / 드래그 호버
    pub iphone_detected: &'static str,
    pub drop_to_send: &'static str,

    // Ask 카드
    pub ask_decline: &'static str,
    pub ask_accept: &'static str,
    pub ask_no_file_info: &'static str,
    pub ask_link_prefix: &'static str,
    pub ask_text_prefix: &'static str,
    pub ask_timeout_error: &'static str,

    // Uploading
    pub receiving: &'static str,
    pub click_to_cancel: &'static str,

    // Completed
    pub receive_done_prefix: &'static str,
    pub open_folder: &'static str,

    // ItemCompleted
    pub link_received_copied: &'static str,
    pub link_received_only: &'static str,
    pub text_copied: &'static str,
    pub open_link: &'static str,

    // SendPick
    pub send_to_iphone: &'static str,
    pub cancel: &'static str,
    pub searching_iphones: &'static str,
    pub airdrop_everyone_hint: &'static str,
    pub send_button: &'static str,
    pub no_files: &'static str,
    pub single_file_fallback: &'static str,
    pub file_fallback: &'static str,

    // Sending
    pub waiting_accept_hint: &'static str,

    // 오류
    pub err_title_receive: &'static str,
    pub err_title_send: &'static str,
    pub err_title_engine: &'static str,
    pub err_title_timeout: &'static str,
    pub err_unknown: &'static str,
    pub err_engine_stopped: &'static str,
    pub err_folder_too_deep: &'static str,
    pub err_folder_unreadable: &'static str,
    pub err_too_many_files: &'static str,
    pub err_send_prepare: &'static str,
    pub err_send_connect: &'static str,
    pub err_send_timeout: &'static str,
    pub err_send_tls: &'static str,
    pub err_send_tls_timeout: &'static str,
    pub err_send_identity_changed: &'static str,
    pub err_send_declined: &'static str,
    pub err_send_cancelled: &'static str,
    pub err_clipboard_failed: &'static str,

    // 동글 설정 카드
    pub dongle_title: &'static str,
    pub dongle_connected_prefix: &'static str,
    pub dongle_connecting: &'static str,
    pub dongle_refresh: &'static str,
    pub dongle_scanning_btn: &'static str,
    pub dongle_scanning_msg: &'static str,
    pub dongle_none_title: &'static str,
    pub dongle_none_sub: &'static str,
    pub dongle_busy: &'static str,
    pub dongle_restore_wifi: &'static str,
    pub dongle_repair: &'static str,
    pub dongle_setup_windrop: &'static str,
    pub usb3_tip: &'static str,
    pub dongle_unsupported: &'static str,
    pub dongle_reconnect: &'static str,
    pub dongle_ble_on: &'static str,
    pub dongle_ble_off: &'static str,

    // 동글 알림
    pub notice_rescanning: &'static str,
    pub notice_refreshed: &'static str,
    pub notice_reconnecting: &'static str,
    pub notice_reconnect_sent: &'static str,
    pub notice_ble_on: &'static str,
    pub notice_ble_off: &'static str,
    pub notice_restoring: &'static str,
    pub notice_restored: &'static str,
    pub notice_restore_delayed: &'static str,
    pub notice_installing: &'static str,
    pub notice_installed: &'static str,
    pub notice_install_delayed: &'static str,

    // 드라이버 / 지원 수준 라벨
    pub driver_winusb: &'static str,
    pub driver_standard: &'static str,
    pub driver_unknown: &'static str,
    pub support_5g: &'static str,
    pub support_24g: &'static str,
    pub support_5g_pending: &'static str,
    pub support_unsupported: &'static str,
    pub support_mode_switch: &'static str,
    pub dongle_mode_switch: &'static str,
    pub notice_mode_switching: &'static str,
    pub notice_pause_failed: &'static str,
    pub notice_mode_delayed: &'static str,
    pub notice_mode_unconfirmed: &'static str,
    pub drv_wifi_failed: &'static str,
    pub drv_rollback_failed: &'static str,
    pub drv_reboot_required: &'static str,
    pub notice_mode_switched: &'static str,
    pub notice_mode_switch_failed: &'static str,

    // 드라이버 헬퍼 오류 (`helper_exit` 코드별)
    pub drv_err_invalid_id: &'static str,
    pub drv_err_open: &'static str,
    pub drv_err_busy: &'static str,
    pub drv_err_inf_missing: &'static str,
    pub drv_err_install: &'static str,
    pub drv_err_registry: &'static str,
    pub drv_err_restart: &'static str,
    pub drv_err_remove: &'static str,
    pub drv_err_rescan: &'static str,
    pub drv_err_uac_cancelled: &'static str,
    pub drv_err_pnputil_timeout: &'static str,
    pub drv_err_helper_timeout: &'static str,

    // 트레이 메뉴
    pub tray_hide: &'static str,
    pub tray_show: &'static str,
    pub tray_send: &'static str,
    pub tray_open: &'static str,
    pub tray_dongle: &'static str,
    pub tray_rename: &'static str,
    pub tray_autostart: &'static str,
    pub tray_sound: &'static str,
    pub tray_hw_ba_beta: &'static str,
    pub tray_language: &'static str,
    pub tray_lang_auto: &'static str,
    pub tray_exit: &'static str,

    // 기기 이름 변경 대화상자
    pub rename_title: &'static str,
    pub rename_prompt: &'static str,
    pub rename_ok: &'static str,
    pub rename_cancel: &'static str,

    // 쇼케이스(`showcase.rs`) 캡션
    pub showcase_subtitle: &'static str,
    pub showcase_badge: &'static str,
    pub showcase_card_ask: &'static str,
    pub showcase_card_send: &'static str,
    pub showcase_card_recv: &'static str,
    pub showcase_card_dongle: &'static str,
}
}

/// 해당 언어의 문자열 테이블.
pub const fn strings(lang: Lang) -> &'static Strings {
    match lang {
        Lang::En => &EN,
        Lang::Ko => &KO,
        Lang::Ja => &JA,
        Lang::Zh => &ZH,
    }
}

/// 이미 만들어 둔 고정 문구(알림·오류)를 `to` 언어의 같은 항목으로 옮긴다 (실행 중 언어 전환용).
/// 어느 언어 표에도 없는 문구(값이 끼어든 문구, 엔진 오류 원문)는 `None`.
pub fn relocalize(text: &str, to: Lang) -> Option<&'static str> {
    let target = strings(to);
    // 대상 언어를 먼저 찾아, 이미 그 언어인 문구는 그대로 둔다.
    [to, Lang::En, Lang::Ko, Lang::Ja, Lang::Zh].into_iter().find_map(|from| {
        strings(from).fixed().zip(target.fixed()).find(|(old, _)| *old == text).map(|(_, new)| new)
    })
}

impl Strings {
    pub fn fmt_eta(&self, seconds: u64) -> String {
        let (m, s) = (seconds / 60, seconds % 60);
        match (self.lang, m) {
            (Lang::En, 0) => format!("{s}s left"),
            (Lang::Ko, 0) => format!("{s}초 남음"),
            (Lang::Ja, 0) => format!("残り{s}秒"),
            (Lang::Zh, 0) => format!("剩余 {s} 秒"),
            (Lang::En, _) => format!("{m}m {s}s left"),
            (Lang::Ko, _) => format!("{m}분 {s}초 남음"),
            (Lang::Ja, _) => format!("残り{m}分{s}秒"),
            (Lang::Zh, _) => format!("剩余 {m} 分 {s} 秒"),
        }
    }

    /// 첫 항목 + 나머지 개수 요약. `rest == 0`이면 첫 항목만 돌려준다.
    pub fn fmt_more(&self, first: &str, rest: usize) -> String {
        if rest == 0 {
            return first.to_owned();
        }
        match self.lang {
            Lang::En => format!("{first} and {rest} more"),
            Lang::Ko => format!("{first} 외 {rest}개"),
            Lang::Ja => format!("{first} 他{rest}件"),
            // 중국어 "等 N 项"은 첫 항목을 포함한 전체 개수를 말한다.
            Lang::Zh => format!("{first} 等 {} 项", rest.saturating_add(1)),
        }
    }

    /// 수신 완료 제목: `"Received · 3 files"`.
    pub fn fmt_receive_done(&self, count: usize) -> String {
        let prefix = self.receive_done_prefix;
        match self.lang {
            Lang::En => format!("{prefix} · {count} {}", if count == 1 { "file" } else { "files" }),
            Lang::Ko => format!("{prefix} · 파일 {count}개"),
            Lang::Ja => format!("{prefix} · {count}件のファイル"),
            Lang::Zh => format!("{prefix} · {count} 个文件"),
        }
    }

    /// 첫 항목이 링크인 수신 결과. 나머지 항목에는 일반 텍스트가 섞일 수 있다.
    pub fn fmt_link_received(&self, count: usize, copied: bool) -> String {
        if count <= 1 {
            return if copied { self.link_received_copied } else { self.link_received_only }.to_owned();
        }
        match (self.lang, copied) {
            (Lang::En, true) => format!("{count} items copied"),
            (Lang::En, false) => format!("{count} items received"),
            (Lang::Ko, true) => format!("항목 {count}개 복사됨"),
            (Lang::Ko, false) => format!("항목 {count}개 수신"),
            (Lang::Ja, true) => format!("{count}件をコピー済み"),
            (Lang::Ja, false) => format!("{count}件を受信"),
            (Lang::Zh, true) => format!("已复制 {count} 项"),
            (Lang::Zh, false) => format!("已收到 {count} 项"),
        }
    }

    /// 텍스트 수신 제목. 1개면 [`Strings::text_copied`] 그대로.
    pub fn fmt_text_copied(&self, count: usize) -> String {
        if count <= 1 {
            return self.text_copied.to_owned();
        }
        match self.lang {
            Lang::En => format!("{count} text items copied"),
            Lang::Ko => format!("텍스트 {count}개 복사됨"),
            Lang::Ja => format!("テキスト{count}件をコピーしました"),
            Lang::Zh => format!("已复制 {count} 段文本"),
        }
    }

    /// 송신: 상대 기기의 수락을 기다리는 중.
    pub fn fmt_waiting_accept(&self, peer: &str) -> String {
        match self.lang {
            Lang::En => format!("Awaiting acceptance · {peer}"),
            Lang::Ko => format!("수락 대기 중 · {peer}"),
            Lang::Ja => format!("受け入れ待ち · {peer}"),
            Lang::Zh => format!("等待对方接受 · {peer}"),
        }
    }

    /// 송신: 전송 중.
    pub fn fmt_sending_to(&self, peer: &str) -> String {
        match self.lang {
            Lang::En => format!("Sending to {peer}…"),
            Lang::Ko => format!("전송 중 · {peer}"),
            Lang::Ja => format!("送信中 · {peer}"),
            Lang::Zh => format!("正在发送到 {peer}…"),
        }
    }

    /// 송신 완료 제목.
    pub fn fmt_send_done(&self, peer: &str) -> String {
        match self.lang {
            Lang::En => format!("Sent · {peer}"),
            Lang::Ko => format!("전송 완료 · {peer}"),
            Lang::Ja => format!("送信完了 · {peer}"),
            Lang::Zh => format!("发送完成 · {peer}"),
        }
    }

    /// 송신 완료 부제: 보낸 파일 수.
    pub fn fmt_files_sent(&self, count: usize) -> String {
        match self.lang {
            Lang::En => format!("{count} {} sent", if count == 1 { "file" } else { "files" }),
            Lang::Ko => format!("파일 {count}개 보냄"),
            Lang::Ja => format!("{count}件のファイルを送信しました"),
            Lang::Zh => format!("已发送 {count} 个文件"),
        }
    }

    pub fn fmt_send_rejected_http(&self, code: u16) -> String {
        match self.lang {
            Lang::En => format!("Peer rejected request (HTTP {code})"),
            Lang::Ko => format!("상대방이 요청을 거부했습니다 (HTTP {code})"),
            Lang::Ja => format!("相手がリクエストを拒否しました（HTTP {code}）"),
            Lang::Zh => format!("对方拒绝了请求（HTTP {code}）"),
        }
    }

    pub fn fmt_channel(&self, ch: u8) -> String {
        match self.lang {
            Lang::En => format!("Ch {ch}"),
            Lang::Ko => format!("채널 {ch}"),
            Lang::Ja => format!("{ch} ch"),
            Lang::Zh => format!("信道 {ch}"),
        }
    }

    /// 동글 카드 상태: `"Connected · Ch 149"`.
    pub fn fmt_connected_ch(&self, ch: u8) -> String {
        format!("{} · {}", self.dongle_connected_prefix, self.fmt_channel(ch))
    }

    /// 드라이버 헬퍼 종료 코드([`helper_exit`])를 사용자용 오류 문구로 바꾼다.
    /// 알 수 없는 코드는 `is_restore`에 따라 설치/복귀 실패 문구에 코드를 붙여 돌려준다.
    pub fn fmt_driver_exit_error(&self, code: u32, is_restore: bool) -> String {
        let known = match code {
            helper_exit::INVALID_INSTANCE_ID => Some(self.drv_err_invalid_id),
            helper_exit::DEVICE_OPEN_FAILED => Some(self.drv_err_open),
            helper_exit::DEVICE_BUSY => Some(self.drv_err_busy),
            helper_exit::WINUSB_INF_NOT_FOUND => Some(self.drv_err_inf_missing),
            helper_exit::DRIVER_INSTALL_FAILED => Some(self.drv_err_install),
            helper_exit::REGISTRY_WRITE_FAILED => Some(self.drv_err_registry),
            helper_exit::DEVICE_RESTART_FAILED => Some(self.drv_err_restart),
            helper_exit::DEVICE_REMOVE_FAILED => Some(self.drv_err_remove),
            helper_exit::WIFI_DRIVER_FAILED => Some(self.drv_wifi_failed),
            helper_exit::ROLLBACK_FAILED => Some(self.drv_rollback_failed),
            helper_exit::REBOOT_REQUIRED => Some(self.drv_reboot_required),
            helper_exit::DEVICE_RESCAN_FAILED => Some(self.drv_err_rescan),
            helper_exit::UAC_CANCELLED => Some(self.drv_err_uac_cancelled),
            helper_exit::PNPUTIL_TIMEOUT => Some(self.drv_err_pnputil_timeout),
            helper_exit::HELPER_TIMEOUT => Some(self.drv_err_helper_timeout),
            _ => None,
        };
        if let Some(msg) = known {
            return msg.to_owned();
        }
        match (self.lang, is_restore) {
            (Lang::En, false) => format!("Driver setup failed (exit code {code})"),
            (Lang::En, true) => format!("Driver restore failed (exit code {code})"),
            (Lang::Ko, false) => format!("드라이버 설치 실패 (종료 코드 {code})"),
            (Lang::Ko, true) => format!("드라이버 복귀 실패 (종료 코드 {code})"),
            (Lang::Ja, false) => format!("ドライバのインストールに失敗しました（終了コード {code}）"),
            (Lang::Ja, true) => format!("ドライバの復元に失敗しました（終了コード {code}）"),
            (Lang::Zh, false) => format!("驱动安装失败（退出代码 {code}）"),
            (Lang::Zh, true) => format!("驱动恢复失败（退出代码 {code}）"),
        }
    }
}

static EN: Strings = Strings {
    lang: Lang::En,

    status_starting: "Starting…",
    status_ready: "Ready",
    status_offline: "No dongle",
    status_stopped: "Engine stopped",
    offline_driver_switch: "Waiting for driver switch…",
    offline_reconnecting: "Reconnecting dongle…",
    offline_auto_reset: "Resetting dongle…",
    offline_unstable: "Dongle unstable",
    notice_unstable: "The dongle stopped repeatedly. Retries paused. Try a USB 2.0 port. Check the cable and power, then select Reconnect Dongle.",
    offline_pipeline_failed: "Engine start failed",
    picker_title: "WinDrop — Select files to send to iPhone",
    picker_all_files: "All Files",

    iphone_detected: "iPhone detected",
    drop_to_send: "Drop to send to iPhone",

    ask_decline: "Decline",
    ask_accept: "Accept",
    ask_no_file_info: "No file info",
    ask_link_prefix: "Link",
    ask_text_prefix: "Text",
    ask_timeout_error: "The request timed out",

    receiving: "Receiving…",
    click_to_cancel: "Click to cancel",

    receive_done_prefix: "Received",
    open_folder: "Open Folder",

    link_received_copied: "Link received · Copied",
    link_received_only: "Link received",
    text_copied: "Copied to clipboard",
    open_link: "Open Link",

    send_to_iphone: "Send to iPhone",
    cancel: "Cancel",
    searching_iphones: "Looking for nearby iPhones…",
    airdrop_everyone_hint: "Set iPhone AirDrop to “Everyone for 10 Minutes”",
    send_button: "Send",
    no_files: "No files",
    single_file_fallback: "1 file",
    file_fallback: "File",

    waiting_accept_hint: "Tap Accept on your iPhone",

    err_title_receive: "Receive Failed",
    err_title_send: "Send Failed",
    err_title_engine: "Engine Error",
    err_title_timeout: "Timed Out",
    err_unknown: "Unknown error",
    err_engine_stopped: "The engine has stopped",
    err_folder_too_deep: "Folders are nested too deeply to send (max 4 levels)",
    err_folder_unreadable: "Couldn’t read the folder contents",
    err_too_many_files: "Too many files — up to 256 can be sent at once",
    err_send_prepare: "Couldn’t prepare files for sending",
    err_send_connect: "Couldn’t connect to the device",
    err_send_timeout: "Connection timed out",
    err_send_tls: "Secure connection (TLS) failed",
    err_send_tls_timeout: "Secure connection timed out",
    err_send_identity_changed: "Device identity changed — please select it again",
    err_send_declined: "Transfer was declined",
    err_send_cancelled: "Transfer cancelled",
    err_clipboard_failed: "Couldn’t copy to clipboard",

    dongle_title: "Wi-Fi Dongle Settings",
    dongle_connected_prefix: "Connected",
    dongle_connecting: "Connecting to dongle…",
    dongle_refresh: "Refresh",
    dongle_scanning_btn: "Scanning",
    dongle_scanning_msg: "Looking for USB Wi-Fi dongles…",
    dongle_none_title: "No USB Wi-Fi dongle connected",
    dongle_none_sub: "Plug a dongle into your PC, then click Refresh",
    dongle_busy: "Working…",
    dongle_restore_wifi: "Restore Wi-Fi",
    dongle_repair: "Repair WinUSB",
    dongle_setup_windrop: "Set Up WinDrop",
    usb3_tip: "Try USB 3.0",
    dongle_unsupported: "Unsupported",
    dongle_reconnect: "Reconnect Dongle",
    dongle_ble_on: "BLE Wake: On",
    dongle_ble_off: "BLE Wake: Off",

    notice_rescanning: "Rescanning USB dongles…",
    notice_refreshed: "Dongle list refreshed",
    notice_reconnecting: "Reconnecting to the dongle…",
    notice_reconnect_sent: "Dongle reconnect requested",
    notice_ble_on: "BLE wake on (applying…)",
    notice_ble_off: "BLE wake off (applying…)",
    notice_restoring: "Restoring the standard Wi-Fi driver… (approve the prompt)",
    notice_restored: "Standard Wi-Fi driver restored!",
    notice_restore_delayed: "Still confirming the restore. Click Refresh",
    notice_installing: "Applying the WinUSB driver… (approve the prompt)",
    notice_installed: "WinDrop setup complete! Connecting to the dongle.",
    notice_install_delayed: "Still confirming the WinUSB switch. Click Refresh",

    driver_winusb: "WinUSB (WinDrop)",
    driver_standard: "Windows Wi-Fi",
    driver_unknown: "Other driver",
    support_5g: "5 GHz",
    support_24g: "2.4 GHz",
    support_5g_pending: "5 GHz planned",
    support_unsupported: "Unsupported",
    support_mode_switch: "Driver-CD mode",
    dongle_mode_switch: "Switch to Wi-Fi",
    notice_mode_switching: "Switching the dongle out of driver-CD mode…",
    notice_pause_failed: "USB release unconfirmed. Please retry.",
    notice_mode_delayed: "CD ejected. Waiting for Wi-Fi on this USB port.",
    notice_mode_unconfirmed: "CD ejected. Check the device list to identify the Wi-Fi adapter.",
    drv_wifi_failed: "Windows could not bind a WLAN driver. Install the vendor’s Wi-Fi driver.",
    drv_rollback_failed: "WinUSB setup failed. Wi-Fi recovery could not be confirmed. Check the dongle in Device Manager.",
    drv_reboot_required: "Restart Windows to finish the driver change.",
    notice_mode_switched: "Wi-Fi mode detected. Check the available action.",
    notice_mode_switch_failed: "Eject the dongle’s CD in File Explorer, then refresh.",

    drv_err_invalid_id: "The device ID format is invalid",
    drv_err_open: "Couldn’t open the device. Try re-plugging the dongle",
    drv_err_busy: "Another app is using this dongle. Close it and retry.",
    drv_err_inf_missing: "Windows’ built-in WinUSB driver (winusb.inf) wasn’t found",
    drv_err_install: "Couldn’t apply the WinUSB driver",
    drv_err_registry: "Couldn’t update the device’s registry settings",
    drv_err_restart: "Couldn’t restart the device. Try re-plugging the dongle",
    drv_err_remove: "Couldn’t remove the WinUSB device",
    drv_err_rescan: "Couldn’t rescan for devices",
    drv_err_uac_cancelled: "Administrator approval was cancelled",
    drv_err_pnputil_timeout: "pnputil timed out after 60 seconds",
    drv_err_helper_timeout: "The driver helper did not finish within 120 seconds. It may still be running.",

    tray_hide: "Hide",
    tray_show: "Show",
    tray_send: "Send Files to iPhone…",
    tray_open: "Open Received Folder",
    tray_dongle: "Wi-Fi Dongle Settings…",
    tray_rename: "Change Device Name…",
    tray_autostart: "Start with Windows",
    tray_sound: "Notification Sound",
    tray_hw_ba_beta: "High-Speed Block Ack (Beta)",
    tray_language: "Language",
    tray_lang_auto: "Auto (Windows)",
    tray_exit: "Exit",

    rename_title: "WinDrop — Change Device Name",
    rename_prompt: "Name shown in iPhone AirDrop:",
    rename_ok: "Save",
    rename_cancel: "Cancel",

    showcase_subtitle: "AirDrop transfers between Windows and iPhone",
    showcase_badge: "Sample transfers",
    showcase_card_ask: "Discovery and incoming requests",
    showcase_card_send: "Send files to iPhone",
    showcase_card_recv: "Receive files, links and text",
    showcase_card_dongle: "Dongle settings and errors",
};

static KO: Strings = Strings {
    lang: Lang::Ko,

    status_starting: "시작 중…",
    status_ready: "대기 중",
    status_offline: "동글 미연결",
    status_stopped: "엔진 중지됨",
    offline_driver_switch: "드라이버 변경 대기 중…",
    offline_reconnecting: "동글 재연결 중…",
    offline_auto_reset: "동글 자동 리셋 중…",
    offline_unstable: "동글 불안정",
    notice_unstable: "동글이 반복해서 중지되어 자동 재시도를 멈췄습니다. USB 2.0 포트를 사용해 보세요. 케이블과 전원을 확인한 뒤 [동글 재연결]을 누르세요.",
    offline_pipeline_failed: "엔진 시작 실패",
    picker_title: "WinDrop — iPhone으로 보낼 파일 선택",
    picker_all_files: "모든 파일",

    iphone_detected: "iPhone 감지됨",
    drop_to_send: "놓아서 iPhone으로 보내기",

    ask_decline: "거절",
    ask_accept: "수락",
    ask_no_file_info: "파일 정보 없음",
    ask_link_prefix: "링크",
    ask_text_prefix: "텍스트",
    ask_timeout_error: "요청 시간이 초과되었습니다",

    receiving: "수신 중…",
    click_to_cancel: "클릭하여 취소",

    receive_done_prefix: "수신 완료",
    open_folder: "폴더 열기",

    link_received_copied: "링크 받음 · 복사됨",
    link_received_only: "링크 받음",
    text_copied: "클립보드에 복사됨",
    open_link: "링크 열기",

    send_to_iphone: "iPhone으로 보내기",
    cancel: "취소",
    searching_iphones: "주변 iPhone 찾는 중…",
    airdrop_everyone_hint: "iPhone AirDrop을 ‘10분 동안 모든 사람’으로 설정하세요",
    send_button: "보내기",
    no_files: "파일 없음",
    single_file_fallback: "파일 1개",
    file_fallback: "파일",

    waiting_accept_hint: "iPhone에서 수락을 눌러 주세요",

    err_title_receive: "수신 실패",
    err_title_send: "전송 실패",
    err_title_engine: "엔진 오류",
    err_title_timeout: "시간 초과",
    err_unknown: "알 수 없는 오류",
    err_engine_stopped: "엔진이 중지되었습니다",
    err_folder_too_deep: "하위 폴더가 너무 깊어 전송할 수 없습니다 (최대 4단계)",
    err_folder_unreadable: "폴더 내용을 읽을 수 없습니다",
    err_too_many_files: "한 번에 보낼 수 있는 파일 수(256개)를 초과했습니다",
    err_send_prepare: "보낼 파일을 준비하지 못했습니다",
    err_send_connect: "기기에 연결하지 못했습니다",
    err_send_timeout: "연결 시간이 초과되었습니다",
    err_send_tls: "보안 연결(TLS)에 실패했습니다",
    err_send_tls_timeout: "보안 연결 시간이 초과되었습니다",
    err_send_identity_changed: "상대 기기 인증서가 바뀌었습니다. 다시 선택해 주세요",
    err_send_declined: "상대방이 전송을 거절했습니다",
    err_send_cancelled: "전송이 취소되었습니다",
    err_clipboard_failed: "클립보드에 복사하지 못했습니다",

    dongle_title: "Wi-Fi 동글 설정",
    dongle_connected_prefix: "연결됨",
    dongle_connecting: "동글 연결 중…",
    dongle_refresh: "새로고침",
    dongle_scanning_btn: "검색 중",
    dongle_scanning_msg: "USB Wi-Fi 동글 찾는 중…",
    dongle_none_title: "연결된 USB Wi-Fi 동글이 없습니다",
    dongle_none_sub: "동글을 PC에 꽂고 [새로고침]을 눌러 주세요",
    dongle_busy: "처리 중…",
    dongle_restore_wifi: "일반 Wi-Fi 복귀",
    dongle_repair: "WinUSB 복구",
    dongle_setup_windrop: "WinDrop 설정",
    usb3_tip: "USB 3.0 권장",
    dongle_unsupported: "미지원",
    dongle_reconnect: "동글 재연결",
    dongle_ble_on: "BLE 깨우기: 켜짐",
    dongle_ble_off: "BLE 깨우기: 꺼짐",

    notice_rescanning: "USB 동글 목록을 다시 확인하는 중…",
    notice_refreshed: "동글 목록을 새로고침했습니다",
    notice_reconnecting: "동글에 다시 연결하는 중…",
    notice_reconnect_sent: "동글 재연결을 요청했습니다",
    notice_ble_on: "BLE 깨우기 켜짐 (적용 중…)",
    notice_ble_off: "BLE 깨우기 꺼짐 (적용 중…)",
    notice_restoring: "일반 Wi-Fi 드라이버로 복귀 중… (권한 승인 필요)",
    notice_restored: "일반 Wi-Fi 드라이버로 복귀했습니다!",
    notice_restore_delayed: "복귀 확인이 늦어지고 있습니다. [새로고침]을 눌러 주세요",
    notice_installing: "WinUSB 드라이버 적용 중… (권한 승인 필요)",
    notice_installed: "WinDrop 설정 완료! 동글에 자동으로 연결합니다.",
    notice_install_delayed: "WinUSB 전환 확인이 늦어지고 있습니다. [새로고침]을 눌러 주세요",

    driver_winusb: "WinUSB (WinDrop용)",
    driver_standard: "일반 Windows Wi-Fi",
    driver_unknown: "기타 드라이버",
    support_5g: "5GHz 지원",
    support_24g: "2.4GHz 지원",
    support_5g_pending: "5GHz 예정",
    support_unsupported: "미지원 Wi-Fi",
    support_mode_switch: "드라이버 CD 모드",
    dongle_mode_switch: "Wi-Fi 모드 전환",
    notice_mode_switching: "동글을 드라이버 CD 모드에서 전환하는 중…",
    notice_pause_failed: "USB 해제를 확인하지 못했습니다. 다시 시도해 주세요.",
    notice_mode_delayed: "CD를 꺼냈습니다. 같은 USB 포트에서 Wi-Fi 장치를 기다립니다.",
    notice_mode_unconfirmed: "CD를 꺼냈습니다. 장치 목록에서 Wi-Fi 동글을 확인해 주세요.",
    drv_wifi_failed: "Wi-Fi 드라이버를 적용하지 못했습니다. 제조사의 WLAN 드라이버를 설치해 주세요.",
    drv_rollback_failed: "WinUSB 설치에 실패했습니다. Wi-Fi 복구를 확인할 수 없습니다. 장치 관리자에서 동글을 확인해 주세요.",
    drv_reboot_required: "드라이버 전환을 마치려면 Windows를 다시 시작해 주세요.",
    notice_mode_switched: "Wi-Fi 모드를 감지했습니다. 동글의 설정 버튼을 확인해 주세요.",
    notice_mode_switch_failed: "파일 탐색기에서 동글의 CD를 꺼낸 뒤 새로고침해 주세요.",

    drv_err_invalid_id: "장치 ID 형식이 올바르지 않습니다",
    drv_err_open: "장치를 열 수 없습니다. 동글을 다시 꽂아 주세요",
    drv_err_busy: "다른 앱이 동글을 사용 중입니다. 앱을 닫고 다시 시도해 주세요.",
    drv_err_inf_missing: "Windows 내장 WinUSB 드라이버(winusb.inf)를 찾지 못했습니다",
    drv_err_install: "WinUSB 드라이버를 적용하지 못했습니다",
    drv_err_registry: "장치 레지스트리 설정을 기록하지 못했습니다",
    drv_err_restart: "장치를 재시작하지 못했습니다. 동글을 다시 꽂아 주세요",
    drv_err_remove: "WinUSB 장치를 제거하지 못했습니다",
    drv_err_rescan: "장치를 다시 검색하지 못했습니다",
    drv_err_uac_cancelled: "관리자 권한 승인이 취소되었습니다",
    drv_err_pnputil_timeout: "pnputil 실행 시간이 60초를 초과했습니다",
    drv_err_helper_timeout: "드라이버 헬퍼가 120초 안에 종료되지 않았습니다. 작업이 계속 진행 중일 수 있습니다.",

    tray_hide: "숨기기",
    tray_show: "표시",
    tray_send: "iPhone으로 파일 보내기…",
    tray_open: "수신 폴더 열기",
    tray_dongle: "Wi-Fi 동글 설정…",
    tray_rename: "기기 이름 변경…",
    tray_autostart: "Windows 시작 시 자동 실행",
    tray_sound: "알림음",
    tray_hw_ba_beta: "고속 Block Ack (베타)",
    tray_language: "언어",
    tray_lang_auto: "자동 (Windows)",
    tray_exit: "종료",

    rename_title: "WinDrop — 기기 이름 변경",
    rename_prompt: "iPhone AirDrop 목록에 표시할 PC 이름:",
    rename_ok: "저장",
    rename_cancel: "취소",

    showcase_subtitle: "Windows와 iPhone 사이의 AirDrop 전송",
    showcase_badge: "전송 예시",
    showcase_card_ask: "기기 검색 및 수신 요청",
    showcase_card_send: "iPhone으로 파일 보내기",
    showcase_card_recv: "파일, 링크, 텍스트 받기",
    showcase_card_dongle: "동글 설정 및 오류",
};

static JA: Strings = Strings {
    lang: Lang::Ja,

    status_starting: "起動中…",
    status_ready: "待機中",
    status_offline: "ドングル未接続",
    status_stopped: "エンジン停止",
    offline_driver_switch: "ドライバ切り替え待機中…",
    offline_reconnecting: "ドングル再接続中…",
    offline_auto_reset: "ドングルを自動リセット中…",
    offline_unstable: "ドングルが不安定",
    notice_unstable: "ドングルが繰り返し停止したため、自動再試行を停止しました。USB 2.0 ポートを試し、ケーブルと電源を確認して［ドングルを再接続］を押してください。",
    offline_pipeline_failed: "エンジン起動失敗",
    picker_title: "WinDrop — iPhone に送るファイルを選択",
    picker_all_files: "すべてのファイル",

    iphone_detected: "iPhone を検出",
    drop_to_send: "ドロップして iPhone に送信",

    ask_decline: "拒否",
    ask_accept: "受け入れる",
    ask_no_file_info: "ファイル情報なし",
    ask_link_prefix: "リンク",
    ask_text_prefix: "テキスト",
    ask_timeout_error: "リクエストがタイムアウトしました",

    receiving: "受信中…",
    click_to_cancel: "クリックでキャンセル",

    receive_done_prefix: "受信完了",
    open_folder: "フォルダを開く",

    link_received_copied: "リンク受信 · コピー済み",
    link_received_only: "リンクを受信",
    text_copied: "クリップボードにコピーしました",
    open_link: "開く",

    send_to_iphone: "iPhone に送信",
    cancel: "キャンセル",
    searching_iphones: "近くの iPhone を探しています…",
    airdrop_everyone_hint: "iPhone の AirDrop を「すべての人（10分間のみ）」に設定",
    send_button: "送信",
    no_files: "ファイルなし",
    single_file_fallback: "ファイル1件",
    file_fallback: "ファイル",

    waiting_accept_hint: "iPhone で「受け入れる」をタップしてください",

    err_title_receive: "受信失敗",
    err_title_send: "送信失敗",
    err_title_engine: "エンジンエラー",
    err_title_timeout: "タイムアウト",
    err_unknown: "不明なエラー",
    err_engine_stopped: "エンジンが停止しました",
    err_folder_too_deep: "フォルダの階層が深すぎるため送信できません（最大4階層）",
    err_folder_unreadable: "フォルダの内容を読み取れません",
    err_too_many_files: "一度に送信できるファイル数（256件）を超えています",
    err_send_prepare: "送信ファイルの準備に失敗しました",
    err_send_connect: "デバイスに接続できませんでした",
    err_send_timeout: "接続がタイムアウトしました",
    err_send_tls: "安全な接続（TLS）に失敗しました",
    err_send_tls_timeout: "安全な接続がタイムアウトしました",
    err_send_identity_changed: "相手の証明書が変わりました。再度選択してください",
    err_send_declined: "相手が転送を拒否しました",
    err_send_cancelled: "転送がキャンセルされました",
    err_clipboard_failed: "クリップボードにコピーできませんでした",

    dongle_title: "Wi-Fi ドングル設定",
    dongle_connected_prefix: "接続済み",
    dongle_connecting: "ドングルに接続中…",
    dongle_refresh: "更新",
    dongle_scanning_btn: "検索中",
    dongle_scanning_msg: "USB Wi-Fi ドングルを検索中…",
    dongle_none_title: "USB Wi-Fi ドングルが接続されていません",
    dongle_none_sub: "ドングルを PC に挿して［更新］を押してください",
    dongle_busy: "処理中…",
    dongle_restore_wifi: "通常 Wi-Fi に戻す",
    dongle_repair: "WinUSB を修復",
    dongle_setup_windrop: "WinDrop 用に設定",
    usb3_tip: "USB 3.0 推奨",
    dongle_unsupported: "非対応",
    dongle_reconnect: "ドングルを再接続",
    dongle_ble_on: "BLE ウェイク: オン",
    dongle_ble_off: "BLE ウェイク: オフ",

    notice_rescanning: "USB ドングルを再スキャン中…",
    notice_refreshed: "ドングル一覧を更新しました",
    notice_reconnecting: "ドングルに再接続中…",
    notice_reconnect_sent: "ドングルの再接続をリクエストしました",
    notice_ble_on: "BLE ウェイク: オン（適用中…）",
    notice_ble_off: "BLE ウェイク: オフ（適用中…）",
    notice_restoring: "標準 Wi-Fi ドライバに戻しています…（管理者権限を承認してください）",
    notice_restored: "標準 Wi-Fi ドライバに戻しました！",
    notice_restore_delayed: "復元の確認に時間がかかっています。［更新］を押してください",
    notice_installing: "WinUSB ドライバを適用中…（管理者権限を承認してください）",
    notice_installed: "WinDrop 用の設定が完了しました！ドングルに自動接続します。",
    notice_install_delayed: "WinUSB への切り替え確認に時間がかかっています。［更新］を押してください",

    driver_winusb: "WinUSB（WinDrop 用）",
    driver_standard: "標準 Windows Wi-Fi",
    driver_unknown: "その他のドライバ",
    support_5g: "5GHz 対応",
    support_24g: "2.4GHz 対応",
    support_5g_pending: "5GHz 対応予定",
    support_unsupported: "非対応 Wi-Fi",
    support_mode_switch: "ドライバー CD モード",
    dongle_mode_switch: "Wi-Fi に切替",
    notice_mode_switching: "ドングルをドライバー CD モードから切り替え中…",
    notice_pause_failed: "USB の解放を確認できません。もう一度お試しください。",
    notice_mode_delayed: "CD を取り出しました。同じ USB ポートで Wi-Fi を待っています。",
    notice_mode_unconfirmed: "CD を取り出しました。一覧で Wi-Fi アダプターを確認してください。",
    drv_wifi_failed: "Wi-Fi ドライバーを適用できません。メーカーの WLAN ドライバーをインストールしてください。",
    drv_rollback_failed: "WinUSB の設定に失敗し、Wi-Fi の復元を確認できませんでした。デバイス マネージャーでドングルを確認してください。",
    drv_reboot_required: "Windows を再起動してドライバーの変更を完了してください。",
    notice_mode_switched: "Wi-Fi モードを検出しました。利用できる操作を確認してください。",
    notice_mode_switch_failed: "エクスプローラーでドングルの CD を取り出し、更新してください。",

    drv_err_invalid_id: "デバイス ID の形式が正しくありません",
    drv_err_open: "デバイスを開けません。ドングルを挿し直してください",
    drv_err_busy: "別のアプリがドングルを使用中です。閉じてから再試行してください。",
    drv_err_inf_missing: "Windows 標準の WinUSB ドライバ（winusb.inf）が見つかりません",
    drv_err_install: "WinUSB ドライバを適用できませんでした",
    drv_err_registry: "デバイスのレジストリ設定を書き込めませんでした",
    drv_err_restart: "デバイスを再起動できませんでした。ドングルを挿し直してください",
    drv_err_remove: "WinUSB デバイスを削除できませんでした",
    drv_err_rescan: "デバイスを再スキャンできませんでした",
    drv_err_uac_cancelled: "管理者権限の承認がキャンセルされました",
    drv_err_pnputil_timeout: "pnputil の実行時間が 60 秒を超えました",
    drv_err_helper_timeout: "ドライバーヘルパーが 120 秒以内に終了しませんでした。処理が続いている可能性があります。",

    tray_hide: "隠す",
    tray_show: "表示",
    tray_send: "iPhone にファイルを送信…",
    tray_open: "受信フォルダを開く",
    tray_dongle: "Wi-Fi ドングル設定…",
    tray_rename: "デバイス名を変更…",
    tray_autostart: "Windows 起動時に自動実行",
    tray_sound: "通知音",
    tray_hw_ba_beta: "高速 Block Ack (ベータ)",
    tray_language: "言語",
    tray_lang_auto: "自動 (Windows)",
    tray_exit: "終了",

    rename_title: "WinDrop — デバイス名を変更",
    rename_prompt: "iPhone の AirDrop に表示する PC 名：",
    rename_ok: "保存",
    rename_cancel: "キャンセル",

    showcase_subtitle: "Windows と iPhone 間の AirDrop 転送",
    showcase_badge: "転送例",
    showcase_card_ask: "デバイスの検出と受信リクエスト",
    showcase_card_send: "iPhone にファイルを送信",
    showcase_card_recv: "ファイル、リンク、テキストを受信",
    showcase_card_dongle: "ドングル設定とエラー",
};

static ZH: Strings = Strings {
    lang: Lang::Zh,

    status_starting: "正在启动…",
    status_ready: "就绪",
    status_offline: "未连接网卡",
    status_stopped: "引擎已停止",
    offline_driver_switch: "等待切换驱动…",
    offline_reconnecting: "正在重新连接网卡…",
    offline_auto_reset: "正在自动重置网卡…",
    offline_unstable: "网卡运行不稳定",
    notice_unstable: "网卡多次停止运行，已暂停自动重试。请尝试 USB 2.0 端口。检查线缆和供电后，点击“重新连接网卡”。",
    offline_pipeline_failed: "引擎启动失败",
    picker_title: "WinDrop — 选择要发送到 iPhone 的文件",
    picker_all_files: "所有文件",

    iphone_detected: "检测到 iPhone",
    drop_to_send: "松开即可发送到 iPhone",

    ask_decline: "拒绝",
    ask_accept: "接受",
    ask_no_file_info: "无文件信息",
    ask_link_prefix: "链接",
    ask_text_prefix: "文本",
    ask_timeout_error: "请求已超时",

    receiving: "正在接收…",
    click_to_cancel: "点击取消",

    receive_done_prefix: "接收完成",
    open_folder: "打开文件夹",

    link_received_copied: "收到链接 · 已复制",
    link_received_only: "收到链接",
    text_copied: "已复制到剪贴板",
    open_link: "打开链接",

    send_to_iphone: "发送到 iPhone",
    cancel: "取消",
    searching_iphones: "正在查找附近的 iPhone…",
    airdrop_everyone_hint: "请将 iPhone 的隔空投送设为“所有人（10 分钟）”",
    send_button: "发送",
    no_files: "无文件",
    single_file_fallback: "1 个文件",
    file_fallback: "文件",

    waiting_accept_hint: "请在 iPhone 上轻点“接受”",

    err_title_receive: "接收失败",
    err_title_send: "发送失败",
    err_title_engine: "引擎错误",
    err_title_timeout: "已超时",
    err_unknown: "未知错误",
    err_engine_stopped: "引擎已停止运行",
    err_folder_too_deep: "文件夹层级过深，无法发送（最多 4 层）",
    err_folder_unreadable: "无法读取文件夹内容",
    err_too_many_files: "超出单次可发送的文件数量上限（256 个）",
    err_send_prepare: "无法准备要发送的文件",
    err_send_connect: "无法连接到设备",
    err_send_timeout: "连接超时",
    err_send_tls: "安全连接（TLS）失败",
    err_send_tls_timeout: "安全连接超时",
    err_send_identity_changed: "对方设备证书已变更，请重新选择",
    err_send_declined: "对方拒绝了传输",
    err_send_cancelled: "传输已取消",
    err_clipboard_failed: "无法复制到剪贴板",

    dongle_title: "Wi-Fi 网卡设置",
    dongle_connected_prefix: "已连接",
    dongle_connecting: "正在连接网卡…",
    dongle_refresh: "刷新",
    dongle_scanning_btn: "搜索中",
    dongle_scanning_msg: "正在查找 USB 无线网卡…",
    dongle_none_title: "未检测到 USB 无线网卡",
    dongle_none_sub: "请将网卡插入电脑后点击“刷新”",
    dongle_busy: "处理中…",
    dongle_restore_wifi: "恢复普通 Wi-Fi",
    dongle_repair: "修复 WinUSB",
    dongle_setup_windrop: "设为 WinDrop",
    usb3_tip: "建议 USB 3.0",
    dongle_unsupported: "不支持",
    dongle_reconnect: "重新连接网卡",
    dongle_ble_on: "BLE 唤醒：开",
    dongle_ble_off: "BLE 唤醒：关",

    notice_rescanning: "正在重新扫描 USB 无线网卡…",
    notice_refreshed: "网卡列表已刷新",
    notice_reconnecting: "正在重新连接网卡…",
    notice_reconnect_sent: "已请求重新连接网卡",
    notice_ble_on: "BLE 唤醒已开启（正在应用…）",
    notice_ble_off: "BLE 唤醒已关闭（正在应用…）",
    notice_restoring: "正在恢复标准 Wi-Fi 驱动…（请批准管理员权限）",
    notice_restored: "已恢复标准 Wi-Fi 驱动！",
    notice_restore_delayed: "恢复确认较慢，请点击“刷新”",
    notice_installing: "正在应用 WinUSB 驱动…（请批准管理员权限）",
    notice_installed: "WinDrop 设置完成！正在自动连接网卡。",
    notice_install_delayed: "WinUSB 切换确认较慢，请点击“刷新”",

    driver_winusb: "WinUSB (WinDrop)",
    driver_standard: "标准 Windows Wi-Fi",
    driver_unknown: "其他驱动",
    support_5g: "5 GHz",
    support_24g: "2.4 GHz",
    support_5g_pending: "5GHz 即将支持",
    support_unsupported: "不支持的 Wi-Fi",
    support_mode_switch: "驱动光盘模式",
    dongle_mode_switch: "切换到 Wi-Fi",
    notice_mode_switching: "正在将网卡切换出驱动光盘模式…",
    notice_pause_failed: "无法确认 USB 已释放。请重试。",
    notice_mode_delayed: "已弹出光盘。正在等待同一 USB 端口的 Wi-Fi 设备。",
    notice_mode_unconfirmed: "已弹出光盘。请在设备列表中确认 Wi-Fi 网卡。",
    drv_wifi_failed: "无法绑定 Wi-Fi 驱动程序。请安装厂商的 WLAN 驱动程序。",
    drv_rollback_failed: "WinUSB 设置失败，无法确认 Wi-Fi 已恢复。请在设备管理器中检查网卡。",
    drv_reboot_required: "请重启 Windows 以完成驱动程序更改。",
    notice_mode_switched: "已检测到 Wi-Fi 模式。请查看可用操作。",
    notice_mode_switch_failed: "请在文件资源管理器中弹出网卡光驱，然后刷新。",

    drv_err_invalid_id: "设备 ID 格式无效",
    drv_err_open: "无法打开设备，请重新插拔网卡",
    drv_err_busy: "其他应用正在使用此网卡。请关闭后重试。",
    drv_err_inf_missing: "未找到 Windows 内置的 WinUSB 驱动（winusb.inf）",
    drv_err_install: "应用 WinUSB 驱动失败",
    drv_err_registry: "写入设备注册表设置失败",
    drv_err_restart: "重启设备失败，请重新插拔网卡",
    drv_err_remove: "移除 WinUSB 设备失败",
    drv_err_rescan: "重新扫描设备失败",
    drv_err_uac_cancelled: "已取消管理员权限授权",
    drv_err_pnputil_timeout: "pnputil 运行超时（60 秒）",
    drv_err_helper_timeout: "驱动程序助手未在 120 秒内结束。操作可能仍在进行。",

    tray_hide: "隐藏",
    tray_show: "显示",
    tray_send: "发送文件到 iPhone…",
    tray_open: "打开接收文件夹",
    tray_dongle: "Wi-Fi 网卡设置…",
    tray_rename: "更改设备名称…",
    tray_autostart: "开机自动启动",
    tray_sound: "提示音",
    tray_hw_ba_beta: "高速 Block Ack (测试版)",
    tray_language: "语言",
    tray_lang_auto: "自动 (Windows)",
    tray_exit: "退出",

    rename_title: "WinDrop — 更改设备名称",
    rename_prompt: "显示在 iPhone 隔空投送列表中的电脑名称：",
    rename_ok: "保存",
    rename_cancel: "取消",

    showcase_subtitle: "在 Windows 和 iPhone 之间使用隔空投送",
    showcase_badge: "传输示例",
    showcase_card_ask: "发现设备与接收请求",
    showcase_card_send: "向 iPhone 发送文件",
    showcase_card_recv: "接收文件、链接和文本",
    showcase_card_dongle: "网卡设置与错误提示",
};

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Lang; 4] = [Lang::En, Lang::Ko, Lang::Ja, Lang::Zh];

    #[test]
    fn language_preference_round_trips_and_falls_back_to_auto() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("WinDrop");
        let file = nested.join("language.txt");
        // 설정 폴더·파일이 아직 없으면 Auto
        assert_eq!(LangPref::load_in(&nested), LangPref::Auto);
        assert_eq!(LangPref::default(), LangPref::Auto);
        for pref in [LangPref::Fixed(Lang::En), LangPref::Fixed(Lang::Ko), LangPref::Fixed(Lang::Ja),
            LangPref::Fixed(Lang::Zh), LangPref::Auto] {
            pref.save_in(&nested).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{}\n", pref.code()));
            assert_eq!(LangPref::load_in(&nested), pref);
            assert_eq!(LangPref::parse(pref.code()), Some(pref));
        }
        // 손으로 고친 파일: 대소문자·공백·BOM·지역 태그를 허용한다
        for (text, want) in [
            (" KO \r\n", LangPref::Fixed(Lang::Ko)),
            ("\u{feff}ja-JP", LangPref::Fixed(Lang::Ja)),
            ("AUTO", LangPref::Auto),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(LangPref::load_in(&nested), want, "{text:?}");
        }
        // 잘못된 값·빈 파일·UTF-8이 아닌 파일은 Auto로 폴백한다
        for bad in [&b"de"[..], b"", b"all", b"ko ja", b"\xff\xfe"] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(LangPref::load_in(&nested), LangPref::Auto, "{bad:?}");
        }
        // 파일 자리에 폴더가 있으면 읽기는 Auto, 저장은 오류
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(LangPref::load_in(&nested), LangPref::Auto);
        assert!(LangPref::Fixed(Lang::Ko).save_in(&nested).is_err());
    }

    #[test]
    fn startup_language_prefers_cli_then_saved_setting_then_windows() {
        let never_saved = || -> LangPref { panic!("--lang must not read the saved setting") };
        let never_detect = || -> Lang { panic!("an explicit language must not detect Windows") };
        // --lang > 저장된 설정
        assert_eq!(LangPref::startup(Some(Lang::Ko), never_saved, never_detect), (LangPref::Fixed(Lang::Ko), Lang::Ko));
        // 저장된 설정 > Windows 표시 언어
        assert_eq!(
            LangPref::startup(None, || LangPref::Fixed(Lang::Ja), never_detect),
            (LangPref::Fixed(Lang::Ja), Lang::Ja),
        );
        // Auto → Windows 표시 언어
        assert_eq!(LangPref::startup(None, || LangPref::Auto, || Lang::Zh), (LangPref::Auto, Lang::Zh));
        assert_eq!(LangPref::Auto.resolve(|| Lang::Ko), Lang::Ko);
        assert_eq!(LangPref::Fixed(Lang::En).resolve(never_detect), Lang::En);

        // 실제 설정 파일을 거쳐도 같은 순서를 따른다
        let dir = tempfile::tempdir().unwrap();
        LangPref::Fixed(Lang::Ja).save_in(dir.path()).unwrap();
        let saved = || LangPref::load_in(dir.path());
        assert_eq!(LangPref::startup(None, saved, || Lang::En), (LangPref::Fixed(Lang::Ja), Lang::Ja));
        assert_eq!(LangPref::startup(Some(Lang::Zh), saved, || Lang::En), (LangPref::Fixed(Lang::Zh), Lang::Zh));
        std::fs::write(dir.path().join("language.txt"), "broken").unwrap();
        assert_eq!(LangPref::startup(None, saved, || Lang::Ko), (LangPref::Auto, Lang::Ko));
    }

    #[test]
    fn hw_block_ack_beta_menu_label_is_localized() {
        for (lang, label) in [
            (Lang::En, "High-Speed Block Ack (Beta)"),
            (Lang::Ko, "고속 Block Ack (베타)"),
            (Lang::Ja, "高速 Block Ack (ベータ)"),
            (Lang::Zh, "高速 Block Ack (测试版)"),
        ] {
            assert_eq!(strings(lang).tray_hw_ba_beta, label);
        }
    }

    #[test]
    fn language_menu_labels_are_localized() {
        for (lang, title, auto) in [
            (Lang::En, "Language", "Auto (Windows)"),
            (Lang::Ko, "언어", "자동 (Windows)"),
            (Lang::Ja, "言語", "自動 (Windows)"),
            (Lang::Zh, "语言", "自动 (Windows)"),
        ] {
            assert_eq!((strings(lang).tray_language, strings(lang).tray_lang_auto), (title, auto));
        }
        assert_eq!(ALL.map(Lang::native_name), ["English", "한국어", "日本語", "中文"]);
    }

    #[test]
    fn fixed_messages_follow_a_live_language_switch() {
        for from in ALL {
            for to in ALL {
                let (a, b) = (strings(from), strings(to));
                for (old, new) in [
                    (a.notice_unstable, b.notice_unstable),
                    (a.notice_refreshed, b.notice_refreshed),
                    (a.notice_installing, b.notice_installing),
                    (a.dongle_busy, b.dongle_busy),
                    (a.err_send_prepare, b.err_send_prepare),
                    (a.err_too_many_files, b.err_too_many_files),
                    (a.ask_timeout_error, b.ask_timeout_error),
                    (a.drv_err_busy, b.drv_err_busy),
                ] {
                    assert_eq!(relocalize(old, to), Some(new), "{from:?} -> {to:?}: {old}");
                }
                // 값이 끼어든 문구는 옮기지 않는다
                assert_eq!(relocalize(&a.fmt_driver_exit_error(99, false), to), None);
            }
            assert_eq!(relocalize("USB transfer failed", from), None);
            assert_eq!(strings(from).fixed().count(), EN.fixed().count());
        }
    }

    #[test]
    fn lang_id_maps_primary_language() {
        assert_eq!(Lang::from_lang_id(0x0412), Lang::Ko); // ko-KR
        assert_eq!(Lang::from_lang_id(0x0411), Lang::Ja); // ja-JP
        assert_eq!(Lang::from_lang_id(0x0804), Lang::Zh); // zh-CN
        assert_eq!(Lang::from_lang_id(0x0404), Lang::Zh); // zh-TW
        assert_eq!(Lang::from_lang_id(0x0409), Lang::En); // en-US
        assert_eq!(Lang::from_lang_id(0x0809), Lang::En); // en-GB
        assert_eq!(Lang::from_lang_id(0x0407), Lang::En); // de-DE → 영어 폴백
        assert_eq!(Lang::from_lang_id(0x040C), Lang::En); // fr-FR → 영어 폴백
        assert_eq!(Lang::from_lang_id(0), Lang::En);
        assert_eq!(Lang::default(), Lang::En);
    }

    #[test]
    fn lang_tags_parse_case_insensitively() {
        for (tag, want) in [
            ("en", Lang::En),
            ("en-US", Lang::En),
            ("ko", Lang::Ko),
            ("KO-kr", Lang::Ko),
            ("ja", Lang::Ja),
            ("ja-JP", Lang::Ja),
            ("zh", Lang::Zh),
            ("zh-CN", Lang::Zh),
            ("zh-Hans", Lang::Zh),
            ("zh-TW", Lang::Zh),
            (" ko_KR ", Lang::Ko),
        ] {
            assert_eq!(Lang::from_str_opt(tag), Some(want), "{tag}");
        }
        for tag in ["", "de-DE", "fr-FR", "fr", "kr", "jp", "english"] {
            assert_eq!(Lang::from_str_opt(tag), None, "{tag}");
        }
    }

    #[test]
    fn code_round_trips_and_tables_match_their_language() {
        for lang in ALL {
            assert_eq!(Lang::from_str_opt(lang.code()), Some(lang));
            assert_eq!(strings(lang).lang, lang);
        }
        // 감지 결과는 환경에 따라 다르지만 항상 유효한 테이블로 이어져야 한다.
        assert!(!strings(Lang::detect()).status_ready.is_empty());
    }

    #[test]
    fn fmt_more_summarizes_per_language() {
        let more = |lang, rest| strings(lang).fmt_more("IMG_5366.HEIC", rest);
        assert_eq!(more(Lang::En, 33), "IMG_5366.HEIC and 33 more");
        assert_eq!(more(Lang::Ko, 33), "IMG_5366.HEIC 외 33개");
        assert_eq!(more(Lang::Ja, 33), "IMG_5366.HEIC 他33件");
        assert_eq!(more(Lang::Zh, 33), "IMG_5366.HEIC 等 34 项");
        for lang in ALL {
            assert_eq!(more(lang, 0), "IMG_5366.HEIC");
        }
    }

    #[test]
    fn receive_and_item_titles() {
        assert_eq!(strings(Lang::En).fmt_receive_done(1), "Received · 1 file");
        assert_eq!(strings(Lang::En).fmt_receive_done(3), "Received · 3 files");
        assert_eq!(strings(Lang::Ko).fmt_receive_done(3), "수신 완료 · 파일 3개");
        assert_eq!(strings(Lang::Ja).fmt_receive_done(3), "受信完了 · 3件のファイル");
        assert_eq!(strings(Lang::Zh).fmt_receive_done(3), "接收完成 · 3 个文件");

        for (lang, copied, received) in [
            (Lang::En, "2 items copied", "2 items received"),
            (Lang::Ko, "항목 2개 복사됨", "항목 2개 수신"),
            (Lang::Ja, "2件をコピー済み", "2件を受信"),
            (Lang::Zh, "已复制 2 项", "已收到 2 项"),
        ] {
            assert_eq!(strings(lang).fmt_link_received(2, true), copied);
            assert_eq!(strings(lang).fmt_link_received(2, false), received);
        }

        assert_eq!(strings(Lang::En).fmt_text_copied(2), "2 text items copied");
        assert_eq!(strings(Lang::Ko).fmt_text_copied(2), "텍스트 2개 복사됨");
        assert_eq!(strings(Lang::Ja).fmt_text_copied(2), "テキスト2件をコピーしました");
        assert_eq!(strings(Lang::Zh).fmt_text_copied(2), "已复制 2 段文本");

        for lang in ALL {
            let s = strings(lang);
            assert_eq!(s.fmt_link_received(1, true), s.link_received_copied);
            assert_eq!(s.fmt_link_received(1, false), s.link_received_only);
            assert_eq!(s.fmt_text_copied(1), s.text_copied);
        }
    }

    #[test]
    fn remaining_time_uses_local_word_order_and_minute_boundary() {
        for (lang, seconds, minute, mixed) in [
            (Lang::En, "59s left", "1m 0s left", "2m 10s left"),
            (Lang::Ko, "59초 남음", "1분 0초 남음", "2분 10초 남음"),
            (Lang::Ja, "残り59秒", "残り1分0秒", "残り2分10秒"),
            (Lang::Zh, "剩余 59 秒", "剩余 1 分 0 秒", "剩余 2 分 10 秒"),
        ] {
            let t = strings(lang);
            assert_eq!(t.fmt_eta(59), seconds);
            assert_eq!(t.fmt_eta(60), minute);
            assert_eq!(t.fmt_eta(130), mixed);
        }
    }

    #[test]
    fn send_flow_titles() {
        let peer = "Alex’s iPhone";
        assert_eq!(strings(Lang::En).fmt_waiting_accept(peer), "Awaiting acceptance · Alex’s iPhone");
        assert_eq!(strings(Lang::Ko).fmt_waiting_accept(peer), "수락 대기 중 · Alex’s iPhone");
        assert_eq!(strings(Lang::Ja).fmt_waiting_accept(peer), "受け入れ待ち · Alex’s iPhone");
        assert_eq!(strings(Lang::Zh).fmt_waiting_accept(peer), "等待对方接受 · Alex’s iPhone");

        assert_eq!(strings(Lang::En).fmt_sending_to(peer), "Sending to Alex’s iPhone…");
        assert_eq!(strings(Lang::Ko).fmt_sending_to(peer), "전송 중 · Alex’s iPhone");
        assert_eq!(strings(Lang::Ja).fmt_sending_to(peer), "送信中 · Alex’s iPhone");
        assert_eq!(strings(Lang::Zh).fmt_sending_to(peer), "正在发送到 Alex’s iPhone…");

        assert_eq!(strings(Lang::En).fmt_send_done(peer), "Sent · Alex’s iPhone");
        assert_eq!(strings(Lang::Ko).fmt_send_done(peer), "전송 완료 · Alex’s iPhone");
        assert_eq!(strings(Lang::Ja).fmt_send_done(peer), "送信完了 · Alex’s iPhone");
        assert_eq!(strings(Lang::Zh).fmt_send_done(peer), "发送完成 · Alex’s iPhone");

        assert_eq!(strings(Lang::En).fmt_files_sent(1), "1 file sent");
        assert_eq!(strings(Lang::En).fmt_files_sent(2), "2 files sent");
        assert_eq!(strings(Lang::Ko).fmt_files_sent(2), "파일 2개 보냄");
        assert_eq!(strings(Lang::Ja).fmt_files_sent(2), "2件のファイルを送信しました");
        assert_eq!(strings(Lang::Zh).fmt_files_sent(2), "已发送 2 个文件");
    }

    #[test]
    fn connected_channel_label() {
        assert_eq!(strings(Lang::En).fmt_connected_ch(149), "Connected · Ch 149");
        assert_eq!(strings(Lang::Ko).fmt_connected_ch(149), "연결됨 · 채널 149");
        assert_eq!(strings(Lang::Ja).fmt_connected_ch(44), "接続済み · 44 ch");
        assert_eq!(strings(Lang::Zh).fmt_connected_ch(6), "已连接 · 信道 6");
    }

    #[test]
    fn driver_exit_codes_have_dedicated_messages() {
        for lang in ALL {
            let s = strings(lang);
            let mut seen = std::collections::HashSet::new();
            for code in (10..=22).chain([helper_exit::UAC_CANCELLED, helper_exit::HELPER_TIMEOUT]) {
                let install = s.fmt_driver_exit_error(code, false);
                // 알려진 코드는 설치/복귀 구분 없이 같은 전용 문구를 쓰고, 코드 숫자를 노출하지 않는다.
                assert_eq!(install, s.fmt_driver_exit_error(code, true), "{lang:?} {code}");
                assert!(!install.is_empty() && !install.contains(&code.to_string()), "{lang:?} {code}");
                assert!(seen.insert(install), "{lang:?} {code}: 중복 문구");
            }
            // 알 수 없는 코드는 설치/복귀 문구가 다르고 코드를 포함한다.
            let install = s.fmt_driver_exit_error(1, false);
            let restore = s.fmt_driver_exit_error(1, true);
            assert_ne!(install, restore, "{lang:?}");
            assert!(install.contains('1') && restore.contains('1'), "{lang:?}");
        }
        assert_eq!(strings(Lang::Ko).fmt_driver_exit_error(99, true), "드라이버 복귀 실패 (종료 코드 99)");
        assert_eq!(strings(Lang::En).fmt_driver_exit_error(99, false), "Driver setup failed (exit code 99)");
        assert_eq!(
            strings(Lang::En).fmt_driver_exit_error(helper_exit::UAC_CANCELLED, false),
            "Administrator approval was cancelled"
        );
    }

    #[test]
    fn driver_timeouts_are_localized() {
        for (lang, pnputil, helper) in [
            (Lang::En, "60 seconds", "120 seconds"),
            (Lang::Ko, "60초", "120초"),
            (Lang::Ja, "60 秒を超えました", "120 秒以内に終了しませんでした"),
            (Lang::Zh, "超时（60 秒）", "120 秒内结束"),
        ] {
            let s = strings(lang);
            assert!(s.fmt_driver_exit_error(helper_exit::PNPUTIL_TIMEOUT, false).contains(pnputil));
            assert!(s.fmt_driver_exit_error(helper_exit::HELPER_TIMEOUT, false).contains(helper));
        }
    }
}
