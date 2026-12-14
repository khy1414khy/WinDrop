//! 트레이에서 켜고 끄는 저장형 설정.
//!
//! 언어(`language.txt`)·기기 이름(`device_name.txt`)과 같은 방식으로 `%LOCALAPPDATA%\WinDrop`에
//! 설정마다 한 줄짜리 파일로 저장한다.

use std::io;
use std::path::Path;

/// 실험적 고속 HW Block Ack 설정 파일. `on` 또는 `off` 한 줄이며 기본값은 꺼짐이다.
const HW_BLOCK_ACK_BETA_FILE: &str = "hw_block_ack_beta.txt";

fn parse_switch(s: &str) -> Option<bool> {
    // 메모장이 붙인 UTF-8 BOM은 공백으로 취급되지 않으므로 따로 뗀다.
    let s = s.trim_start_matches('\u{feff}').trim();
    if s.eq_ignore_ascii_case("on") {
        Some(true)
    } else if s.eq_ignore_ascii_case("off") {
        Some(false)
    } else {
        None
    }
}

/// `dir\hw_block_ack_beta.txt`를 읽는다. 파일이 없거나 읽을 수 없거나 값이 잘못되면 꺼짐.
pub fn load_hw_block_ack_beta_in(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(HW_BLOCK_ACK_BETA_FILE)).ok().and_then(|s| parse_switch(&s)).unwrap_or(false)
}

pub fn save_hw_block_ack_beta_in(dir: &Path, on: bool) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(HW_BLOCK_ACK_BETA_FILE), if on { "on\n" } else { "off\n" })
}

/// 저장된 설정 (`%LOCALAPPDATA%\WinDrop\hw_block_ack_beta.txt`, 없으면 꺼짐).
#[cfg(windows)]
pub fn load_hw_block_ack_beta() -> bool {
    windrop::config_dir().is_some_and(|dir| load_hw_block_ack_beta_in(&dir))
}

#[cfg(windows)]
pub fn save_hw_block_ack_beta(on: bool) -> io::Result<()> {
    let dir = windrop::config_dir().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA not set"))?;
    save_hw_block_ack_beta_in(&dir, on)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hw_block_ack_beta_defaults_off_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("WinDrop");
        assert!(!load_hw_block_ack_beta_in(&nested));
        for on in [true, false, true] {
            save_hw_block_ack_beta_in(&nested, on).unwrap();
            assert_eq!(load_hw_block_ack_beta_in(&nested), on);
        }
        let file = nested.join(HW_BLOCK_ACK_BETA_FILE);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "on\n");
        for (text, expected) in [("\u{feff} ON \r\n", true), ("Off", false), ("1", false), ("", false), ("on off", false)] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(load_hw_block_ack_beta_in(&nested), expected, "{text:?}");
        }
    }
}
