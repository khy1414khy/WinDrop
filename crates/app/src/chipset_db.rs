//! USB Wi-Fi 칩셋 VID:PID 카탈로그 (`windrop-ui`가 사용).
//!
//! 지원 단계는 WinDrop 드라이버를 기준으로 한다. Linux 드라이버 이름은 칩셋 식별 근거다.
//! 복합 장치에서는 VID:PID를 여러 기능이 공유하므로 호출부에서 WLAN 인터페이스를 확인해야 한다.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ChipsetFamily {
    Rtl8812bu,
    Rtl8188cu,
    Rtl8811cu,
    Rtl8812au,
    Rtl8821au,
    Rtl8832bu,
    Mt7612u,
    Mt7921au,
    OtherKnown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SupportTier {
    Supported5G,
    Supported24G,
    Planned5G,
    Generic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ChipsetInfo {
    pub family: ChipsetFamily,
    pub name: &'static str,
    pub linux_driver: &'static str,
    pub band: &'static str,
    pub wifi_gen: &'static str,
    pub tier: SupportTier,
    pub bringup_note: &'static str,
}

/// USB Wi-Fi 동글이 가상 CD-ROM(드라이버 설치 디스크, "Free Driver") 모드로 떴을 때의 VID:PID.
/// 이 상태에서는 Wi-Fi 인터페이스가 숨겨져 있으므로 표준 SCSI 꺼내기(usb_modeswitch `StandardEject`)로 전환해야 한다.
pub fn is_cdrom_switch_mode(vid: u16, pid: u16) -> bool {
    matches!((vid, pid), (0x0BDA, 0x1A2B) | (0x0E8D, 0x2870))
}

/// 지원 또는 예정 목록에서 제외한 장치의 기존 WinDrop 바인딩을 복원할 때만 사용한다.
pub fn is_legacy_restore_id(vid: u16, pid: u16) -> bool {
    matches!(
        (vid, pid),
        (0x0489, 0xE0C8)
            | (0x04CA, 0x3802)
            | (0x0E8D, 0x0608 | 0x0616 | 0x7902 | 0x7906 | 0x7921 | 0x7922 | 0x7925 | 0xC616 | 0xE616)
            | (0x13D3, 0x3563 | 0x3567)
            | (0x0B05, 0x17AB | 0x180A | 0x1865 | 0x19B2 | 0x19F9)
            | (0x0BDA, 0x8832 | 0x8852 | 0xB811 | 0xB85B)
            | (0x0846, 0x9056)
            | (0x2001, 0x330D | 0x330F | 0x3310 | 0x3325)
            | (0x2357, 0x013F..=0x0141)
            | (0x7392, 0xB711 | 0xC611 | 0xD832)
            | (0x0411, 0x01EE)
            | (0x050D, 0x2102 | 0x2103)
            | (0x0586, 0x341F)
            | (0x07AA, 0x0056)
            | (0x0DF6, 0x0076)
            | (0x0E66, 0x0019)
            | (0x13B1, 0x0043)
    )
}

/// 주요 USB Wi-Fi 벤더 VID 여부 (알려지지 않은 신규 PID도 놓치지 않기 위함).
pub fn is_known_wifi_vendor(vid: u16) -> bool {
    matches!(
        vid,
        0x0BDA // Realtek
            | 0x0E8D // MediaTek
            | 0x148F // Ralink / MediaTek
            | 0x0CF3 // Qualcomm Atheros
            | 0x2357 // TP-Link
            | 0x7392 // Edimax
            | 0x2001 // D-Link
            | 0x0846 // Netgear
            | 0x0B05 // ASUS
            | 0x13B1 // Linksys
            | 0x0411 // Buffalo
            | 0x20F4 // TRENDnet
            | 0x0586 // ZyXEL
            | 0x3574 // COMFAST
            | 0x35BC // MT7921AU 및 RTL8852BU OEM 동글
            | 0x2C4E // Mercusys
            | 0x13D3 // IMC Networks (AzureWave)
            | 0x04CA // Lite-On
            | 0x0489 // Foxconn
    )
}

/// USB VID:PID로 칩셋 계열, Linux 레퍼런스 드라이버, WinDrop 지원 단계를 조회한다.
pub fn lookup(vid: u16, pid: u16) -> Option<ChipsetInfo> {
    // Linux drivers/net/wireless USB tables identify the WLAN function. Keep explicit
    // revisions ahead of the WinUSB transport lists, which also contain older aliases.
    Some(match (vid, pid) {
        // Linux rtw8821cu.c identifies B82B despite the older B-family transport entry.
        id if rtl8821cu_winusb::RTL8821CU_USB_IDS.contains(&id) => ChipsetInfo {
            family: ChipsetFamily::Rtl8811cu,
            name: "RTL8811CU / RTL8821CU 계열",
            linux_driver: "rtw88 / rtw8821cu",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 5 (802.11ac 1x1)",
            tier: SupportTier::Supported5G,
            bringup_note: "rtl8821cu-winusb",
        },
        // rtw88/rtw8821au.c and rtw8812au.c use different radio configurations.
        _ if rtl8812au_winusb::Chip::lookup(vid, pid) == Some(rtl8812au_winusb::Chip::Rtl8821au) => ChipsetInfo {
            family: ChipsetFamily::Rtl8821au,
            name: "RTL8811AU / RTL8821AU",
            linux_driver: "rtw88 / rtw8821au",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 5 (802.11ac 1x1)",
            tier: SupportTier::Supported5G,
            bringup_note: "rtl8812au-winusb",
        },
        _ if rtl8812au_winusb::Chip::lookup(vid, pid) == Some(rtl8812au_winusb::Chip::Rtl8812au) => ChipsetInfo {
            family: ChipsetFamily::Rtl8812au,
            name: "RTL8812AU",
            linux_driver: "rtw88 / rtw8812au",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 5 (802.11ac 2x2)",
            tier: SupportTier::Supported5G,
            bringup_note: "rtl8812au-winusb",
        },
        // rtw89/rtw8852bu.c
        id if rtl8832bu_winusb::RTL8832BU_USB_IDS.contains(&id) => ChipsetInfo {
            family: ChipsetFamily::Rtl8832bu,
            name: "RTL8832BU / RTL8852BU",
            linux_driver: "rtw89 / rtw8852bu",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 6 (802.11ax 2x2)",
            tier: SupportTier::Supported5G,
            bringup_note: "rtl8832bu-winusb",
        },
        (0x0BDA, 0x8832) | (0x2357, 0x013F..=0x0141) => ChipsetInfo {
            family: ChipsetFamily::OtherKnown,
            name: "RTL8832AU / RTL8852AU",
            linux_driver: "rtw89 / rtw8852au",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 6 (802.11ax 2x2)",
            tier: SupportTier::Generic,
            bringup_note: "AU 계열 전용 드라이버 필요",
        },
        // mt76/mt76x2/usb.c; 0E8D:7662 is the WLAN function in the vendor MT76x2U table.
        id if mt7612u_winusb::MT7612U_USB_IDS.contains(&id) => ChipsetInfo {
            family: ChipsetFamily::Mt7612u,
            name: "MT7612U / MT7662U",
            linux_driver: if (vid, pid) == (0x0E8D, 0x7662) {
                "mt7612u (vendor)"
            } else {
                "mt76 / mt76x2u"
            },
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 5 (802.11ac 2x2)",
            tier: SupportTier::Supported5G,
            bringup_note: "mt7612u-winusb. 복합 장치는 WLAN 인터페이스 확인 필요",
        },
        // Linux mt76/mt7921/usb.c: only entries using MT7921_FIRMWARE_WM.
        id if mt7921au_winusb::MT7921AU_USB_IDS.contains(&id) => ChipsetInfo {
            family: ChipsetFamily::Mt7921au,
            name: "MT7921AU",
            linux_driver: "mt76 / mt7921u",
            band: "5 GHz + 2.4 GHz (6 GHz on 6E models)",
            wifi_gen: "Wi-Fi 6 / 6E (802.11ax 2x2)",
            tier: SupportTier::Supported5G,
            bringup_note: "MediaTek Wi-Fi 6 계열 — 복합 장치(BT+WLAN) 인터페이스 확인 필요",
        },
        // Both mt76x0/usb.c and mt76x2/usb.c list the same Edimax ID.
        (0x7392, 0xB711) => ChipsetInfo {
            family: ChipsetFamily::OtherKnown,
            name: "MT76x0U / MT76x2U",
            linux_driver: "mt76 / mt76x0u or mt76x2u",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 5 (802.11ac)",
            tier: SupportTier::Generic,
            bringup_note: "두 드라이버가 같은 ID를 사용함. 칩 리비전 확인 필요",
        },
        // rtw88/rtw8822bu.c and rtw8822cu.c both list this Linksys ID.
        (0x13B1, 0x0043) => ChipsetInfo {
            family: ChipsetFamily::OtherKnown,
            name: "RTL8822BU / RTL8822CU",
            linux_driver: "rtw88 / rtw8822bu or rtw8822cu",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 5 (802.11ac 2x2)",
            tier: SupportTier::Generic,
            bringup_note: "BU/CU 리비전을 VID:PID만으로 구분할 수 없음",
        },
        // rtlwifi/rtl8192cu/sw.c groups these under 8192CU. WinDrop ships the 1T init table.
        (0x0BDA, 0x8178)
        | (0x050D, 0x2102 | 0x2103)
        | (0x0586, 0x341F)
        | (0x07AA, 0x0056)
        | (0x0B05, 0x17AB)
        | (0x0E66, 0x0019)
        | (0x2001, 0x330D) => ChipsetInfo {
            family: ChipsetFamily::OtherKnown,
            name: "RTL8192CU",
            linux_driver: "rtlwifi / rtl8192cu",
            band: "2.4 GHz",
            wifi_gen: "Wi-Fi 4 (802.11n)",
            tier: SupportTier::Generic,
            bringup_note: "2T2R 초기화 및 검증 필요",
        },
        (0x0BDA, 0x8179) | (0x2001, 0x330F | 0x3310) | (0x0DF6, 0x0076) => ChipsetInfo {
            family: ChipsetFamily::OtherKnown,
            name: "RTL8188EU",
            linux_driver: "rtl8xxxu",
            band: "2.4 GHz",
            wifi_gen: "Wi-Fi 4 (802.11n 1x1)",
            tier: SupportTier::Generic,
            bringup_note: "EU 계열 전용 드라이버 필요",
        },
        (0x0411, 0x01EE) => ChipsetInfo {
            family: ChipsetFamily::OtherKnown,
            name: "Ralink RT3070 계열",
            linux_driver: "rt2x00 / rt2800usb",
            band: "2.4 GHz",
            wifi_gen: "Wi-Fi 4 (802.11n)",
            tier: SupportTier::Generic,
            bringup_note: "rt2800usb 장치. WinDrop 드라이버 필요",
        },
        (0x0BDA, 0xB851 | 0xB831) => ChipsetInfo {
            family: ChipsetFamily::OtherKnown,
            name: "RTL8831BU/8851BU",
            linux_driver: "rtw89 / rtw8851bu",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 6 (802.11ax 1x1)",
            tier: SupportTier::Generic,
            bringup_note: "Realtek rtw89 1x1 변형",
        },
        (0x0E8D | 0x148F, 0x7610) => ChipsetInfo {
            family: ChipsetFamily::OtherKnown,
            name: "MT7610U",
            linux_driver: "mt76 / mt76x0u",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 5 (802.11ac 1x1)",
            tier: SupportTier::Generic,
            bringup_note: "mt76x0u 계열",
        },
        id if rtl8812bu_winusb::RTL8822BU_USB_IDS.contains(&id) => ChipsetInfo {
            family: ChipsetFamily::Rtl8812bu,
            name: match id {
                (0x0BDA, 0xB812) => "RTL8812BU",
                (0x0BDA, 0xB82C) => "RTL8822BU",
                _ => "RTL8812BU / RTL8822BU",
            },
            linux_driver: "rtw88 / rtw8822bu",
            band: "5 GHz + 2.4 GHz",
            wifi_gen: "Wi-Fi 5 (802.11ac 2x2)",
            tier: SupportTier::Supported5G,
            bringup_note: "WinDrop 내장 5 GHz 드라이버",
        },
        id if rtl8188cu_winusb::RTL8188CU_USB_IDS.contains(&id) => ChipsetInfo {
            family: ChipsetFamily::Rtl8188cu,
            name: "RTL8188CU 계열",
            linux_driver: "rtlwifi / rtl8192cu",
            band: "2.4 GHz",
            wifi_gen: if matches!(id, (0x0BDA, 0x8177 | 0x817E) | (0x13D3, 0x3359)) {
                "802.11b/g"
            } else {
                "Wi-Fi 4 (802.11n)"
            },
            tier: SupportTier::Supported24G,
            bringup_note: "WinDrop 내장 2.4 GHz 폴백 드라이버",
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_supported_families() {
        assert_eq!(lookup(0x0BDA, 0xB812).unwrap().family, ChipsetFamily::Rtl8812bu);
        assert_eq!(lookup(0x0BDA, 0x8176).unwrap().family, ChipsetFamily::Rtl8188cu);
        assert_eq!(lookup(0x0BDA, 0xC811).unwrap().family, ChipsetFamily::Rtl8811cu);
        assert_eq!(lookup(0x0BDA, 0x8812).unwrap().family, ChipsetFamily::Rtl8812au);
        assert_eq!(lookup(0x0BDA, 0xB832).unwrap().family, ChipsetFamily::Rtl8832bu);
        assert_eq!(lookup(0x0E8D, 0x7612).unwrap().family, ChipsetFamily::Mt7612u);
        assert_eq!(lookup(0x0E8D, 0x7961).unwrap().family, ChipsetFamily::Mt7921au);
    }

    #[test]
    fn distinguishes_adjacent_radio_revisions() {
        use ChipsetFamily::*;
        use SupportTier::*;
        for (vid, pid, family, tier, streams) in [
            (0x0BDA, 0xB82B, Rtl8811cu, Supported5G, "1x1"),
            (0x0BDA, 0xB82C, Rtl8812bu, Supported5G, "2x2"),
            (0x0846, 0x9051, Rtl8812au, Supported5G, "2x2"),
            (0x0846, 0x9052, Rtl8821au, Supported5G, "1x1"),
            (0x0846, 0x9053, Mt7612u, Supported5G, "2x2"),
            (0x2357, 0x011F, Rtl8821au, Supported5G, "1x1"),
            (0x7392, 0xC811, Rtl8811cu, Supported5G, "1x1"),
            (0x35BC, 0x0107, Mt7921au, Supported5G, "2x2"),
            (0x35BC, 0x0108, Rtl8832bu, Supported5G, "2x2"),
        ] {
            let chip = lookup(vid, pid).unwrap();
            assert_eq!((chip.family, chip.tier), (family, tier), "{vid:04X}:{pid:04X}");
            assert!(chip.wifi_gen.contains(streams));
            assert!(!is_legacy_restore_id(vid, pid));
        }
        assert_eq!(lookup(0x0BDA, 0x8177).unwrap().wifi_gen, "802.11b/g");
        assert_eq!(lookup(0x0BDA, 0xB82C).unwrap().name, "RTL8822BU");
        assert_eq!(lookup(0x0E8D, 0x7662).unwrap().linux_driver, "mt7612u (vendor)");
    }

    #[test]
    fn old_bindings_can_be_restored_for_ambiguous_and_corrected_ids() {
        for (vid, pid, driver) in [
            (0x7392, 0xB711, "mt76 / mt76x0u or mt76x2u"),
            (0x13B1, 0x0043, "rtw88 / rtw8822bu or rtw8822cu"),
            (0x2357, 0x0140, "rtw89 / rtw8852au"),
            (0x0411, 0x01EE, "rt2x00 / rt2800usb"),
            (0x050D, 0x2103, "rtlwifi / rtl8192cu"),
            (0x2001, 0x330F, "rtl8xxxu"),
        ] {
            let chip = lookup(vid, pid).unwrap();
            assert_eq!((chip.tier, chip.linux_driver), (SupportTier::Generic, driver));
            assert!(is_legacy_restore_id(vid, pid));
        }
        assert!(!is_legacy_restore_id(0x0BDA, 0x8179));
    }

    #[test]
    fn driver_lists_have_unique_ids_and_preserve_restore_access() {
        let mut ids = std::collections::HashSet::new();
        for &(vid, pid) in rtl8812bu_winusb::RTL8822BU_USB_IDS
            .iter()
            .chain(rtl8188cu_winusb::RTL8188CU_USB_IDS)
        {
            assert!(ids.insert((vid, pid)), "Duplicate transport ID {vid:04X}:{pid:04X}");
            let tier = lookup(vid, pid).unwrap().tier;
            assert_eq!(tier == SupportTier::Generic, is_legacy_restore_id(vid, pid));
        }
    }

    #[test]
    fn vendor_and_driver_cd_ids_do_not_identify_a_wlan_chipset() {
        for (vid, pid) in [(0x35BC, 0xFFFF), (0x0BDA, 0x1A2B), (0x0E8D, 0x2870), (0x7392, 0xC611)] {
            assert!(is_known_wifi_vendor(vid));
            assert_eq!(lookup(vid, pid), None);
        }
        assert!(is_legacy_restore_id(0x7392, 0xC611));
        assert!(!is_legacy_restore_id(0x7392, 0xC610));
        assert_eq!(lookup(0xFFFF, 0x7961), None);
    }

    #[test]
    fn mt7921_usb_table_excludes_bluetooth_and_other_firmware() {
        for (vid, pid) in [
            (0x3574, 0x6211), (0x0846, 0x9060), (0x0846, 0x9065), (0x35BC, 0x0107), (0x0E8D, 0x7961),
        ] {
            assert_eq!(lookup(vid, pid).unwrap().family, ChipsetFamily::Mt7921au);
            assert!(!is_legacy_restore_id(vid, pid));
        }
        assert_eq!(lookup(0x3574, 0x6121).unwrap().family, ChipsetFamily::Rtl8832bu);
        for (vid, pid) in [
            (0x0489, 0xE0C8), (0x04CA, 0x3802), (0x0E8D, 0x0608),
            (0x13D3, 0x3563), (0x13D3, 0x3567), (0x0E8D, 0x7925), (0x0E8D, 0x7902),
            (0x0E8D, 0x7922), (0x0E8D, 0x0616), (0x0E8D, 0xE616), (0x0E8D, 0xC616),
            (0x0E8D, 0x7921), (0x0E8D, 0x7906), (0x0B05, 0x19F9),
        ] {
            assert!(lookup(vid, pid).is_none());
            assert!(is_legacy_restore_id(vid, pid));
        }
        for (vid, pid) in [(0x0E8D, 0x3563), (0x13D3, 0x0608), (0x0489, 0xE0C9), (0x0E8D, 0x2870)] {
            assert!(!is_legacy_restore_id(vid, pid));
        }
    }

    #[test]
    fn detects_driver_cd_switch_mode() {
        assert!(is_cdrom_switch_mode(0x0BDA, 0x1A2B));
        assert!(is_cdrom_switch_mode(0x0E8D, 0x2870));
        assert!(lookup(0x0E8D, 0x2870).is_none(), "MediaTek driver-CD mode is not a Wi-Fi chipset ID");
        assert!(!is_cdrom_switch_mode(0x0BDA, 0xC811));
    }
}
