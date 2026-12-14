//! Windows USB Wi-Fi 동글 탐색(Win32 SetupAPI 직접 열거), 무창 WinUSB 셋팅 및 호환 Windows Wi-Fi 드라이버 원클릭 복귀.

#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::process::{Child, Command, ExitStatus, Stdio};
#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const CLASS_GUID_NET: &str = "{4d36e972-e325-11ce-bfc1-08002be10318}";
const CLASS_GUID_BLUETOOTH: &str = "{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverMode {
    /// WinDrop에서 바로 사용 가능한 WinUSB 드라이버 상태.
    WinUsb,
    /// 일반 Windows Wi-Fi(네트워크 어댑터) 드라이버 상태.
    StandardWifi,
    /// 기타 드라이버 상태.
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportLevel {
    /// 현재 WinDrop 내장 5 GHz 드라이버 지원.
    Supported5G,
    /// 현재 WinDrop 내장 2.4GHz 드라이버 지원 (RTL8188CU).
    Supported24G,
    /// 5 GHz 차기 지원 예정 칩셋.
    Planned5G,
    /// 기타 Wi-Fi 동글.
    Generic,
    /// 가상 드라이버 CD("Free Driver") 모드: Wi-Fi 모드로 전환해야 칩셋이 보인다.
    NeedsModeSwitch,
}

/// The negotiated USB link speed reported by the host, shared by both binaries.
pub fn usb_speed_label(speed: Option<nusb::Speed>) -> &'static str {
    match speed {
        Some(nusb::Speed::Low) => "USB Low (1.5 Mbps)",
        Some(nusb::Speed::Full) => "USB Full (12 Mbps)",
        Some(nusb::Speed::High) => "USB 2.0 High (480 Mbps)",
        Some(nusb::Speed::Super) => "USB 3.0 Super (5 Gbps)",
        Some(nusb::Speed::SuperPlus) => "USB 3.1+ SuperPlus (10+ Gbps)",
        _ => "USB ?",
    }
}

fn valid_bcd_usb(version: u16) -> bool {
    version != 0 && (0..4).all(|n| (version >> (n * 4)) & 0xf <= 9)
}

pub fn bcd_usb_label(version: u16) -> String {
    if !valid_bcd_usb(version) {
        return format!("unknown (0x{version:04X})");
    }
    format!("USB {:X}.{:02X}", version >> 8, version & 0xff)
}

pub fn usb_link_hint(speed: Option<nusb::Speed>, version: u16) -> Option<&'static str> {
    if speed != Some(nusb::Speed::High) || !valid_bcd_usb(version) { return None; }
    match version {
        0x0200 => Some("Current dongle descriptor advertises USB 2.00 only."),
        0x0210..=0x0299 => Some("SuperSpeed may be available. Check the USB 3.0 port/cable and, for applicable Realtek adapters, u2u3_switch."),
        0x0300..=0x0399 => Some("Dongle advertises SuperSpeed. Check the USB 3.0 port/cable and, for applicable Realtek adapters, u2u3_switch."),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn usb_descriptor_version_and_link_hints() {
    use nusb::Speed::{High, Super};
    for (raw, label) in [(0x0200, "USB 2.00"), (0x0210, "USB 2.10"), (0x0300, "USB 3.00"), (0x0320, "USB 3.20")] {
        assert_eq!(bcd_usb_label(raw), label);
        assert!(usb_link_hint(Some(Super), raw).is_none());
        assert!(usb_link_hint(None, raw).is_none());
    }
    assert_eq!(bcd_usb_label(0x02fa), "unknown (0x02FA)");
    assert!(usb_link_hint(Some(High), 0x02fa).is_none());
    assert!(usb_link_hint(Some(High), 0x0200).unwrap().contains("2.00 only"));
    assert!(usb_link_hint(Some(High), 0x0210).unwrap().contains("may be available"));
    assert!(usb_link_hint(Some(High), 0x0320).unwrap().contains("advertises SuperSpeed"));
}

pub fn usb2_bottleneck(info: &nusb::DeviceInfo) -> bool {
    use windrop::chipset_db::{ChipsetFamily::*, lookup};
    if info.speed() != Some(nusb::Speed::High) { return false; }
    let family = lookup(info.vendor_id(), info.product_id()).map(|chip| chip.family);
    (info.usb_version() >= 0x0210 && usb_link_hint(info.speed(), info.usb_version()).is_some())
        || matches!(family, Some(Rtl8812bu | Rtl8812au | Rtl8832bu | Mt7612u | Mt7921au))
        || info.product_string().is_some_and(|p| p.to_ascii_lowercase().contains("usb3"))
}

/// 동글 설정 카드의 행 버튼 동작. 렌더링·히트 테스트·클릭 처리가 모두 이 하나의 기준을 쓴다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    /// 지원 칩셋을 Windows 내장 WinUSB로 전환.
    SetUpWinUsb,
    /// WinUSB 상태의 지원·예정 칩셋을 일반 Windows Wi-Fi로 복귀.
    RestoreWifi,
    /// 가상 드라이버 CD 모드를 Wi-Fi 모드로 전환.
    SwitchMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DongleEntry {
    pub vid: u16,
    pub pid: u16,
    pub instance_id: String,
    pub physical_id: String,
    pub usb_port: Option<String>,
    pub friendly_name: String,
    pub chipset_hint: String,
    pub driver_mode: DriverMode,
    pub driver_inf: Option<String>,
    pub driver_provider: Option<String>,
    pub support: SupportLevel,
    pub usb_link: Option<nusb::Speed>,
    pub usb2_bottleneck: bool,
}

impl DongleEntry {
    /// 이 행에서 사용자가 누를 수 있는 동작.
    pub fn row_action(&self) -> Option<RowAction> {
        if self.support == SupportLevel::NeedsModeSwitch {
            return Some(RowAction::SwitchMode);
        }
        if self.driver_mode == DriverMode::WinUsb {
            return self.allows_wifi_restore().then_some(RowAction::RestoreWifi);
        }
        self.is_supported().then_some(RowAction::SetUpWinUsb)
    }
}

impl DongleEntry {
    pub fn vid_pid(&self) -> String {
        format!("{:04X}:{:04X}", self.vid, self.pid)
    }

    pub fn is_supported(&self) -> bool {
        matches!(self.support, SupportLevel::Supported5G | SupportLevel::Supported24G)
    }

    /// 이전 버전이 WinUSB 전환을 허용했던 ID도 Windows Wi-Fi로 복귀할 수 있다.
    fn allows_wifi_restore(&self) -> bool {
        self.is_supported() || self.support == SupportLevel::Planned5G
            || windrop::chipset_db::is_legacy_restore_id(self.vid, self.pid)
    }

    /// WinUSB로 전환할 수 있는지. 지원 칩셋만 허용한다.
    pub fn is_bindable(&self) -> bool {
        self.is_supported()
    }
}

/// 알려진 USB Wi-Fi 칩셋 (VID, PID) → (칩셋 이름, 지원 수준).
fn classify_chipset(vid: u16, pid: u16) -> Option<(&'static str, SupportLevel)> {
    let info = windrop::chipset_db::lookup(vid, pid)?;
    let level = match info.tier {
        windrop::chipset_db::SupportTier::Supported5G => SupportLevel::Supported5G,
        windrop::chipset_db::SupportTier::Supported24G => SupportLevel::Supported24G,
        windrop::chipset_db::SupportTier::Planned5G => SupportLevel::Planned5G,
        windrop::chipset_db::SupportTier::Generic => SupportLevel::Generic,
    };
    Some((info.name, level))
}

fn is_known_wifi_vendor(vid: u16) -> bool {
    windrop::chipset_db::is_known_wifi_vendor(vid)
}

fn parse_usb_instance(instance_id: &str) -> Option<(u16, u16, Option<u8>)> {
    let upper = instance_id.to_ascii_uppercase();
    let (hardware, serial) = upper.strip_prefix("USB\\")?.split_once('\\')?;
    if serial.is_empty() || serial.contains('\\') { return None; }
    let field = |prefix: &str, width: usize| {
        let mut matches = hardware.split('&').filter_map(|part| part.strip_prefix(prefix));
        let digits = matches.next()?;
        if matches.next().is_some() || digits.len() != width || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u16::from_str_radix(digits, 16).ok()
    };
    let mi = if hardware.split('&').any(|part| part.starts_with("MI_")) {
        Some(field("MI_", 2)? as u8)
    } else { None };
    Some((field("VID_", 4)?, field("PID_", 4)?, mi))
}

/// 복합 USB 장치 인스턴스 ID(`...&MI_02\...`)에서 인터페이스 번호를 파싱한다.
pub fn parse_composite_mi(instance_id: &str) -> Option<u8> {
    parse_usb_instance(instance_id)?.2
}

fn has_composite_mi(instance_id: &str) -> bool {
    parse_composite_mi(instance_id).is_some()
}

use radio_phy::NON_WLAN_USB_CLASSES;

/// 하드웨어/호환 ID의 `USB\Class_XX`에서 USB 인터페이스 클래스 코드를 읽는다.
fn usb_class_from_ids(dev: &RawUsbDevice) -> Option<u8> {
    let mut first = None;
    for id in dev.compatible_ids.iter().chain(&dev.hardware_ids) {
        let upper = id.to_ascii_uppercase();
        let Some(digits) = upper.split('&').next().and_then(|id| id.strip_prefix("USB\\CLASS_")) else { continue };
        if digits.len() != 2 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) { continue; }
        if let Ok(class) = u8::from_str_radix(digits, 16) {
            if NON_WLAN_USB_CLASSES.contains(&class) { return Some(class); }
            first.get_or_insert(class);
        }
    }
    first
}

/// 복합 장치 자식(`&MI_xx`)을 WLAN 기능으로 볼 수 있는지 판정한다.
/// 비-WLAN 클래스는 항상 거부하고, `Class_FF`는 WLAN 식별 근거가 동반될 때만, 그 외 클래스는
/// `Net` 클래스 또는 WLAN으로 확인된 WinUSB 인터페이스일 때만 인정한다 (R4-ENG-B4).
fn composite_interface_is_wlan(
    class_code: Option<u8>,
    is_net: bool,
    is_winusb: bool,
    has_wifi_evidence: bool,
) -> bool {
    match class_code {
        Some(c) if NON_WLAN_USB_CLASSES.contains(&c) => false,
        Some(0xFF) => is_net || has_wifi_evidence,
        _ => is_net || (is_winusb && has_wifi_evidence),
    }
}

