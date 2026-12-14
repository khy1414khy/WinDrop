//! Physical radio selection shared by the application binaries.
use crate::chipset_db::{ChipsetFamily, lookup};
use crate::find_default_asset;
use radio_phy::RadioPhy;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhyChoice {
    Auto,
    Hardware(ChipsetFamily),
    Sim,
}

impl PhyChoice {
    pub fn family(self) -> Option<ChipsetFamily> {
        match self {
            Self::Hardware(family) => Some(family),
            Self::Auto | Self::Sim => None,
        }
    }
}

impl std::str::FromStr for PhyChoice {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, String> {
        use ChipsetFamily::*;
        Ok(Self::Hardware(match value {
            "auto" => return Ok(Self::Auto),
            "sim" => return Ok(Self::Sim),
            "rtl8812bu" | "rtl8822bu" => Rtl8812bu,
            "rtl8188cu" => Rtl8188cu,
            "rtl8811cu" | "rtl8821cu" => Rtl8811cu,
            "rtl8812au" => Rtl8812au,
            "rtl8811au" | "rtl8821au" => Rtl8821au,
            "rtl8832bu" | "rtl8852bu" => Rtl8832bu,
            "mt7612u" | "mt7662u" => Mt7612u,
            "mt7921au" => Mt7921au,
            _ => return Err(format!("Unknown --phy value: {value}")),
        }))
    }
}

#[derive(Default)]
pub struct RadioAssets<'a> {
    pub firmware: Option<&'a Path>,
    pub init_table: Option<&'a Path>,
    /// Preserve the explicit RTL8188CU CLI option to omit the init table.
    pub allow_uninitialized: bool,
    pub explicit_8188cu: bool,
    /// Opt in to experimental hardware RX Block Ack on drivers that offer it (MT7921AU, RTL8832BU).
    /// `false` leaves an opt-in the user exported in the environment untouched.
    pub hw_ba_beta: bool,
}

/// The environment variable a driver reads once, when its radio opens, to enable hardware RX Block Ack.
fn hw_ba_opt_in_var(family: ChipsetFamily) -> Option<&'static str> {
    match family {
        ChipsetFamily::Mt7921au => Some("WINDROP_MT7921_HW_BA"),
        ChipsetFamily::Rtl8832bu => Some("WINDROP_RTL8832_HW_BA"),
        _ => None,
    }
}

/// Apply `hw_ba_beta` for the next driver open. Only a variable this process set is ever removed.
fn apply_hw_ba_opt_in(var: &'static str, enable: bool) {
    static SET_BY_APP: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut ours = SET_BY_APP.lock().unwrap_or_else(PoisonError::into_inner);
    if enable {
        if std::env::var_os(var).is_none() {
            set_process_env(var, Some("1"));
            ours.push(var);
        }
    } else if let Some(index) = ours.iter().position(|name| *name == var) {
        ours.swap_remove(index);
        set_process_env(var, None);
    }
}

#[cfg(windows)]
fn set_process_env(var: &str, value: Option<&str>) {
    // SAFETY: On Windows the process environment is guarded by the OS (`SetEnvironmentVariableW`), so
    // `set_var`/`remove_var` are sound in multi-threaded programs. The hazard is specific to other platforms.
    unsafe {
        match value {
            Some(value) => std::env::set_var(var, value),
            None => std::env::remove_var(var),
        }
    }
}

/// The WinUSB drivers that read the opt-in only open on Windows.
#[cfg(not(windows))]
fn set_process_env(_: &str, _: Option<&str>) {}

