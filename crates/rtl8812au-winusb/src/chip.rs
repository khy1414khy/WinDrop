#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Rtl8812au,
    Rtl8821au,
}

impl Chip {
    pub fn lookup(vid: u16, pid: u16) -> Option<Self> {
        match (vid, pid) {
            (0x0bda, 0x0811 | 0x0820 | 0x0821 | 0x0823 | 0x8822 | 0xa811)
            | (0x0411, 0x029b)
            | (0x0846, 0x9052)
            | (0x2001, 0x3314 | 0x3318)
            | (0x2357, 0x011e..=0x0120)
            | (0x7392, 0xa811..=0xa813 | 0xb611) => Some(Self::Rtl8821au),
            (0x0bda, 0x8812 | 0x881a..=0x881c)
            | (0x2357, 0x0101 | 0x0103 | 0x010d..=0x010f | 0x0122)
            | (0x2001, 0x3315 | 0x3316)
            | (0x0b05, 0x17d2)
            | (0x0846, 0x9051)
            | (0x7392, 0xa822)
            | (0x0586, 0x3426)
            | (0x0411, 0x025d)
            | (0x13b1, 0x003f) => Some(Self::Rtl8812au),
            _ => None,
        }
    }
    pub fn firmware(self) -> &'static [u8] {
        match self {
            Self::Rtl8812au => include_bytes!("../../../assets/firmware/rtw8812a_fw.bin"),
            Self::Rtl8821au => include_bytes!("../../../assets/firmware/rtw8821a_fw.bin"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Chip::*;
    use super::*;
    #[test]
    fn every_database_id_is_unique_and_uses_its_own_chip_image() {
        let one = [
            (0x0bda, 0x0811),
            (0x0bda, 0x0820),
            (0x0bda, 0x0821),
            (0x0bda, 0x0823),
            (0x0bda, 0x8822),
            (0x0bda, 0xa811),
            (0x0411, 0x029b),
            (0x0846, 0x9052),
            (0x2001, 0x3314),
            (0x2001, 0x3318),
            (0x2357, 0x011e),
            (0x2357, 0x011f),
            (0x2357, 0x0120),
            (0x7392, 0xa811),
            (0x7392, 0xa812),
            (0x7392, 0xa813),
            (0x7392, 0xb611),
        ];
        let two = [
            (0x0bda, 0x8812),
            (0x0bda, 0x881a),
            (0x0bda, 0x881b),
            (0x0bda, 0x881c),
            (0x2357, 0x0101),
            (0x2357, 0x0103),
            (0x2357, 0x010d),
            (0x2357, 0x010e),
            (0x2357, 0x010f),
            (0x2357, 0x0122),
            (0x2001, 0x3315),
            (0x2001, 0x3316),
            (0x0b05, 0x17d2),
            (0x0846, 0x9051),
            (0x7392, 0xa822),
            (0x0586, 0x3426),
            (0x0411, 0x025d),
            (0x13b1, 0x003f),
        ];
        let mut seen = std::collections::HashSet::new();
        for (chip, ids) in [(Rtl8821au, one.as_slice()), (Rtl8812au, two.as_slice())] {
            for &(v, p) in ids {
                assert!(seen.insert((v, p)));
                assert_eq!(Chip::lookup(v, p), Some(chip));
            }
        }
        assert_eq!(seen.len(), 35);
        for (v, p) in [
            (0x0bda, 0x1a2b),
            (0x2357, 0x011d),
            (0x7392, 0xa814),
            (0x0bda, 0xb812),
            (0x0bda, 0x881d),
        ] {
            assert_eq!(Chip::lookup(v, p), None);
        }
    }
}