/// `REG_MULTI_SZ`(NUL 구분, 이중 NUL 종료) UTF-16 버퍼를 문자열 목록으로 나눈다.
#[cfg(any(windows, test))]
fn split_multi_sz(u16s: &[u16]) -> Vec<String> {
    u16s.split(|&w| w == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

pub(crate) fn looks_like_non_wifi_nic(desc: &str) -> bool {
    let lower = desc.to_ascii_lowercase();
    if lower.contains("bluetooth") { return true; }
    if looks_like_wifi_desc(desc) { return false; }
    lower.contains("ethernet")
        || lower.contains("gbe")
        || lower.contains("gigabit")
        || lower.contains("fe family")
        || lower.contains("fast ethernet")
        || lower.contains("rndis")
        || lower.contains("remote ndis")
        || lower.contains("usb lan")
        || lower.contains("cdc ecm")
        || lower.contains("cdc ncm")
        || lower.contains("tethering")
        || lower.contains("asix")
        || lower.contains("ax88")
}

fn looks_like_wifi_desc(desc: &str) -> bool {
    let lower = desc.to_ascii_lowercase();
    lower.contains("wlan")
        || lower.contains("wi-fi")
        || lower.contains("wifi")
        || lower.contains("wireless")
        || lower.contains("802.11")
        || lower.contains("ac1200")
        || lower.contains("ac1300")
        || lower.contains("ax900")
        || lower.contains("ax1800")
}

#[derive(Default)]
struct RawUsbDevice {
    net_not_started: bool,
    instance_id: String,
    parent_id: Option<String>,
    bus_desc: String,
    windrop_guid: bool,
    desc: String,
    class_name: String,
    class_guid: String,
    service: String,
    driver_inf: Option<String>,
    driver_provider: Option<String>,
    hardware_ids: Vec<String>,
    compatible_ids: Vec<String>,
}

fn build_entries(raw_devices: Vec<RawUsbDevice>) -> Vec<DongleEntry> {
    let mut entries = Vec::new();
    let mut wlan_children = std::collections::HashMap::new();
    for dev in raw_devices {
        let Some((vid, pid, mi)) = parse_usb_instance(&dev.instance_id) else { continue };
        let composite = mi.is_some();
        let physical_id = if composite {
            let Some(parent) = dev.parent_id.as_ref().filter(|p| parse_usb_instance(p) == Some((vid, pid, None))) else { continue };
            parent.clone()
        } else {
            dev.instance_id.clone()
        };
        if windrop::chipset_db::is_cdrom_switch_mode(vid, pid) {
            if dev.service.eq_ignore_ascii_case("usbccgp") || usb_class_from_ids(&dev).is_some_and(|class| class != 8) { continue; }
            // 드라이버 CD 모드 동글은 대용량 저장장치(0x08)로 보이므로 일반 Wi-Fi 필터보다 먼저 올린다.
            entries.push(DongleEntry {
                vid,
                pid,
                friendly_name: if dev.desc.is_empty() { "USB Wi-Fi (driver CD)".into() } else { dev.desc },
                physical_id,
                usb_port: None,
                instance_id: dev.instance_id,
                chipset_hint: "USB Wi-Fi".into(),
                driver_mode: DriverMode::Other("CD-ROM".into()),
                driver_inf: dev.driver_inf,
                driver_provider: dev.driver_provider,
                support: SupportLevel::NeedsModeSwitch,
                usb_link: None,
                usb2_bottleneck: false,
            });
            continue;
        }
        // Even a Bluetooth-only child proves this physical node is a composite parent.
        let candidate_count = composite.then(|| wlan_children.entry(physical_id.to_ascii_uppercase()).or_insert(0usize));
        let guid_l = dev.class_guid.to_ascii_lowercase();
        let class_l = dev.class_name.to_ascii_lowercase();
        let svc_l = dev.service.to_ascii_lowercase();
        let is_bt = guid_l == CLASS_GUID_BLUETOOTH
            || class_l == "bluetooth"
            || svc_l == "bthusb";
        // 복합 USB 부모(usbccgp)는 BT 등 다른 기능을 함께 품으므로 절대 전환 대상으로 올리지 않는다.
        if is_bt || svc_l == "usbccgp" || dev.compatible_ids.iter().any(|id| id.eq_ignore_ascii_case(r"USB\COMPOSITE"))
            || looks_like_non_wifi_nic(&dev.desc) || (!composite && looks_like_non_wifi_nic(&dev.bus_desc)) {
            continue;
        }
        let known = classify_chipset(vid, pid);
        let is_net = guid_l == CLASS_GUID_NET || class_l == "net";
        let is_winusb = svc_l == "winusb";
        // 비-WLAN USB 클래스는 VID:PID가 지원 목록에 있어도 올리지 않는다.
        // 복합 장치의 형제 인터페이스는 WLAN/벤더 전용 기능임이 확인될 때만 올린다.
        let class_code = usb_class_from_ids(&dev);
        let has_wifi_evidence = dev.windrop_guid || looks_like_wifi_desc(&dev.bus_desc) || looks_like_wifi_desc(&dev.desc) || svc_l.contains("wlan") || svc_l.contains("rtw");
        if class_code.is_some_and(|c| NON_WLAN_USB_CLASSES.contains(&c)) {
            continue;
        }
        if let Some(count) = candidate_count {
            let wlan = composite_interface_is_wlan(class_code, is_net, is_winusb, has_wifi_evidence);
            // An unlabelled vendor-specific sibling can be the WLAN function too.
            if wlan || class_code == Some(0xFF) {
                *count += 1;
            }
            if !wlan { continue; }
        }
        // 유선 USB 랜/테더링 어댑터를 오인하지 않도록 Net 클래스는 알려진 칩셋 또는 Wi-Fi 문구가 있을 때만 포함.
        let include = known.is_some()
            || ((is_winusb || is_net) && windrop::chipset_db::is_legacy_restore_id(vid, pid))
            || (is_net && has_wifi_evidence)
            || (is_winusb && (is_known_wifi_vendor(vid) || has_wifi_evidence));
        if !include {
            continue;
        }
        let (chipset_hint, support) = match known {
            Some((name, level)) => (name.to_string(), level),
            None => ("USB Wi-Fi".to_string(), SupportLevel::Generic),
        };
        let driver_mode = if is_winusb {
            DriverMode::WinUsb
        } else if is_net && !dev.net_not_started {
            DriverMode::StandardWifi
        } else {
            DriverMode::Other(dev.class_name)
        };
        let friendly_name = if dev.desc.is_empty() {
            chipset_hint.clone()
        } else {
            dev.desc
        };
        entries.push(DongleEntry {
            vid,
            pid,
            instance_id: dev.instance_id,
            physical_id,
            usb_port: None,
            friendly_name,
            chipset_hint,
            driver_mode,
            driver_inf: dev.driver_inf,
            driver_provider: dev.driver_provider,
            support,
            usb_link: None,
            usb2_bottleneck: false,
        });
    }

    entries.retain(|entry| match wlan_children.get(&entry.physical_id.to_ascii_uppercase()) {
        Some(1) => has_composite_mi(&entry.instance_id),
        Some(_) => false,
        None => true,
    });
    // 지원되는 동글(5GHz → 2.4GHz) → 모드 전환 필요 → 5GHz 예정 → 기타 순으로 정렬
    entries.sort_by_key(|e| match e.support {
        SupportLevel::Supported5G => 0,
        SupportLevel::Supported24G => 1,
        SupportLevel::NeedsModeSwitch => 2,
        SupportLevel::Planned5G => 3,
        SupportLevel::Generic => 4,
    });
    entries
}

/// 로캘 독립적 값 형태 기반 `pnputil /enum-devices /connected` 파서 (단위 테스트용).
#[cfg(test)]
pub fn parse_pnputil_devices(output: &str) -> Vec<DongleEntry> {
    let mut raw_list = Vec::new();
    let mut cur = RawUsbDevice::default();

    let flush = |raw_list: &mut Vec<RawUsbDevice>, cur: &mut RawUsbDevice| {
        if !cur.instance_id.is_empty() {
            raw_list.push(std::mem::take(cur));
        } else {
            *cur = RawUsbDevice::default();
        }
    };

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            flush(&mut raw_list, &mut cur);
            continue;
        }
        let Some((key, val)) = line.split_once(':') else { continue };
        let k = key.trim();
        let v = val.trim();
        let v_upper = v.to_ascii_uppercase();
        if k == "Instance ID" || (cur.instance_id.is_empty() && v_upper.starts_with("USB\\VID_")) {
            cur.instance_id = v.to_string();
        } else if k == "Class GUID" || (v.starts_with('{') && v.ends_with('}') && v.len() == 38) {
            cur.class_guid = v.to_string();
        } else if k == "Driver Name" || v.to_ascii_lowercase().ends_with(".inf") {
            cur.driver_inf = Some(v.to_string());
        } else if k == "Device Description" {
            cur.desc = v.to_string();
        } else if k == "Class Name" {
            cur.class_name = v.to_string();
        } else if cur.desc.is_empty() && !cur.instance_id.is_empty() && !v.is_empty() {
            // 현지화 Windows(한국어/일본어 등)에서는 Instance ID 바로 다음 줄이 장치 설명이다.
            cur.desc = v.to_string();
        }
    }
    flush(&mut raw_list, &mut cur);
    build_entries(raw_list)
}

#[cfg(windows)]
fn read_dev_reg_string(
    hdevinfo: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    devinfo: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    prop: windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY,
) -> String {
    use windows::Win32::System::Registry::REG_SZ;
    let words = read_reg_words(hdevinfo, devinfo, prop, REG_SZ);
    let end = words.iter().position(|&w| w == 0).unwrap_or(words.len());
    String::from_utf16_lossy(&words[..end])
}

#[cfg(windows)]
fn read_dev_reg_multi_sz(
    hdevinfo: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    devinfo: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    prop: windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY,
) -> Vec<String> {
    use windows::Win32::System::Registry::REG_MULTI_SZ;
    split_multi_sz(&read_reg_words(hdevinfo, devinfo, prop, REG_MULTI_SZ))
}

#[cfg(windows)]
fn read_reg_words(
    hdevinfo: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    devinfo: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    prop: windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY,
    expected: windows::Win32::System::Registry::REG_VALUE_TYPE,
) -> Vec<u16> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::SetupDiGetDeviceRegistryPropertyW;

    let mut needed = 0u32;
    let _ = unsafe { SetupDiGetDeviceRegistryPropertyW(hdevinfo, devinfo, prop, None, None, Some(&mut needed)) };
    if needed == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; needed as usize];
    let mut kind = 0;
    if unsafe { SetupDiGetDeviceRegistryPropertyW(hdevinfo, devinfo, prop, Some(&mut kind), Some(&mut buf), Some(&mut needed)) }
        .is_err() || kind != expected.0 || !needed.is_multiple_of(2)
    {
        return Vec::new();
    }
    buf.truncate(needed as usize);
    buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect()
}

#[cfg(windows)]
fn read_dev_prop_string(
    hdevinfo: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    devinfo: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    key: &windows::Win32::Foundation::DEVPROPKEY,
) -> Option<String> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::SetupDiGetDevicePropertyW;
    use windows::Win32::Devices::Properties::{DEVPROPTYPE, DEVPROP_TYPE_STRING};

    let mut prop_type = DEVPROPTYPE(0);
    let mut needed = 0u32;
    let _ = unsafe { SetupDiGetDevicePropertyW(hdevinfo, devinfo, key, &mut prop_type, None, Some(&mut needed), 0) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    unsafe {
        SetupDiGetDevicePropertyW(hdevinfo, devinfo, key, &mut prop_type, Some(&mut buf), Some(&mut needed), 0)
    }
    .ok()?;
    if prop_type != DEVPROP_TYPE_STRING || !needed.is_multiple_of(2) { return None; }
    buf.truncate(needed as usize);
    let u16s: Vec<u16> = buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&w| w != 0)
        .collect();
    let s = String::from_utf16_lossy(&u16s);
    if s.is_empty() { None } else { Some(s) }
}

