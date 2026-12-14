use std::path::Path;

use serde::Deserialize;

use crate::error::{DriverError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PwrBase {
    Mac,
    Usb,
    Pcie,
    Sdio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PwrCmdKind {
    Read,
    Write,
    Poll,
    Delay,
    End,
}

/// `struct rtw_pwr_seq_cmd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct PwrCmd {
    pub offset: u16,
    pub cut_mask: u8,
    pub intf_mask: u8,
    pub base: PwrBase,
    pub cmd: PwrCmdKind,
    pub mask: u8,
    pub value: u8,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PwrSubSeq {
    pub name: String,
    pub cmds: Vec<PwrCmd>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Cond {
    pub cut: u8,
    pub pkg: u8,
    pub intf: u8,
    pub rfe: u8,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    #[serde(deserialize_with = "Option::deserialize")]
    pub cond: Option<Cond>,
    pub ops: Vec<[u32; 2]>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Block {
    Plain { ops: Vec<[u32; 2]> },
    Cond { branches: Vec<Branch> },
}

/// 드라이버 측 조건 (`rtw_phy_setup_phy_cond`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrvCond {
    pub cut: u8,
    pub pkg: u8,
    pub intf: u8,
    pub rfe: u8,
}

pub const INTF_USB: u8 = 1 << 1;

impl DrvCond {
    /// USB 인터페이스, 패키지 미지정(15), `cut_version` 0(A-cut) → 15.
    pub fn usb(cut_version: u8, rfe: u8) -> Self {
        Self {
            cut: if cut_version == 0 { 15 } else { cut_version },
            pkg: 15,
            intf: INTF_USB,
            rfe,
        }
    }
}

fn check_positive(c: &Cond, d: &DrvCond) -> bool {
    if c.cut != 0 && c.cut != d.cut {
        return false;
    }
    if c.pkg != 0 && c.pkg != d.pkg {
        return false;
    }
    if c.intf != 0 && c.intf != d.intf {
        return false;
    }
    c.rfe == d.rfe
}

/// 조건 블록을 평가해 실제로 적용할 `(addr, data)` 목록을 만든다.
pub fn resolve(blocks: &[Block], drv: &DrvCond) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for b in blocks {
        match b {
            Block::Plain { ops } => out.extend(ops.iter().map(|o| (o[0], o[1]))),
            Block::Cond { branches } => {
                if let Some(br) = branches
                    .iter()
                    .find(|br| br.cond.as_ref().is_none_or(|c| check_positive(c, drv)))
                {
                    out.extend(br.ops.iter().map(|o| (o[0], o[1])));
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, Deserialize)]
pub struct Rtw8821cTables {
    pub chip: String,
    pub pwr_on_flow: Vec<PwrSubSeq>,
    pub pwr_off_flow: Vec<PwrSubSeq>,
    pub mac: Vec<Block>,
    pub bb: Vec<Block>,
    pub agc: Vec<Block>,
    pub rf_a: Vec<Block>,
    pub agc_btg_type2: Vec<Block>,
}

impl Rtw8821cTables {
    pub fn bundled() -> Result<Self> {
        Self::from_json(include_str!("../rtw8821c_tables.json"))
    }

    pub fn from_json(s: &str) -> Result<Self> {
        let t: Self = serde_json::from_str(s).map_err(|e| DriverError::Tables(e.to_string()))?;
        t.validate()?;
        Ok(t)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.chip != "RTL8821C" {
            return Err(DriverError::Tables(format!("unexpected chip {:?}", self.chip)));
        }
        if self.pwr_on_flow.is_empty() || self.pwr_off_flow.is_empty() {
            return Err(DriverError::Tables("missing power sequence".into()));
        }
        for sub in self.pwr_on_flow.iter().chain(&self.pwr_off_flow) {
            let Some((last, body)) = sub.cmds.split_last() else {
                return Err(DriverError::Tables(format!("empty power sequence {}", sub.name)));
            };
            if last.cmd != PwrCmdKind::End || body.iter().any(|c| c.cmd == PwrCmdKind::End) {
                return Err(DriverError::Tables(format!("invalid END in {}", sub.name)));
            }
        }
        for (name, blocks, max_addr, max_data) in [
            ("mac", &self.mac, 0xFFFF, 0xFF),
            ("bb", &self.bb, 0xFFFC, u32::MAX),
            ("agc", &self.agc, 0xFFFC, u32::MAX),
            ("rf_a", &self.rf_a, 0xFF, crate::regs::RFREG_MASK),
            ("agc_btg_type2", &self.agc_btg_type2, 0xFFFC, u32::MAX),
        ] {
            if blocks.is_empty() {
                return Err(DriverError::Tables(format!("missing {name} table")));
            }
            let check_ops = |ops: &[[u32; 2]]| {
                for &[addr, data] in ops {
                    // 0xFFE is the RF long-delay opcode.
                    if max_addr == 0xFF && matches!(addr, 0xFE | 0xFFE) {
                        continue;
                    }
                    if addr > max_addr || data > max_data {
                        return Err(DriverError::Tables(format!(
                            "{name}: invalid register pair {addr:#x}, {data:#x}"
                        )));
                    }
                }
                Ok(())
            };
            for block in blocks {
                match block {
                    Block::Plain { ops } => check_ops(ops)?,
                    Block::Cond { branches } => {
                        let Some((_, preceding)) = branches.split_last() else {
                            return Err(DriverError::Tables(format!("{name}: no branches")));
                        };
                        if preceding.iter().any(|br| br.cond.is_none()) {
                            return Err(DriverError::Tables(format!("{name}: ELSE must be last")));
                        }
                        for branch in branches {
                            check_ops(&branch.ops)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        Self::from_json(&std::fs::read_to_string(path)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cond_blocks_follow_rtw88_semantics() {
        let json = r#"[
            {"ops": [[1, 10]]},
            {"branches": [
                {"cond": {"cut": 0, "pkg": 0, "intf": 0, "rfe": 3}, "ops": [[2, 20]]},
                {"cond": {"cut": 3, "pkg": 0, "intf": 0, "rfe": 5}, "ops": [[3, 30]]},
                {"cond": null, "ops": [[4, 40]]}
            ]}
        ]"#;
        let blocks: Vec<Block> = serde_json::from_str(json).unwrap();
        assert_eq!(resolve(&blocks, &DrvCond::usb(3, 3)), vec![(1, 10), (2, 20)]);
        assert_eq!(resolve(&blocks, &DrvCond::usb(3, 5)), vec![(1, 10), (3, 30)]);
        assert_eq!(resolve(&blocks, &DrvCond::usb(2, 5)), vec![(1, 10), (4, 40)]);
        assert_eq!(DrvCond::usb(0, 0).cut, 15);
    }

    #[test]
    fn malformed_blocks_cannot_become_unconditional_writes() {
        for block in [
            r#"{"ops":[[1,2]],"branches":[]}"#,
            r#"{"branches":[{"ops":[[1,2]]}]}"#,
            r#"{"ops":[[1]]}"#,
        ] {
            assert!(serde_json::from_str::<Block>(block).is_err());
        }
    }

    #[test]
    fn table_loader_rejects_truncating_writes_unreachable_branches_and_missing_end() {
        use serde_json::{Value, json};
        let asset: Value = serde_json::from_str(include_str!("../rtw8821c_tables.json")).unwrap();
        for (key, bad) in [
            ("mac", json!([{"ops":[[0,256]]}])),
            ("bb", json!([{"ops":[[65536,0]]}])),
            ("agc", json!([])),
            ("rf_a", json!([{"ops":[[256,0]]}])),
            ("agc_btg_type2", json!([])),
            (
                "bb",
                json!([{"branches":[{"cond":null,"ops":[]},{"cond":null,"ops":[]}]}]),
            ),
            ("pwr_on_flow", json!([{"name":"incomplete","cmds":[]}])),
        ] {
            let mut invalid = asset.clone();
            invalid[key] = bad;
            assert!(
                matches!(
                    Rtw8821cTables::from_json(&invalid.to_string()),
                    Err(DriverError::Tables(_))
                ),
                "{key}"
            );
        }
    }

    #[test]
    fn generated_asset_parses() {
        let t = Rtw8821cTables::bundled().unwrap();
        let cond = DrvCond::usb(2, 2);
        assert_eq!(resolve(&t.mac, &cond).len(), 138);
        assert!(resolve(&t.agc, &cond).len() > 100);
        assert!(resolve(&t.rf_a, &cond).len() > 300);
        assert_eq!(t.pwr_on_flow.len(), 2);
    }
}