impl RadioAssets<'_> {
    fn firmware_8822b(&self) -> Result<PathBuf, String> {
        let fw = match self.firmware {
            Some(dir) if dir.is_dir() => dir.join("rtw8822b_fw.bin"),
            Some(file) => file.to_owned(),
            None => find_default_asset("assets/firmware/rtw8822b_fw.bin")
                .ok_or("Missing assets/firmware/rtw8822b_fw.bin")?,
        };
        if !fw.is_file() {
            return Err(format!("Could not find firmware file: {}", fw.display()));
        }
        Ok(fw)
    }

    fn config_8188cu(&self, find: impl Fn(&str) -> Option<PathBuf>) -> Result<rtl8188cu_winusb::PhyConfig, String> {
        use rtl8188cu_winusb::{FirmwareSource, InitTable, PhyConfig};
        let fw = self.firmware.map(Path::to_owned).or_else(|| find("assets/firmware"))
            .ok_or("Missing assets/firmware")?;
        let mut cfg = PhyConfig::new(if fw.is_dir() { FirmwareSource::Dir(fw) } else { FirmwareSource::File(fw) });
        let table = self.init_table.map(Path::to_owned).or_else(|| {
            if self.explicit_8188cu { None } else { find("assets/init_table.json") }
        });
        if let Some(path) = table {
            cfg.init_table = Some(InitTable::from_file(&path).map_err(|e| format!("Could not load {}: {e}", path.display()))?);
        } else if !self.allow_uninitialized {
            return Err("Missing assets/init_table.json".into());
        }
        Ok(cfg)
    }
}

pub struct OpenedRadio {
    pub driver: &'static str,
    pub phy: Box<dyn RadioPhy>,
    pub mac: Option<[u8; 6]>,
}