/// Win32 SetupAPI를 직접 호출해 현재 연결된 모든 USB Wi-Fi 동글을 로캘과 무관하게 조회한다.
#[cfg(windows)]
pub fn scan_dongles_setupapi() -> Vec<DongleEntry> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::Win32::Devices::Properties::{DEVPKEY_Device_DriverInfPath, DEVPKEY_Device_DriverProvider};
    use windows::core::w;

    let Ok(hdevinfo) = (unsafe { SetupDiGetClassDevsW(None, w!("USB"), None, DIGCF_PRESENT | DIGCF_ALLCLASSES) })
    else {
        return Vec::new();
    };
    let _guard = DeviceSet(hdevinfo);

    let mut raw_list = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut devinfo = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        if let Err(error) = unsafe { SetupDiEnumDeviceInfo(hdevinfo, idx, &mut devinfo) } {
            if error.code() == windows::Win32::Foundation::ERROR_NO_MORE_ITEMS.to_hresult() { break; }
            log::warn!("USB device enumeration stopped at index {idx}: {error}");
            return Vec::new();
        }
        idx += 1;

        let mut id_len = 0u32;
        let _ = unsafe { SetupDiGetDeviceInstanceIdW(hdevinfo, &devinfo, None, Some(&mut id_len)) };
        if id_len == 0 {
            continue;
        }
        let mut id_buf = vec![0u16; id_len as usize];
        if unsafe { SetupDiGetDeviceInstanceIdW(hdevinfo, &devinfo, Some(&mut id_buf), Some(&mut id_len)) }.is_err() {
            continue;
        }
        let end = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
        let instance_id = String::from_utf16_lossy(&id_buf[..end]);

        let friendly = read_dev_reg_string(hdevinfo, &devinfo, SPDRP_FRIENDLYNAME);
        let desc = if !friendly.is_empty() {
            friendly
        } else {
            read_dev_reg_string(hdevinfo, &devinfo, SPDRP_DEVICEDESC)
        };
        let class_name = read_dev_reg_string(hdevinfo, &devinfo, SPDRP_CLASS);
        let class_guid = devinfo.ClassGuid;
        let class_guid = format!("{{{class_guid:?}}}");
        let service = read_dev_reg_string(hdevinfo, &devinfo, SPDRP_SERVICE);
        let driver_inf = read_dev_prop_string(hdevinfo, &devinfo, &DEVPKEY_Device_DriverInfPath);
        let driver_provider = read_dev_prop_string(hdevinfo, &devinfo, &DEVPKEY_Device_DriverProvider);
        let hardware_ids = read_dev_reg_multi_sz(hdevinfo, &devinfo, SPDRP_HARDWAREID);
        let compatible_ids = read_dev_reg_multi_sz(hdevinfo, &devinfo, SPDRP_COMPATIBLEIDS);

        use windows::Win32::Devices::Properties::{DEVPKEY_Device_Parent, DEVPKEY_Device_BusReportedDeviceDesc};
        let parent_id = read_dev_prop_string(hdevinfo, &devinfo, &DEVPKEY_Device_Parent);
        let bus_desc = read_dev_prop_string(hdevinfo, &devinfo, &DEVPKEY_Device_BusReportedDeviceDesc).unwrap_or_default();
        let windrop_guid = service.eq_ignore_ascii_case("WinUSB") && has_composite_mi(&instance_id)
            && device_has_windrop_guid(hdevinfo, &devinfo);
        let mut status = CM_DEVNODE_STATUS_FLAGS::default();
        let mut problem = CM_PROB::default();
        let net_not_started = (class_name.eq_ignore_ascii_case("net") || class_guid.eq_ignore_ascii_case(CLASS_GUID_NET)) && (
            !class_guid.eq_ignore_ascii_case(CLASS_GUID_NET) || service.is_empty() || driver_inf.is_none()
                || unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, devinfo.DevInst, 0) } != CR_SUCCESS
                || !status.contains(DN_STARTED) || status.contains(DN_HAS_PROBLEM) || problem.0 != 0
        );
        raw_list.push(RawUsbDevice {
            parent_id, bus_desc, windrop_guid, net_not_started,
            instance_id,
            desc,
            class_name,
            class_guid,
            service,
            driver_inf,
            driver_provider,
            hardware_ids,
            compatible_ids,
        });
    }
    build_entries(raw_list)
}

/// 현재 PC에 연결된 USB Wi-Fi 동글 목록을 조회한다 (실제 USB 링크 속도 포함).
pub fn scan_dongles() -> Vec<DongleEntry> {
    #[cfg(windows)]
    { scan_dongles_with_usb(&list_usb_devices()) }
    #[cfg(not(windows))]
    { Vec::new() }
}

pub fn scan_dongles_with_usb(devices: &[nusb::DeviceInfo]) -> Vec<DongleEntry> {
    #[cfg(windows)]
    {
        let mut entries = scan_dongles_setupapi();
        fill_usb_links(&mut entries, devices);
        entries
    }
    #[cfg(not(windows))]
    {
        let _ = devices;
        Vec::new()
    }
}

pub fn matches_usb_info(entry: &DongleEntry, info: &nusb::DeviceInfo) -> bool {
    if (entry.vid, entry.pid) != (info.vendor_id(), info.product_id()) { return false; }
    #[cfg(windows)]
    { entry.physical_id.eq_ignore_ascii_case(&info.instance_id().to_string_lossy()) }
    #[cfg(not(windows))]
    { false }
}

#[cfg(windows)]
fn find_usb_info<'a>(devices: &'a [nusb::DeviceInfo], entry: &DongleEntry) -> Option<&'a nusb::DeviceInfo> {
    devices.iter().find(|d| matches_usb_info(entry, d))
}

pub fn usb_info_for(entry: &DongleEntry) -> Option<nusb::DeviceInfo> {
    list_usb_devices().into_iter().find(|info| matches_usb_info(entry, info))
}

fn list_usb_devices() -> Vec<nusb::DeviceInfo> {
    use nusb::MaybeFuture;
    nusb::list_devices().wait().map(|it| it.collect()).unwrap_or_default()
}

pub fn has_driver_cd_function(device_class: u8, mut classes: impl Iterator<Item = u8>, setup_cd: bool) -> bool {
    match classes.next() {
        Some(first) => first == 0x08 || classes.any(|class| class == 0x08),
        None => device_class == 0x08 || (matches!(device_class, 0 | 0xef) && setup_cd),
    }
}

#[cfg(windows)]
fn fill_usb_links(entries: &mut Vec<DongleEntry>, devices: &[nusb::DeviceInfo]) {
    entries.retain_mut(|e| {
        if let Some(d) = find_usb_info(devices, e) {
            let mi = parse_composite_mi(&e.instance_id);
            if e.support == SupportLevel::NeedsModeSwitch {
                if !has_driver_cd_function(d.class(), d.interfaces().map(|i| i.class()), true) { return false; }
                if let Some(mi) = mi && d.interfaces().next().is_some()
                    && !d.interfaces().any(|i| i.interface_number() == mi && i.class() == 0x08) {
                    return false;
                }
            } else if d.interfaces().next().is_some() {
                if wlan_interface(d, mi).is_none() { return false; }
            } else if NON_WLAN_USB_CLASSES.contains(&d.class()) {
                return false;
            }
            e.chipset_hint.push_str(&format!(" | bcdUSB {}", bcd_usb_label(d.usb_version())));
            e.usb_link = d.speed();
            e.usb2_bottleneck = usb2_bottleneck(d);
            e.usb_port = d.location_paths().iter().find(|p| !p.is_empty()).map(|p| p.to_string_lossy().into_owned());
        }
        true
    });
}

pub fn wlan_interface(info: &nusb::DeviceInfo, preferred: Option<u8>) -> Option<u8> {
    let interfaces: Vec<_> = info.interfaces().map(|i| (i.interface_number(), i.class())).collect();
    verified_wlan_interface(&interfaces, preferred)
}

fn verified_wlan_interface(interfaces: &[(u8, u8)], preferred: Option<u8>) -> Option<u8> {
    // Without descriptors only an independently identified SetupAPI WLAN child supplies an interface number.
    if interfaces.is_empty() { return preferred; }
    if preferred.is_some_and(|mi| interfaces.iter().any(|&(number, class)| number != mi && class == 0xff)) {
        return None;
    }
    match radio_phy::select_wlan_interface_candidates(interfaces, preferred).as_slice() {
        [interface] => Some(*interface),
        _ => None,
    }
}

pub fn probe_claim(info: &nusb::DeviceInfo, interface: u8) -> Result<(), nusb::Error> {
    use nusb::MaybeFuture;
    probe_open_interface(&info.open().wait()?, interface)
}

pub fn probe_open_interface(dev: &nusb::Device, interface: u8) -> Result<(), nusb::Error> {
    use nusb::MaybeFuture;
    dev.claim_interface(interface).wait().map(|_| ())
}

pub fn claim_busy(e: &nusb::Error) -> bool {
    if e.kind() == nusb::ErrorKind::Busy { return true; }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{ERROR_BUSY, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, WIN32_ERROR};
        matches!(e.os_error().map(WIN32_ERROR), Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_BUSY))
    }
    #[cfg(not(windows))]
    { false }
}

pub fn usb_target(entry: &DongleEntry) -> Option<(nusb::DeviceInfo, u8)> {
    let info = usb_info_for(entry)?;
    let preferred = parse_composite_mi(&entry.instance_id);
    let interface = if info.interfaces().next().is_none() {
        // Windows can omit interface summaries for a WinUSB device. Inspect its active configuration.
        use nusb::MaybeFuture;
        let dev = info.open().wait().ok()?;
        let cfg = dev.active_configuration().ok()?;
        let interfaces: Vec<_> = cfg.interface_alt_settings()
            .filter(|alt| alt.alternate_setting() == 0)
            .map(|alt| (alt.interface_number(), alt.class()))
            .collect();
        if interfaces.is_empty() || interfaces.len() != usize::from(cfg.num_interfaces()) { return None; }
        verified_wlan_interface(&interfaces, preferred)?
    } else {
        wlan_interface(&info, preferred)?
    };
    Some((info, interface))
}

fn entry_claim(entry: &DongleEntry) -> Option<Result<(), nusb::Error>> {
    let (info, interface) = usb_target(entry)?;
    Some(probe_claim(&info, interface))
}

#[cfg(windows)]
fn valid_usb_instance_id(id: &str) -> bool {
    use windows::Win32::Devices::DeviceAndDriverInstallation::MAX_DEVICE_ID_LEN;
    id.len() < MAX_DEVICE_ID_LEN as usize
        && parse_usb_instance(id).is_some()
        && id.bytes().all(|b| (0x21..=0x7f).contains(&b) && !matches!(b, b',' | b'*' | b'?'))
}

