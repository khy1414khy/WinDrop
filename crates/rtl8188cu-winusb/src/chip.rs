//! `REG_SYS_CFG (0xF0)` 기반 칩 리비전 판별.

use crate::regs::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipType {
    /// RTL8188CU: 1T1R
    Rtl88C,
    /// RTL8192CU: 2T2R
    Rtl92C,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipVendor {
    Tsmc,
    Umc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipCut {
    A,
    B,
    C,
    Other(u8),
}

impl ChipCut {
    fn from_raw(v: u8) -> Self {
        match v {
            0 => ChipCut::A,
            1 => ChipCut::B,
            2 => ChipCut::C,
            n => ChipCut::Other(n),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChipRevision {
    pub chip: ChipType,
    pub vendor: ChipVendor,
    pub test_chip: bool,
    pub cut: ChipCut,
    /// 원본 `REG_SYS_CFG` 값.
    pub raw: u32,
}

impl ChipRevision {
    pub fn from_sys_cfg(raw: u32) -> Self {
        let chip = if raw & SYS_CFG_TYPE_ID != 0 { ChipType::Rtl92C } else { ChipType::Rtl88C };
        let vendor = if raw & SYS_CFG_VENDOR_ID_UMC != 0 { ChipVendor::Umc } else { ChipVendor::Tsmc };
        let test_chip = raw & SYS_CFG_TRP_VAUX_EN != 0;
        let cut = ChipCut::from_raw(((raw & SYS_CFG_CHIP_VER_MASK) >> SYS_CFG_CHIP_VER_SHIFT) as u8);
        Self { chip, vendor, test_chip, cut, raw }
    }

    /// RF 경로 수.
    pub fn rf_paths(&self) -> usize {
        match self.chip {
            ChipType::Rtl88C => 1,
            ChipType::Rtl92C => 2,
        }
    }

    /// 칩 리비전에 맞는 펌웨어 파일명 (linux-firmware `rtlwifi/` 명명 규칙).
    pub fn firmware_name(&self) -> &'static str {
        if self.test_chip {
            return "rtl8192cufw.bin";
        }
        match (self.vendor, self.chip, self.cut) {
            (ChipVendor::Umc, ChipType::Rtl88C, ChipCut::A) => "rtl8192cufw_A.bin",
            (ChipVendor::Umc, _, _) => "rtl8192cufw_B.bin",
            (ChipVendor::Tsmc, _, _) => "rtl8192cufw_TMSC.bin",
        }
    }

    /// 펌웨어 헤더 시그니처 (`signature & 0xFFF0`): `0x88C0` / `0x92C0`.
    pub fn expected_fw_signature(&self) -> u16 {
        match self.chip {
            ChipType::Rtl88C => 0x88C0,
            ChipType::Rtl92C => 0x92C0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtl8188cu_tsmc_b_cut() {
        // TYPE_ID=0, VENDOR=TSMC, CHIP_VER=1(B), TRP_VAUX_EN=0, 하위 클럭 valid 비트들
        let rev = ChipRevision::from_sys_cfg(0x0000_1000 | 0x3F);
        assert_eq!(rev.chip, ChipType::Rtl88C);
        assert_eq!(rev.vendor, ChipVendor::Tsmc);
        assert!(!rev.test_chip);
        assert_eq!(rev.cut, ChipCut::B);
        assert_eq!(rev.rf_paths(), 1);
        assert_eq!(rev.firmware_name(), "rtl8192cufw_TMSC.bin");
        assert_eq!(rev.expected_fw_signature(), 0x88C0);
    }

    #[test]
    fn rtl8192cu_umc_a_cut() {
        let rev = ChipRevision::from_sys_cfg(SYS_CFG_TYPE_ID | SYS_CFG_VENDOR_ID_UMC);
        assert_eq!(rev.chip, ChipType::Rtl92C);
        assert_eq!(rev.vendor, ChipVendor::Umc);
        assert_eq!(rev.cut, ChipCut::A);
        assert_eq!(rev.rf_paths(), 2);
        assert_eq!(rev.firmware_name(), "rtl8192cufw_B.bin");
        assert_eq!(rev.expected_fw_signature(), 0x92C0);
    }

    #[test]
    fn umc_b_cut_and_test_chip() {
        let b = ChipRevision::from_sys_cfg(SYS_CFG_VENDOR_ID_UMC | (1 << 12));
        assert_eq!(b.cut, ChipCut::B);
        assert_eq!(b.firmware_name(), "rtl8192cufw_B.bin");

        let t = ChipRevision::from_sys_cfg(SYS_CFG_TRP_VAUX_EN | SYS_CFG_TYPE_ID);
        assert!(t.test_chip);
        assert_eq!(t.chip, ChipType::Rtl92C);
        assert_eq!(t.firmware_name(), "rtl8192cufw.bin");
    }

    #[test]
    fn selected_bundled_images_pass_revision_checks() {
        use crate::firmware::Firmware;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/firmware");
        for (bits, name) in [
            (SYS_CFG_VENDOR_ID_UMC, "rtl8192cufw_A.bin"),
            (SYS_CFG_VENDOR_ID_UMC | SYS_CFG_TYPE_ID, "rtl8192cufw_B.bin"),
            (SYS_CFG_TYPE_ID, "rtl8192cufw_TMSC.bin"),
            (SYS_CFG_TRP_VAUX_EN, "rtl8192cufw.bin"),
        ] {
            let rev = ChipRevision::from_sys_cfg(bits);
            assert_eq!(rev.firmware_name(), name);
            let fw = Firmware::from_file(dir.join(name)).unwrap();
            fw.check_signature(rev.expected_fw_signature()).unwrap();
        }
    }

    #[test]
    fn unknown_cut_preserved() {
        let rev = ChipRevision::from_sys_cfg(0x7 << 12);
        assert_eq!(rev.cut, ChipCut::Other(7));
        assert_eq!(rev.raw, 0x7000);
    }
}