/// Keep the enumerated USB device and its selected WLAN interface throughout driver initialization.
pub fn open(info: nusb::DeviceInfo, interface: Option<u8>, assets: &RadioAssets<'_>) -> Result<OpenedRadio, String> {
    use ChipsetFamily::*;
    let (vid, pid) = (info.vendor_id(), info.product_id());
    let family = lookup(vid, pid).map(|c| c.family);
    let err = |e: &dyn std::fmt::Display| format!("{vid:04X}:{pid:04X} open failed: {e}");
    if let Some(var) = family.and_then(hw_ba_opt_in_var) {
        apply_hw_ba_opt_in(var, assets.hw_ba_beta);
    }
    let (driver, phy, mac): (_, Box<dyn RadioPhy>, _) = match family {
        Some(Rtl8812bu) => {
            use rtl8812bu_winusb::{PhyConfig, Rtl8812buPhy, Rtw8822bTables, UsbTransport, driver::FirmwareSource};
            let fw = assets.firmware_8822b()?;
            let path = assets.init_table.map(Path::to_owned).or_else(|| find_default_asset("assets/rtw8822b_tables.json"))
                .ok_or("Missing assets/rtw8822b_tables.json")?;
            let tables = Rtw8822bTables::from_file(&path).map_err(|e| err(&e))?;
            let cfg = PhyConfig::new(FirmwareSource::File(fw), tables);
            let phy = UsbTransport::open_info(info, interface).and_then(|io| Rtl8812buPhy::with_transport(io, cfg)).map_err(|e| err(&e))?;
            let mac = phy.mac_addr();
            ("rtl8812bu-winusb", Box::new(phy), Some(mac))
        }
        Some(Rtl8188cu) => {
            use rtl8188cu_winusb::{Rtl8188cuPhy, UsbTransport};
            let cfg = assets.config_8188cu(find_default_asset)?;
            let phy = UsbTransport::open_info(info, interface).and_then(|io| Rtl8188cuPhy::with_transport(io, cfg)).map_err(|e| err(&e))?;
            let mac = phy.mac_addr();
            ("rtl8188cu-winusb", Box::new(phy), mac)
        }
        Some(Rtl8811cu) => {
            use rtl8821cu_winusb::{PhyConfig, Rtl8821cuPhy, UsbTransport};
            let cfg = PhyConfig::bundled().map_err(|e| err(&e))?;
            let phy = UsbTransport::open_info(info, interface).and_then(|io| Rtl8821cuPhy::with_transport(io, cfg)).map_err(|e| err(&e))?;
            let mac = phy.mac_addr();
            ("rtl8821cu-winusb", Box::new(phy), Some(mac))
        }
        Some(Rtl8812au | Rtl8821au) => {
            let phy = rtl8812au_winusb::Rtl8812auPhy::open_info(info, interface, Default::default()).map_err(|e| err(&e))?;
            let mac = phy.mac_addr();
            ("rtl8812au-winusb", Box::new(phy), Some(mac))
        }
        Some(Rtl8832bu) => {
            let phy = rtl8832bu_winusb::Rtl8832buPhy::open_info(info, interface).map_err(|e| err(&e))?;
            let mac = phy.mac_addr();
            ("rtl8832bu-winusb", Box::new(phy), Some(mac))
        }
        Some(Mt7612u) => {
            let phy = mt7612u_winusb::Mt7612uPhy::open_info(info, interface, Default::default()).map_err(|e| err(&e))?;
            let mac = phy.mac_addr();
            ("mt7612u-winusb", Box::new(phy), Some(mac))
        }
        Some(Mt7921au) => {
            let phy = mt7921au_winusb::Mt7921auPhy::open_info(info, interface).map_err(|e| err(&e))?;
            let mac = phy.mac_addr();
            ("mt7921au-winusb", Box::new(phy), Some(mac))
        }
        Some(OtherKnown) | None => return Err(format!("No radio driver for {vid:04X}:{pid:04X}")),
    };
    Ok(OpenedRadio { driver, phy, mac })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtl8188cu_requires_initialization_table_before_opening_hardware() {
        let missing = RadioAssets::default().config_8188cu(|asset| (asset == "assets/firmware").then(|| asset.into()));
        assert_eq!(missing.unwrap_err(), "Missing assets/init_table.json");
    }

    #[test]
    fn hw_ba_opt_in_targets_only_the_drivers_that_offer_hardware_block_ack() {
        use ChipsetFamily::*;
        assert_eq!(hw_ba_opt_in_var(Mt7921au), Some("WINDROP_MT7921_HW_BA"));
        assert_eq!(hw_ba_opt_in_var(Rtl8832bu), Some("WINDROP_RTL8832_HW_BA"));
        for family in [Rtl8812bu, Rtl8188cu, Rtl8811cu, Rtl8812au, Rtl8821au, Mt7612u, OtherKnown] {
            assert_eq!(hw_ba_opt_in_var(family), None, "{family:?}");
        }
        assert!(!RadioAssets::default().hw_ba_beta);
    }

    #[cfg(windows)]
    #[test]
    fn hw_ba_beta_sets_and_clears_only_its_own_opt_in() {
        const OURS: &str = "WINDROP_TEST_HW_BA_SET_BY_APP";
        const USERS: &str = "WINDROP_TEST_HW_BA_SET_BY_USER";
        let present = |var| std::env::var_os(var).is_some();

        apply_hw_ba_opt_in(OURS, false);
        assert!(!present(OURS));
        apply_hw_ba_opt_in(OURS, true);
        apply_hw_ba_opt_in(OURS, true);
        assert!(present(OURS));
        apply_hw_ba_opt_in(OURS, false);
        assert!(!present(OURS));

        // An opt-in exported by the user survives the toggle being off, before and after it was on.
        set_process_env(USERS, Some("1"));
        apply_hw_ba_opt_in(USERS, false);
        assert!(present(USERS));
        apply_hw_ba_opt_in(USERS, true);
        apply_hw_ba_opt_in(USERS, false);
        assert!(present(USERS));
        set_process_env(USERS, None);
    }

    #[test]
    fn explicit_firmware_directory_requires_its_own_image() {
        let dir = tempfile::tempdir().unwrap();
        let assets = RadioAssets { firmware: Some(dir.path()), ..Default::default() };
        let error = assets.firmware_8822b().unwrap_err();
        assert!(error.contains(&dir.path().join("rtw8822b_fw.bin").display().to_string()));
    }
}