#[cfg(windows)]
fn quoted_instance_id(id: &str) -> Result<String, u32> {
    if !valid_usb_instance_id(id) {
        return Err(helper_exit::INVALID_INSTANCE_ID);
    }
    // In a quoted Windows argument, double any backslashes immediately before a literal quote.
    let mut arg = String::from("\"");
    let mut backslashes = 0;
    for ch in id.chars() {
        if ch == '"' {
            arg.extend(std::iter::repeat_n('\\', backslashes + 1));
        }
        arg.push(ch);
        backslashes = if ch == '\\' { backslashes + 1 } else { 0 };
    }
    arg.push('"');
    Ok(arg)
}

#[cfg(windows)]
fn system_directory_path(read: impl Fn(&mut [u16]) -> u32) -> std::io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buf = vec![0u16; 260];
    loop {
        let len = read(&mut buf) as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len < buf.len() {
            return Ok(std::ffi::OsString::from_wide(&buf[..len]).into());
        }
        buf.resize(len + 1, 0);
    }
}

#[cfg(windows)]
fn windows_dir() -> std::io::Result<PathBuf> {
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    system_directory_path(|buf| unsafe { GetSystemWindowsDirectoryW(Some(buf)) })
}

#[cfg(windows)]
fn system32_dir() -> std::io::Result<PathBuf> {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    system_directory_path(|buf| unsafe { GetSystemDirectoryW(Some(buf)) })
}

/// 클래스 제한이 없는 집합에 Windows 내장 `winusb.inf`의 드라이버 목록을 만든다.
#[cfg(windows)]
fn build_inbox_winusb_list(
    hdevinfo: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;

    let inf_path = windows_dir().map_err(|e| e.to_string())?.join("INF").join("winusb.inf");
    let mut params = SP_DEVINSTALL_PARAMS_W {
        cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
        ..Default::default()
    };
    unsafe { SetupDiGetDeviceInstallParamsW(hdevinfo, None, &mut params) }
        .map_err(|e| format!("설치 파라미터 조회 실패: {e}"))?;
    params.Flags |= DI_ENUMSINGLEINF | DI_QUIETINSTALL;
    params.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
    let path: Vec<_> = inf_path.as_os_str().encode_wide().chain([0]).collect();
    params.DriverPath.get_mut(..path.len()).ok_or("winusb.inf 경로가 너무 깁니다")?.copy_from_slice(&path);
    unsafe { SetupDiSetDeviceInstallParamsW(hdevinfo, None, &params) }
        .map_err(|e| format!("winusb.inf 지정 실패: {e}"))?;
    unsafe { SetupDiBuildDriverInfoList(hdevinfo, None, SPDIT_CLASSDRIVER) }
        .map_err(|e| format!("winusb.inf 드라이버 목록 생성 실패: {e}"))
}

#[cfg(windows)]
fn find_inbox_winusb_driver(
    hdevinfo: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dev: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
) -> Result<windows::Win32::Devices::DeviceAndDriverInstallation::SP_DRVINFO_DATA_V2_W, String> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    let mut idx = 0u32;
    loop {
        let mut drv = SP_DRVINFO_DATA_V2_W {
            cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
            ..Default::default()
        };
        if let Err(e) = unsafe { SetupDiEnumDriverInfoW(hdevinfo, Some(dev), SPDIT_CLASSDRIVER, idx, &mut drv) } {
            return Err(format!("winusb.inf에서 WINUSB 설치 섹션을 찾지 못했습니다: {e}"));
        }
        let detail = driver_detail(hdevinfo, Some(dev), &drv).map_err(|e| e.to_string())?;
        let section = detail.SectionName;
        let end = section.iter().position(|&c| c == 0).unwrap_or(section.len());
        if String::from_utf16_lossy(&section[..end]).eq_ignore_ascii_case("WINUSB") {
            return Ok(drv);
        }
        idx += 1;
    }
}

#[cfg(windows)]
fn driver_detail(
    set: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dev: Option<*const windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA>,
    drv: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DRVINFO_DATA_V2_W,
) -> windows::core::Result<windows::Win32::Devices::DeviceAndDriverInstallation::SP_DRVINFO_DETAIL_DATA_W> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    let bytes = size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32;
    let mut detail = SP_DRVINFO_DETAIL_DATA_W { cbSize: bytes, ..Default::default() };
    // SetupAPI fills the fixed fields even when the trailing hardware ID list does not fit.
    match unsafe { SetupDiGetDriverInfoDetailW(set, dev, drv, Some(&mut detail), bytes, None) } {
        Err(e) if e.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() => Err(e),
        _ => Ok(detail),
    }
}

use crate::strings::helper_exit;

const WINDROP_GUID: &str = "{E3A7F910-4D2B-4C81-9E5A-57494E44524F}";

#[cfg(windows)]
fn guid_value(key: windows::Win32::System::Registry::HKEY, name: windows::core::PCWSTR)
    -> windows::core::Result<Option<(windows::Win32::System::Registry::REG_VALUE_TYPE, Vec<u8>)>>
{
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA};
    use windows::Win32::System::Registry::{RegQueryValueExW, REG_MULTI_SZ, REG_SZ, REG_VALUE_TYPE};
    let mut bytes = 0;
    let mut ty = REG_VALUE_TYPE::default();
    let status = unsafe { RegQueryValueExW(key, name, None, None, None, Some(&mut bytes)) };
    if status == ERROR_FILE_NOT_FOUND { return Ok(None); }
    status.ok()?;
    let mut buf = vec![0u8; bytes as usize];
    unsafe { RegQueryValueExW(key, name, None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut bytes)) }.ok()?;
    if !matches!(ty, REG_MULTI_SZ | REG_SZ) || !bytes.is_multiple_of(2) {
        return Err(ERROR_INVALID_DATA.to_hresult().into());
    }
    buf.truncate(bytes as usize);
    Ok(Some((ty, buf)))
}

#[cfg(windows)]
fn decode_guid_value(buf: &[u8]) -> Vec<String> {
    split_multi_sz(&buf.as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect::<Vec<_>>())
}

#[cfg(windows)]
fn interface_guids(key: windows::Win32::System::Registry::HKEY) -> windows::core::Result<Vec<String>> {
    use windows::core::w;
    for name in [w!("DeviceInterfaceGUIDs"), w!("DeviceInterfaceGUID")] {
        if let Some((_, bytes)) = guid_value(key, name)? { return Ok(decode_guid_value(&bytes)); }
    }
    Ok(Vec::new())
}

#[cfg(any(windows, test))]
fn winusb_guid_data(existing: &[String]) -> Vec<u8> {
    // nusb opens a composite WinUSB interface with the first GUID in the value.
    let others = existing.iter().map(String::as_str).filter(|g| !g.eq_ignore_ascii_case(WINDROP_GUID));
    std::iter::once(WINDROP_GUID).chain(others).flat_map(|g| g.encode_utf16().chain([0]))
        .chain([0]).flat_map(u16::to_le_bytes).collect()
}

#[cfg(windows)]
fn device_has_windrop_guid(set: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    device: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA) -> bool {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::Win32::System::Registry::{KEY_QUERY_VALUE, RegCloseKey};
    let Ok(key) = (unsafe { SetupDiOpenDevRegKey(set, device, DICS_FLAG_GLOBAL.0, 0, DIREG_DEV, KEY_QUERY_VALUE.0) }) else { return false };
    let guids = interface_guids(key);
    unsafe { let _ = RegCloseKey(key); }
    guids.is_ok_and(|v| v.iter().any(|g| g.eq_ignore_ascii_case(WINDROP_GUID)))
}

#[cfg(windows)]
struct DeviceSet(windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO);

#[cfg(windows)]
impl Drop for DeviceSet {
    fn drop(&mut self) {
        unsafe { let _ = windows::Win32::Devices::DeviceAndDriverInstallation::SetupDiDestroyDeviceInfoList(self.0); }
    }
}

#[cfg(windows)]
impl DeviceSet {
    fn new() -> Result<Self, u8> {
        use windows::Win32::Devices::DeviceAndDriverInstallation::SetupDiCreateDeviceInfoList;
        unsafe { SetupDiCreateDeviceInfoList(None, None) }.map(Self).map_err(|_| helper_exit::DEVICE_OPEN_FAILED as u8)
    }

    fn open_node(&self, instance_id: &str, flags: u32)
        -> Result<windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA, u8>
    {
        use windows::Win32::Devices::DeviceAndDriverInstallation::*;
        let id: Vec<u16> = instance_id.encode_utf16().chain([0]).collect();
        let mut dev = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        unsafe { SetupDiOpenDeviceInfoW(self.0, windows::core::PCWSTR(id.as_ptr()), None, flags, Some(&mut dev)) }
            .map_err(|_| helper_exit::DEVICE_OPEN_FAILED as u8)?;
        Ok(dev)
    }
}

#[derive(Debug, PartialEq)]
enum HelperRequest<'a> { Install(&'a str), Restore(&'a str) }

fn parse_helper(args: &[String]) -> Option<Result<HelperRequest<'_>, u8>> {
    if !args.iter().any(|a| a == "--install-winusb" || a == "--restore-wifi") { return None; }
    Some(match args {
        [mode, id] if mode == "--restore-wifi" => Ok(HelperRequest::Restore(id)),
        [mode, id] if mode == "--install-winusb" => Ok(HelperRequest::Install(id)),
        _ => Err(helper_exit::INVALID_INSTANCE_ID as u8),
    })
}

#[cfg(windows)]
pub fn dispatch_helper(args: &[String]) -> Option<std::process::ExitCode> {
    let result = parse_helper(args)?.and_then(|request| match request {
        HelperRequest::Install(id) => run_install_winusb_helper(id),
        HelperRequest::Restore(id) => run_restore_wifi_helper(id),
    });
    Some(std::process::ExitCode::from(result.err().unwrap_or(0)))
}

/// 관리자 헬퍼가 선택한 장치에 WinUSB 인터페이스 GUID를 등록한다.
/// Windows 내장 서명된 `winusb.inf`를 적용하고 장치를 다시 시작한다.
/// 결과는 프로세스 종료 코드로 반환한다.
#[cfg(windows)]
pub fn run_install_winusb_helper(instance_id: &str) -> Result<(), u8> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;

    if !valid_usb_instance_id(instance_id) {
        return Err(helper_exit::INVALID_INSTANCE_ID as u8);
    }
    // 관리자 헬퍼가 직접 SetupAPI로 대상 장치를 재검증해 지원 칩셋 외 장치 변경을 차단한다.
    let entry = scan_dongles()
        .into_iter()
        .find(|d| d.instance_id.eq_ignore_ascii_case(instance_id) && d.is_bindable())
        .ok_or(helper_exit::DEVICE_OPEN_FAILED as u8)?;

    // Build the global list first. Writing SPDRP_CLASSGUID would delete the working driver's software key.
    let set = DeviceSet::new()?;
    build_inbox_winusb_list(set.0).map_err(|_| helper_exit::WINUSB_INF_NOT_FOUND as u8)?;
    let dev = set.open_node(instance_id, DIOD_INHERIT_CLASSDRVS)?;
    let selected = find_inbox_winusb_driver(set.0, &dev).map_err(|_| helper_exit::WINUSB_INF_NOT_FOUND as u8)?;
    let mut params = SP_DEVINSTALL_PARAMS_W { cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32, ..Default::default() };
    unsafe { SetupDiGetDeviceInstallParamsW(set.0, Some(&dev), &mut params) }
        .map_err(|_| helper_exit::DRIVER_INSTALL_FAILED as u8)?;
    params.Flags |= DI_QUIETINSTALL;
    unsafe { SetupDiSetDeviceInstallParamsW(set.0, Some(&dev), &params) }
        .map_err(|_| helper_exit::DRIVER_INSTALL_FAILED as u8)?;
    let mut attempted = false;
    let result = with_winusb_interface(set.0, &dev, || {
        attempted = true;
        bind_inbox_winusb(set.0, &dev, &selected, instance_id)
    });
    drop(set);
    finish_winusb_install(result, attempted && entry.driver_mode != DriverMode::WinUsb, || {
        restore_wifi_binding(instance_id, entry.driver_inf.as_deref())?;
        let (outcome, _) = wait_for_entry(&entry, std::time::Duration::from_secs(10), |d| d.driver_mode == DriverMode::StandardWifi);
        if outcome != SwitchOutcome::Confirmed { return Err(helper_exit::WIFI_DRIVER_FAILED as u8); }
        Ok(())
    })
}

#[cfg(any(windows, test))]
fn finish_winusb_install(result: Result<(), u8>, recover_wifi: bool, recover: impl FnOnce() -> Result<(), u8>) -> Result<(), u8> {
    if let Err(code) = result && code != helper_exit::REBOOT_REQUIRED as u8 && recover_wifi {
        recover().map_err(|e| if e == helper_exit::REBOOT_REQUIRED as u8 { e } else { helper_exit::ROLLBACK_FAILED as u8 })?;
    }
    result
}

#[cfg(windows)]
fn bind_inbox_winusb(
    set: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dev: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    drv: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DRVINFO_DATA_V2_W,
    instance_id: &str,
) -> Result<(), u8> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    let mut reboot = windows::core::BOOL::default();
    unsafe { DiInstallDevice(None, set, dev, Some(drv), DIINSTALLDEVICE_FLAGS(0), Some(&mut reboot)) }
        .map_err(|_| helper_exit::DRIVER_INSTALL_FAILED as u8)?;
    if reboot.as_bool() { return Err(helper_exit::REBOOT_REQUIRED as u8); }

    // Restart the selected node so WinUSB publishes the interface GUID.
    run_pnputil(&["/restart-device", instance_id], helper_exit::DEVICE_RESTART_FAILED)
}

#[cfg(windows)]
fn run_pnputil(args: &[&str], failure: u32) -> Result<(), u8> {
    let pnputil = system32_dir().map_err(|_| failure as u8)?.join("pnputil.exe");
    // Only the exit code is used. NUL consumes both streams without pipe backpressure.
    let mut child = Command::new(pnputil).args(args).creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().map_err(|_| failure as u8)?;
    match wait_for_child(&mut child, Duration::from_secs(60)) {
        Ok(status) if status.success() => Ok(()),
        Ok(status) if status.code() == Some(3010) => Err(helper_exit::REBOOT_REQUIRED as u8),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err(helper_exit::PNPUTIL_TIMEOUT as u8),
        _ => Err(failure as u8),
    }
}

#[cfg(windows)]
fn wait_for_child(child: &mut Child, timeout: Duration) -> std::io::Result<ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? { return Ok(status); }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            child.kill()?;
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

/// Register the interface on the hardware key before installing WinUSB.
#[cfg(windows)]
fn with_winusb_interface(
    set: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dev: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    install: impl FnOnce() -> Result<(), u8>,
) -> Result<(), u8> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::Win32::System::Registry::{REG_MULTI_SZ, RegCloseKey, RegDeleteValueW, RegSetValueExW};
    use windows::core::w;
    let key = unsafe { SetupDiCreateDevRegKeyW(set, dev, DICS_FLAG_GLOBAL.0, 0, DIREG_DEV, None, None) }
        .map_err(|_| helper_exit::REGISTRY_WRITE_FAILED as u8)?;
    let value = w!("DeviceInterfaceGUIDs");
    let reg_error = |_| helper_exit::REGISTRY_WRITE_FAILED as u8;
    let result = (|| {
        let prior = guid_value(key, value).map_err(reg_error)?;
        let guids = match &prior {
            Some((_, bytes)) => decode_guid_value(bytes),
            None => interface_guids(key).map_err(reg_error)?,
        };
        let data = winusb_guid_data(&guids);
        if prior.as_ref().is_some_and(|(ty, bytes)| *ty == REG_MULTI_SZ && *bytes == data) { return install(); }
        unsafe { RegSetValueExW(key, value, None, REG_MULTI_SZ, Some(&data)) }.ok().map_err(reg_error)?;
        let result = install();
        if let Err(code) = result && code != helper_exit::REBOOT_REQUIRED as u8 {
            let rollback_error = |_| helper_exit::ROLLBACK_FAILED as u8;
            // A driver may have written a new value during installation. Revert only our own write.
            if guid_value(key, value).map_err(rollback_error)? == Some((REG_MULTI_SZ, data)) {
                let status = match prior {
                    Some((ty, bytes)) => unsafe { RegSetValueExW(key, value, None, ty, Some(&bytes)) },
                    None => unsafe { RegDeleteValueW(key, value) },
                };
                status.ok().map_err(rollback_error)?;
            }
        }
        result
    })();
    unsafe { let _ = RegCloseKey(key); }
    result
}

// Among compatible Net drivers, rollback prefers the original INF. Other ties follow Windows driver ranking.
#[cfg(any(windows, test))]
fn wifi_driver_order(previous_inf: Option<&str>, path: &str, rank: u32, date: u64, version: u64)
    -> (bool, u32, std::cmp::Reverse<u64>, std::cmp::Reverse<u64>)
{
    let basename = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let previous = previous_inf.is_some_and(|name| name.eq_ignore_ascii_case(basename));
    (!previous, rank, std::cmp::Reverse(date), std::cmp::Reverse(version))
}

/// Prefer a compatible Net-class driver for this instance even when a Zadig package ranks first.
#[cfg(windows)]
fn install_compatible_wifi(instance_id: &str, previous_inf: Option<&str>) -> Result<bool, u8> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::core::{BOOL, GUID, PCWSTR};
    let set = DeviceSet::new()?;
    let mut dev = set.open_node(instance_id, 0)?;
    let mut params = SP_DEVINSTALL_PARAMS_W { cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32, ..Default::default() };
    unsafe { SetupDiGetDeviceInstallParamsW(set.0, Some(&dev), &mut params) }
        .map_err(|_| helper_exit::WIFI_DRIVER_FAILED as u8)?;
    params.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
    params.FlagsEx &= !DI_FLAGSEX_USECLASSFORCOMPAT;
    params.Flags &= !DI_COMPAT_FROM_CLASS;
    params.Flags |= DI_QUIETINSTALL;
    unsafe { SetupDiSetDeviceInstallParamsW(set.0, Some(&dev), &params) }
        .map_err(|_| helper_exit::WIFI_DRIVER_FAILED as u8)?;
    unsafe { SetupDiBuildDriverInfoList(set.0, Some(&mut dev), SPDIT_COMPATDRIVER) }
        .map_err(|_| helper_exit::WIFI_DRIVER_FAILED as u8)?;
    let mut index = 0;
    let mut candidate = None;
    loop {
        let mut drv = SP_DRVINFO_DATA_V2_W { cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32, ..Default::default() };
        if let Err(e) = unsafe { SetupDiEnumDriverInfoW(set.0, Some(&dev), SPDIT_COMPATDRIVER, index, &mut drv) } {
            if e.code() == windows::Win32::Foundation::ERROR_NO_MORE_ITEMS.to_hresult() { break; }
            return Err(helper_exit::WIFI_DRIVER_FAILED as u8);
        }
        index += 1;
        let detail = driver_detail(set.0, Some(&dev), &drv).map_err(|_| helper_exit::WIFI_DRIVER_FAILED as u8)?;
        let mut class = GUID::zeroed();
        let mut name = [0u16; 256];
        let inf_name = detail.InfFileName;
        let inf = PCWSTR(inf_name.as_ptr());
        if unsafe { SetupDiGetINFClassW(inf, &mut class, &mut name, None) }.is_err()
            || class != GUID::from_u128(0x4d36e972_e325_11ce_bfc1_08002be10318) { continue; }
        let mut install = SP_DRVINSTALL_PARAMS { cbSize: size_of::<SP_DRVINSTALL_PARAMS>() as u32, ..Default::default() };
        unsafe { SetupDiGetDriverInstallParamsW(set.0, Some(&dev), &drv, &mut install) }
            .map_err(|_| helper_exit::WIFI_DRIVER_FAILED as u8)?;
        if install.Flags.contains(DNF_BAD_DRIVER) { continue; }
        let end = inf_name.iter().position(|&c| c == 0).unwrap_or(inf_name.len());
        let path = String::from_utf16_lossy(&inf_name[..end]);
        let date = (u64::from(drv.DriverDate.dwHighDateTime) << 32) | u64::from(drv.DriverDate.dwLowDateTime);
        let order = wifi_driver_order(previous_inf, &path, install.Rank, date, drv.DriverVersion);
        if candidate.as_ref().is_none_or(|(best, _)| order < *best) {
            candidate = Some((order, drv));
        }
    }
    let Some((_, drv)) = candidate else { return Ok(false) };
    let mut reboot = BOOL::default();
    unsafe { DiInstallDevice(None, set.0, &dev, Some(&drv), DIINSTALLDEVICE_FLAGS(0), Some(&mut reboot)) }
        .map_err(|_| helper_exit::WIFI_DRIVER_FAILED as u8)?;
    if reboot.as_bool() { return Err(helper_exit::REBOOT_REQUIRED as u8); }
    Ok(true)
}

/// Restore a compatible WLAN driver on the selected node. Keep shared Driver Store packages intact.
#[cfg(windows)]
pub fn run_restore_wifi_helper(instance_id: &str) -> Result<(), u8> {
    if !valid_usb_instance_id(instance_id) {
        return Err(helper_exit::INVALID_INSTANCE_ID as u8);
    }
    if !scan_dongles().iter().any(|d| d.instance_id.eq_ignore_ascii_case(instance_id)
        && d.allows_wifi_restore() && d.driver_mode == DriverMode::WinUsb)
    {
        return Err(helper_exit::DEVICE_OPEN_FAILED as u8);
    }
    restore_wifi_binding(instance_id, None)
}

#[cfg(windows)]
fn restore_wifi_binding(instance_id: &str, previous_inf: Option<&str>) -> Result<(), u8> {
    match install_compatible_wifi(instance_id, previous_inf) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(code) if code == helper_exit::DEVICE_OPEN_FAILED as u8 => {}
        Err(code) => return Err(code),
    }
    run_pnputil(&["/scan-devices"], helper_exit::DEVICE_RESCAN_FAILED)?;
    if install_compatible_wifi(instance_id, previous_inf)? { Ok(()) } else { Err(helper_exit::WIFI_DRIVER_FAILED as u8) }
}

/// Zadig 창 없이 무창(Silent)으로 지원되는 동글에 WinUSB 드라이버를 원클릭 설치한다.
/// 실패 시 [`helper_exit`] 규약의 종료 코드를 반환해 UI가 현재 언어로 오류 문구를 표시한다.
#[cfg(windows)]
pub fn install_winusb(entry: &DongleEntry) -> Result<(), u32> {
    if !entry.is_bindable() {
        return Err(helper_exit::DRIVER_INSTALL_FAILED);
    }
    let id = quoted_instance_id(&entry.instance_id)?;
    let exe = std::env::current_exe().map_err(|_| helper_exit::DRIVER_INSTALL_FAILED)?;
    run_elevated_helper(&exe, &format!("--install-winusb {id}"))
}

/// WinUSB로 바뀐 동글(지원 또는 예정 칩셋)을 호환 Windows Wi-Fi 드라이버로 원클릭 복귀시킨다.
#[cfg(windows)]
pub fn restore_standard_driver(entry: &DongleEntry) -> Result<(), u32> {
    if !entry.allows_wifi_restore() {
        return Err(helper_exit::DEVICE_REMOVE_FAILED);
    }
    match entry.driver_mode {
        DriverMode::StandardWifi => return Ok(()),
        DriverMode::WinUsb => {}
        DriverMode::Other(_) => return Err(helper_exit::WIFI_DRIVER_FAILED),
    }
    let id = quoted_instance_id(&entry.instance_id)?;
    let exe = std::env::current_exe().map_err(|_| helper_exit::DEVICE_REMOVE_FAILED)?;
    run_elevated_helper(&exe, &format!("--restore-wifi {id}"))
}

/// 전환 후 Windows 재열거·드라이버 바인딩 확인 결과.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchOutcome {
    /// 새 상태를 확인했다 (WinUSB는 인터페이스 claim까지 확인).
    Confirmed,
    /// 헬퍼는 성공했지만 제한 시간 안에 새 상태를 확인하지 못했다.
    Delayed,
}

#[cfg(windows)]
fn wait_for_entry(
    entry: &DongleEntry,
    timeout: std::time::Duration,
    ok: impl Fn(&DongleEntry) -> bool,
) -> (SwitchOutcome, Vec<DongleEntry>) {
    let start = std::time::Instant::now();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let dongles = scan_dongles();
        if dongles.iter().any(|d| d.instance_id.eq_ignore_ascii_case(&entry.instance_id) && ok(d)) {
            return (SwitchOutcome::Confirmed, dongles);
        }
        if start.elapsed() >= timeout {
            return (SwitchOutcome::Delayed, dongles);
        }
    }
}

/// 앱의 [WinDrop 설정] 버튼이 사용하는 WinUSB 전환 절차:
/// UAC 헬퍼(Windows 내장 winusb.inf 바인딩) → 재열거 대기 → WinUSB 인터페이스를 실제로 claim할 수 있는지 확인.
#[cfg(windows)]
pub fn switch_to_winusb(entry: &DongleEntry) -> Result<(SwitchOutcome, Vec<DongleEntry>), u32> {
    if !entry.is_bindable() { return Err(helper_exit::DRIVER_INSTALL_FAILED); }
    if entry.driver_mode == DriverMode::WinUsb {
        match entry_claim(entry) {
            Some(Ok(())) => return Ok((SwitchOutcome::Confirmed, scan_dongles())),
            Some(Err(e)) if claim_busy(&e) => return Err(helper_exit::DEVICE_BUSY),
            _ => {}
        }
    }
    install_winusb(entry)?;
    Ok(wait_for_entry(entry, std::time::Duration::from_secs(10), |d| {
        d.driver_mode == DriverMode::WinUsb && matches!(entry_claim(d), Some(Ok(())))
    }))
}

/// 앱의 [일반 Wi-Fi 복귀] 버튼이 사용하는 복귀 절차.
#[cfg(windows)]
pub fn switch_to_standard_wifi(entry: &DongleEntry) -> Result<(SwitchOutcome, Vec<DongleEntry>), u32> {
    restore_standard_driver(entry)?;
    let (outcome, entries) = wait_for_entry(entry, std::time::Duration::from_secs(10), |d| d.driver_mode == DriverMode::StandardWifi);
    if outcome == SwitchOutcome::Delayed && entries.iter().any(|d| d.instance_id.eq_ignore_ascii_case(&entry.instance_id) && d.driver_mode == DriverMode::WinUsb) {
        return Err(helper_exit::WIFI_DRIVER_FAILED);
    }
    Ok((outcome, entries))
}

/// Eject only the CD interface below the selected USB instance, including devices without a drive letter.
#[cfg(windows)]
pub fn eject_driver_cd(entry: &DongleEntry) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{GUID_DEVINTERFACE_CDROM, IOCTL_STORAGE_EJECT_MEDIA};
    use windows::core::PCWSTR;

    if entry.support != SupportLevel::NeedsModeSwitch || !windrop::chipset_db::is_cdrom_switch_mode(entry.vid, entry.pid) {
        return Err("Selected device is not in driver-CD mode".into());
    }
    let id: Vec<u16> = entry.instance_id.encode_utf16().chain([0]).collect();
    let mut root = 0;
    if unsafe { CM_Locate_DevNodeW(&mut root, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) } != CR_SUCCESS {
        return Err("Selected driver-CD device disappeared".into());
    }
    let mut nodes = vec![root];
    let mut paths = Vec::new();
    while let Some(node) = nodes.pop() {
        let mut id = [0u16; MAX_DEVICE_ID_LEN as usize];
        if unsafe { CM_Get_Device_IDW(node, &mut id, 0) } != CR_SUCCESS {
            return Err("Could not identify the driver-CD device".into());
        }
        let id = PCWSTR(id.as_ptr());
        let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
        let mut size = 0;
        if unsafe { CM_Get_Device_Interface_List_SizeW(&mut size, &GUID_DEVINTERFACE_CDROM, id, flags) } != CR_SUCCESS {
            return Err("Could not enumerate CD interfaces".into());
        }
        let mut buf = vec![0; size as usize];
        if unsafe { CM_Get_Device_Interface_ListW(&GUID_DEVINTERFACE_CDROM, id, &mut buf, flags) } != CR_SUCCESS {
            return Err("Driver-CD interfaces changed during enumeration".into());
        }
        paths.extend(split_multi_sz(&buf));
        let mut child = 0;
        if unsafe { CM_Get_Child(&mut child, node, 0) } == CR_SUCCESS {
            loop {
                nodes.push(child);
                let prev = child;
                if unsafe { CM_Get_Sibling(&mut child, prev, 0) } != CR_SUCCESS { break; }
            }
        }
    }
    let [path] = paths.as_slice() else {
        return Err(format!("Expected one CD interface on the selected dongle, found {}", paths.len()));
    };
    let cd = std::fs::File::open(path).map_err(|e| format!("Could not open the driver CD: {e}"))?;
    let mut returned = 0;
    unsafe { DeviceIoControl(HANDLE(cd.as_raw_handle()), IOCTL_STORAGE_EJECT_MEDIA, None, 0, None, 0, Some(&mut returned), None) }
        .map_err(|e| format!("Driver-CD eject failed: {e}"))
}

pub fn switched_entry<'a>(cd: &DongleEntry, entries: &'a [DongleEntry]) -> Option<&'a DongleEntry> {
    let port = cd.usb_port.as_deref()?;
    if entries.iter().any(|d| d.instance_id.eq_ignore_ascii_case(&cd.instance_id)) { return None; }
    let mut matches = entries.iter().filter(|d| d.support != SupportLevel::NeedsModeSwitch
        && d.usb_port.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(port)));
    let candidate = matches.next()?;
    matches.next().is_none().then_some(candidate)
}

#[cfg(windows)]
pub fn wait_after_mode_switch(cd: &DongleEntry, timeout: std::time::Duration) -> (SwitchOutcome, Vec<DongleEntry>) {
    let start = std::time::Instant::now();
    loop {
        let dongles = scan_dongles();
        if switched_entry(cd, &dongles).is_some() {
            return (SwitchOutcome::Confirmed, dongles);
        }
        if start.elapsed() >= timeout { return (SwitchOutcome::Delayed, dongles); }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

#[cfg(windows)]
fn elevation_error(error: windows::core::HRESULT) -> u32 {
    if error == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() {
        helper_exit::UAC_CANCELLED
    } else {
        // Raw Win32 codes can collide with the UI's localized helper exit codes.
        error.0 as u32
    }
}

#[cfg(windows)]
fn run_elevated_helper(exe: &std::path::Path, params: &str) -> Result<(), u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{Error, PCWSTR, w};

    let file_w: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let params_w: Vec<u16> = params.encode_utf16().chain([0]).collect();
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut sei) }.map_err(|e| elevation_error(e.code()))?;
    if sei.hProcess.is_invalid() {
        return Err(elevation_error(ERROR_INVALID_HANDLE.to_hresult()));
    }
    // Let the elevated helper finish driver installation or rollback even if our wait expires.
    let wait = unsafe { WaitForSingleObject(sei.hProcess, 120_000) };
    let mut exit_code = 0u32;
    let result = match wait {
        WAIT_OBJECT_0 => unsafe { GetExitCodeProcess(sei.hProcess, &mut exit_code) }
            .map_err(|e| elevation_error(e.code())),
        WAIT_TIMEOUT => Err(helper_exit::HELPER_TIMEOUT),
        _ => Err(elevation_error(Error::from_win32().code())),
    };
    unsafe { let _ = CloseHandle(sei.hProcess); }
    result?;
    if exit_code == 0 { Ok(()) } else { Err(exit_code) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn bounded_wait_returns_child_exit_code() {
        let mut child = Command::new(system32_dir().unwrap().join("cmd.exe"))
            .args(["/d", "/c", "exit", "37"]).creation_flags(CREATE_NO_WINDOW).spawn().unwrap();
        assert_eq!(wait_for_child(&mut child, Duration::from_secs(10)).unwrap().code(), Some(37));
    }

    #[cfg(windows)]
    #[test]
    fn bounded_wait_kills_child_on_timeout() {
        let mut child = Command::new(system32_dir().unwrap().join("cmd.exe"))
            .raw_arg(r#"/d /q /c "set /p value= & exit /b 0""#).creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let error = wait_for_child(&mut child, Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        // wait() closes stdin. A surviving child would then exit normally with code zero.
        assert!(!child.wait().unwrap().success());
    }

    #[cfg(windows)]
    #[test]
    fn instance_inherits_generic_winusb_driver_without_installing_it() {
        use windows::Win32::Devices::DeviceAndDriverInstallation::DIOD_INHERIT_CLASSDRVS;
        let set = DeviceSet::new().unwrap();
        build_inbox_winusb_list(set.0).unwrap();
        let dev = set.open_node(r"HTREE\ROOT\0", DIOD_INHERIT_CLASSDRVS).unwrap();
        let driver = find_inbox_winusb_driver(set.0, &dev).unwrap();
        let detail = driver_detail(set.0, Some(&dev), &driver).unwrap();
        let inf = detail.InfFileName;
        let section = detail.SectionName;
        let text = |s: &[u16]| String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap()]);
        assert!(text(&inf).to_ascii_lowercase().ends_with(r"\winusb.inf"));
        assert!(text(&section).eq_ignore_ascii_case("WINUSB"));
    }

    #[test]
    fn rollback_prefers_original_compatible_inf_and_restore_uses_windows_rank() {
        let order = |previous, path, rank, date, version| wifi_driver_order(previous, path, rank, date, version);
        assert!(order(Some("oem17.inf"), r"C:\Windows\INF\OEM17.INF", 5, 1, 1)
            < order(Some("oem17.inf"), "oem117.inf", 0, 9, 9));
        assert!(order(None, "older.inf", 1, 1, 1) < order(None, "newer.inf", 2, 9, 9));
        assert!(order(None, "newer.inf", 1, 9, 1) < order(None, "older.inf", 1, 8, 9));
        assert!(order(None, "v2.inf", 1, 9, 2) < order(None, "v1.inf", 1, 9, 1));
    }

    #[test]
    fn parses_real_pnputil_output_and_skips_bluetooth_and_wired_lan() {
        let sample = "\
Microsoft PnP Utility

Instance ID:                USB\\VID_0BDA&PID_8771\\000000000002
Device Description:         Realtek Bluetooth 5.0 Adapter
Class Name:                 Bluetooth
Class GUID:                 {e0cbf06c-cd8b-4647-bb8a-263b43f0f974}
Driver Name:                oem12.inf

Instance ID:                USB\\VID_0BDA&PID_8153\\00112233
Device Description:         Realtek USB FE Family Controller
Class Name:                 Net
Class GUID:                 {4d36e972-e325-11ce-bfc1-08002be10318}
Driver Name:                rtux64w10.inf

Instance ID:                USB\\VID_18D1&PID_4EE3\\ABC
Device Description:         Remote NDIS Compatible Device
Class Name:                 Net
Class GUID:                 {4d36e972-e325-11ce-bfc1-08002be10318}
Driver Name:                netrndis.inf

Instance ID:                USB\\VID_0BDA&PID_8176\\000000000001
Device Description:         802.11n WLAN Adapter
Class Name:                 USBDevice
Class GUID:                 {88bae032-5a81-49f0-bc3d-a4ff138216d6}
Driver Name:                oem103.inf

Instance ID:                USB\\VID_0BDA&PID_B812\\123456
Device Description:         Realtek 8812BU Wireless LAN 802.11ac USB NIC
Class Name:                 Net
Class GUID:                 {4d36e972-e325-11ce-bfc1-08002be10318}
Driver Name:                oem44.inf
";
        let list = parse_pnputil_devices(sample);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].vid_pid(), "0BDA:B812");
        assert_eq!(list[0].driver_mode, DriverMode::StandardWifi);
        assert_eq!(list[0].support, SupportLevel::Supported5G);

        assert_eq!(list[1].vid_pid(), "0BDA:8176");
        assert_eq!(list[1].driver_mode, DriverMode::Other("USBDevice".into()));
        assert_eq!(list[1].support, SupportLevel::Supported24G);
        assert_eq!(list[1].driver_inf.as_deref(), Some("oem103.inf"));
    }

    #[test]
    fn deduplicates_composite_parent_when_mi_child_exists() {
        let list = build_entries(vec![
            RawUsbDevice {
                instance_id: r"USB\VID_0BDA&PID_B82C\001122".into(),
                desc: "USB Composite Device".into(),
                class_name: "USB".into(),
                class_guid: "{36fc9e60-c465-11cf-8056-444553540000}".into(),
                service: "usbccgp".into(),
                driver_inf: Some("usb.inf".into()),
                driver_provider: Some("Microsoft".into()),
                ..Default::default()
            },
            RawUsbDevice {
                instance_id: r"USB\VID_0BDA&PID_B82C&MI_02\7&1234&0&0002".into(),
                parent_id: Some(r"USB\VID_0BDA&PID_B82C\001122".into()),
                desc: "Realtek 8822BU Wireless LAN 802.11ac USB NIC".into(),
                class_name: "Net".into(),
                class_guid: CLASS_GUID_NET.into(),
                service: "rtwlanu".into(),
                driver_inf: Some("oem55.inf".into()),
                driver_provider: Some("Realtek".into()),
                ..Default::default()
            },
        ]);
        assert_eq!(list.len(), 1);
        assert!(list[0].instance_id.contains("&MI_02"));
        assert_eq!(parse_composite_mi(&list[0].instance_id), Some(2));
    }

    #[test]
    fn bluetooth_child_excludes_its_unlabelled_parent_from_driver_setup() {
        let parent_id = r"USB\VID_0BDA&PID_B82C\combo";
        let standalone_id = r"USB\VID_0BDA&PID_B82C\standalone";
        let devices = build_entries(vec![
            RawUsbDevice { instance_id: parent_id.into(), ..Default::default() },
            RawUsbDevice {
                instance_id: r"USB\VID_0BDA&PID_B82C&MI_00\bt".into(),
                parent_id: Some(parent_id.into()),
                service: "BTHUSB".into(),
                ..Default::default()
            },
            RawUsbDevice { instance_id: standalone_id.into(), ..Default::default() },
        ]);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].instance_id, standalone_id);
        assert_eq!(devices[0].row_action(), Some(RowAction::SetUpWinUsb));
    }

    #[test]
    fn winusb_registry_data_preserves_other_guids_after_the_claim_guid() {
        let vendor = "{11111111-1111-1111-1111-111111111111}";
        let second = "{22222222-2222-2222-2222-222222222222}";
        for (old, expected) in [
            (String::new(), vec![WINDROP_GUID]),
            (format!("{vendor}\0"), vec![WINDROP_GUID, vendor]), // REG_SZ
            (format!("{vendor}\0{}\0{second}\0\0", WINDROP_GUID.to_ascii_lowercase()), vec![WINDROP_GUID, vendor, second]),
        ] {
            let existing = split_multi_sz(&old.encode_utf16().collect::<Vec<_>>());
            let data = winusb_guid_data(&existing);
            let words: Vec<_> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            assert_eq!(split_multi_sz(&words), expected);
            assert!(words.ends_with(&[0, 0]));
            assert_eq!(winusb_guid_data(&split_multi_sz(&words)), data);
        }
    }

    #[test]
    fn inactive_net_node_does_not_confirm_wifi_restore() {
        let devices = build_entries(vec![RawUsbDevice {
            instance_id: r"USB\VID_0BDA&PID_B812\123".into(), class_guid: CLASS_GUID_NET.into(),
            class_name: "Net".into(), net_not_started: true, ..Default::default()
        }]);
        assert!(matches!(devices[0].driver_mode, DriverMode::Other(_)));
    }

    #[test]
    fn failed_install_recovers_changed_class_and_reports_recovery_failures() {
        let failure = Err(helper_exit::DEVICE_RESTART_FAILED as u8);
        let reboot = Err(helper_exit::REBOOT_REQUIRED as u8);
        let mut recovered = false;
        assert_eq!(finish_winusb_install(failure, true, || { recovered = true; Ok(()) }), failure);
        assert!(recovered);
        assert_eq!(finish_winusb_install(failure, true, || Err(helper_exit::WIFI_DRIVER_FAILED as u8)), Err(helper_exit::ROLLBACK_FAILED as u8));
        assert_eq!(finish_winusb_install(failure, true, || reboot), reboot);
        for (result, changed) in [(Ok(()), true), (reboot, true), (failure, false)] {
            assert_eq!(finish_winusb_install(result, changed, || panic!("unexpected rollback")), result);
        }
    }

    #[test]
    fn composite_bt_sibling_is_rejected_and_wlan_interface_kept() {
        const CLASS_GUID_WINUSB: &str = "{88bae032-5a81-49f0-bc3d-a4ff138216d6}";
        const BT: &[&str] = &[r"USB\Class_E0&SubClass_01&Prot_01", r"USB\Class_E0"];
        const WLAN: &[&str] = &[r"USB\Class_FF&SubClass_FF&Prot_FF", r"USB\Class_FF"];
        let dev = |mi: &str, class: &str, guid: &str, service: &str, compat: &[&str]| RawUsbDevice {
            instance_id: format!(r"USB\VID_0BDA&PID_B82C&MI_{mi}\7&1234&0&00{mi}"),
            parent_id: Some(r"USB\VID_0BDA&PID_B82C\combo".into()),
            desc: "802.11ac NIC".into(),
            class_name: class.into(),
            class_guid: guid.into(),
            service: service.into(),
            hardware_ids: vec![format!(r"USB\VID_0BDA&PID_B82C&MI_{mi}")],
            compatible_ids: compat.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        let only_mi02 = |list: Vec<DongleEntry>| {
            assert_eq!(list.len(), 1);
            assert!(list[0].instance_id.contains("&MI_02"));
            list[0].driver_mode.clone()
        };
        assert_eq!(
            only_mi02(build_entries(vec![dev("00", "", "", "", BT), dev("02", "", "", "", WLAN)])),
            DriverMode::Other(String::new())
        );
        let winusb = |mi, ids| dev(mi, "USBDevice", CLASS_GUID_WINUSB, "WINUSB", ids);
        assert!(build_entries(vec![dev("00", "", "", "", WLAN), dev("02", "Net", CLASS_GUID_NET, "rtwlanu", WLAN)]).is_empty());
        assert_eq!(
            only_mi02(build_entries(vec![winusb("00", BT), winusb("02", WLAN)])),
            DriverMode::WinUsb
        );
        let net = dev("02", "Net", CLASS_GUID_NET, "rtwlanu", &[]);
        assert_eq!(
            only_mi02(build_entries(vec![dev("00", "", "", "", &[]), net])),
            DriverMode::StandardWifi
        );

        for class in NON_WLAN_USB_CLASSES {
            assert!(!composite_interface_is_wlan(Some(class), true, true, true));
        }
        assert!(!composite_interface_is_wlan(Some(0xFF), false, false, false));
        assert!(composite_interface_is_wlan(Some(0xFF), false, false, true));
        assert!(
            !composite_interface_is_wlan(Some(0xEF), false, false, false)
                && !composite_interface_is_wlan(None, false, false, true)
        );
        assert!(composite_interface_is_wlan(None, false, true, true));
        let wide: Vec<u16> = "USB\\Class_FF\0USB\\Class_E0\0\0junk".encode_utf16().collect();
        assert_eq!(split_multi_sz(&wide), [r"USB\Class_FF", r"USB\Class_E0"]);
    }

    #[cfg(windows)]
    #[test]
    fn elevated_helper_passes_the_exact_instance_as_one_argument() {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::UI::Shell::CommandLineToArgvW;
        use windows::core::PCWSTR;

        for id in [r"USB\VID_0BDA&PID_B812&MI_00\7&ab+cd&0", r#"USB\VID_0BDA&PID_B812\"A"B#C%"#] {
            let arg = quoted_instance_id(id).unwrap();
            let command: Vec<_> = format!("windrop-ui --install-winusb {arg}").encode_utf16().chain([0]).collect();
            let mut count = 0;
            let argv = unsafe { CommandLineToArgvW(PCWSTR(command.as_ptr()), &mut count) };
            assert!(!argv.is_null());
            let args: Vec<_> = unsafe { std::slice::from_raw_parts(argv, count as usize) }.iter()
                .map(|arg| unsafe { arg.to_string().unwrap() }).collect();
            unsafe { let _ = LocalFree(Some(HLOCAL(argv.cast()))); }
            assert_eq!(args, ["windrop-ui", "--install-winusb", id]);
        }
        for invalid in [r"USB\VID_0BDA&PID_B812\", r"USB\VID_0BDA&PID_B812\*", "USB\\VID_0BDA&PID_B812\\a\0b"] {
            assert_eq!(quoted_instance_id(invalid), Err(helper_exit::INVALID_INSTANCE_ID));
        }
    }

    #[cfg(windows)]
    #[test]
    fn shell_errors_preserve_the_cause_and_the_ui_cancellation_code() {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_INVALID_DATA};
        assert_eq!(elevation_error(ERROR_CANCELLED.to_hresult()), helper_exit::UAC_CANCELLED);
        assert_eq!(elevation_error(ERROR_ACCESS_DENIED.to_hresult()), 0x8007_0005);
        assert_ne!(elevation_error(ERROR_INVALID_DATA.to_hresult()), helper_exit::DRIVER_INSTALL_FAILED);
    }

    #[cfg(windows)]
    #[test]
    fn system_directory_lookup_retries_without_losing_utf16() {
        use std::os::windows::ffi::OsStrExt;
        let path: Vec<_> = format!(r"D:\{}\윈도우", "a".repeat(260)).encode_utf16().collect();
        let resolved = system_directory_path(|buf| {
            if buf.len() <= path.len() { return (path.len() + 1) as u32; }
            buf[..path.len()].copy_from_slice(&path);
            path.len() as u32
        }).unwrap();
        assert!(resolved.as_os_str().encode_wide().eq(path));
        assert!(system_directory_path(|_| 0).is_err());
    }

    #[test]
    fn driver_cd_mode_dongle_is_listed_with_switch_action() {
        let list = build_entries(vec![RawUsbDevice {
            instance_id: r"USB\VID_0BDA&PID_1A2B\5&1234".into(),
            desc: "USB Mass Storage Device".into(),
            class_name: "USB".into(),
            service: "USBSTOR".into(),
            compatible_ids: vec![r"USB\Class_08&SubClass_06&Prot_50".into()],
            ..Default::default()
        }]);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].support, SupportLevel::NeedsModeSwitch);
        assert_eq!(list[0].row_action(), Some(RowAction::SwitchMode));
        assert!(!list[0].is_bindable(), "driver-CD mode must never be bound to WinUSB");
    }

    #[test]
    fn row_actions_follow_support_and_driver_state() {
        let entry = |support, driver_mode| DongleEntry {
            vid: 0x0BDA,
            pid: 0xB812,
            instance_id: r"USB\VID_0BDA&PID_B812\1".into(),
            physical_id: String::new(), usb_port: None,
            friendly_name: String::new(),
            chipset_hint: String::new(),
            driver_mode,
            driver_inf: None,
            driver_provider: None,
            support,
            usb_link: None,
            usb2_bottleneck: false,
        };
        assert_eq!(entry(SupportLevel::Supported5G, DriverMode::StandardWifi).row_action(), Some(RowAction::SetUpWinUsb));
        assert_eq!(entry(SupportLevel::Supported5G, DriverMode::WinUsb).row_action(), Some(RowAction::RestoreWifi));
        assert_eq!(entry(SupportLevel::Planned5G, DriverMode::WinUsb).row_action(), Some(RowAction::RestoreWifi));
        assert_eq!(entry(SupportLevel::Planned5G, DriverMode::StandardWifi).row_action(), None);
        assert_eq!(entry(SupportLevel::Generic, DriverMode::WinUsb).row_action(), None);
    }

    #[test]
    fn retired_id_can_restore_and_confirm_wifi_without_allowing_a_new_binding() {
        let device = |pid, class: &str, service: &str| RawUsbDevice {
            instance_id: format!(r"USB\VID_0E8D&PID_{pid:04X}\dongle"),
            class_name: class.into(),
            service: service.into(),
            ..Default::default()
        };
        let legacy = 0x7925;
        let bound = build_entries(vec![device(legacy, "USBDevice", "WinUSB")]).remove(0);
        assert_eq!(bound.support, SupportLevel::Generic);
        assert_eq!(bound.row_action(), Some(RowAction::RestoreWifi));
        assert!(!bound.is_bindable());

        let restored = build_entries(vec![device(legacy, "Net", "vendor")]).remove(0);
        assert_eq!(restored.instance_id, bound.instance_id);
        assert_eq!(restored.driver_mode, DriverMode::StandardWifi);
        assert_eq!(restored.row_action(), None);
        assert!(!restored.is_bindable());

        let unknown = build_entries(vec![device(0xfffe, "USBDevice", "WinUSB")]).remove(0);
        assert_eq!(unknown.row_action(), None);
        assert!(!unknown.allows_wifi_restore());
        let bt = RawUsbDevice {
            compatible_ids: vec![r"USB\Class_E0&SubClass_01&Prot_01".into()],
            ..device(legacy, "USBDevice", "WinUSB")
        };
        assert!(build_entries(vec![bt]).is_empty());
    }

    #[test]
    fn ambiguous_siblings_are_rejected_without_hiding_another_dongle_of_the_same_model() {
        let combo = r"USB\VID_0BDA&PID_B82C\combo";
        let standalone = r"USB\VID_0BDA&PID_B82C\standalone";
        let child = |mi, marked| RawUsbDevice {
            instance_id: format!(r"USB\VID_0BDA&PID_B82C&MI_{mi}\x"),
            parent_id: Some(combo.into()), service: "WinUSB".into(), desc: "WinUsb Device".into(),
            compatible_ids: vec![r"USB\Class_FF".into()], windrop_guid: marked, ..Default::default()
        };
        let entries = build_entries(vec![child("02", true), child("03", false), RawUsbDevice {
            instance_id: standalone.into(), class_name: "Net".into(), ..Default::default()
        }]);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].physical_id, standalone);
        assert_eq!(build_entries(vec![child("02", true)]).len(), 1);
        let mut orphan = child("02", true);
        orphan.parent_id = None;
        assert!(build_entries(vec![orphan]).is_empty());
    }

    #[test]
    fn helper_rejects_planned_chipset_opt_in() {
        let mut args = vec!["--install-winusb".into(), r"USB\VID_0BDA&PID_C811\1".into()];
        assert_eq!(parse_helper(&args), Some(Ok(HelperRequest::Install(&args[1]))));
        args.push("--allow-planned".into());
        assert_eq!(parse_helper(&args), Some(Err(helper_exit::INVALID_INSTANCE_ID as u8)));
        args[0] = "--restore-wifi".into();
        assert!(parse_helper(&args).unwrap().is_err());
        assert_eq!(parse_usb_instance(r"USB\OTHER\VID_0BDA&PID_C811"), None);
    }

    #[test]
    fn mode_switch_requires_one_wifi_function_on_the_original_port() {
        let mut cd = build_entries(vec![RawUsbDevice { instance_id: r"USB\VID_0BDA&PID_1A2B\disk".into(), ..Default::default() }]).remove(0);
        let mut wifi = build_entries(vec![RawUsbDevice { instance_id: r"USB\VID_0BDA&PID_B812\wifi".into(), ..Default::default() }]).remove(0);
        cd.usb_port = Some("USB(1)".into());
        assert!(switched_entry(&cd, &[wifi.clone()]).is_none());
        wifi.usb_port = Some("USB(2)".into());
        assert!(switched_entry(&cd, &[wifi.clone()]).is_none());
        wifi.usb_port.clone_from(&cd.usb_port);
        assert!(switched_entry(&cd, &[wifi.clone(), cd.clone()]).is_none());
        assert!(switched_entry(&cd, &[wifi.clone(), wifi.clone()]).is_none());
        assert_eq!(switched_entry(&cd, &[wifi]).unwrap().row_action(), Some(RowAction::SetUpWinUsb));
        assert_eq!(parse_composite_mi(r"USB\VID_0BDA&PID_B812\serial&MI_02"), None);
    }

    #[test]
    fn usb_instance_fields_reject_invalid_or_ambiguous_interface_numbers() {
        assert_eq!(parse_usb_instance(r"usb\vid_0bda&pid_b82c&mi_00\unit"), Some((0x0bda, 0xb82c, Some(0))));
        assert_eq!(parse_usb_instance(r"USB\VID_0BDA&PID_B82C\serial&MI_00"), Some((0x0bda, 0xb82c, None)));
        for hardware in [
            "VID_0BDA&PID_B82C&MI_0", "VID_0BDA&PID_B82C&MI_+0", "VID_0BDA&PID_B82C&MI_00&MI_02",
            "VID_+BDA&PID_B82C", "VID_0BDA&PID_B82C&PID_8176",
        ] {
            let id = format!(r"USB\{hardware}\unit");
            assert!(build_entries(vec![RawUsbDevice { instance_id: id, ..Default::default() }]).is_empty());
        }
    }

    #[test]
    fn verified_claim_needs_one_identified_interface() {
        assert_eq!(verified_wlan_interface(&[], None), None);
        assert_eq!(verified_wlan_interface(&[], Some(0)), Some(0));
        assert_eq!(verified_wlan_interface(&[], Some(2)), Some(2));
        assert_eq!(verified_wlan_interface(&[(0, 0xff)], None), Some(0));
        let wlan_bt = [(0, 0xff), (1, 0xe0)];
        assert_eq!(verified_wlan_interface(&wlan_bt, None), Some(0));
        assert_eq!(verified_wlan_interface(&wlan_bt, Some(0)), Some(0));
        assert_eq!(verified_wlan_interface(&wlan_bt, Some(1)), None);
        assert_eq!(verified_wlan_interface(&wlan_bt, Some(2)), None);
        assert_eq!(verified_wlan_interface(&[(0, 0xff), (1, 0xff)], Some(0)), None);
    }

    #[test]
    fn localized_friendly_names_keep_bus_and_class_evidence() {
        let device = |product: &str| RawUsbDevice {
            instance_id: r"USB\VID_ABCD&PID_0123\1".into(),
            class_name: "Net".into(), desc: "무선 어댑터 日本語".into(), bus_desc: product.into(),
            ..Default::default()
        };
        let entries = build_entries(vec![device("802.11ac WLAN adapter")]);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].friendly_name, "무선 어댑터 日本語");
        assert_eq!(entries[0].support, SupportLevel::Generic);
        assert!(build_entries(vec![device("USB GbE Controller")]).is_empty());
        assert!(looks_like_non_wifi_nic("Bluetooth Wireless Adapter"));
        let conflicted = RawUsbDevice {
            compatible_ids: vec![r"USB\Class_FF".into(), r"USB\Class_03&SubClass_01".into()],
            ..device("802.11ac WLAN adapter")
        };
        assert!(build_entries(vec![conflicted]).is_empty());
    }
}
