//! `windrop` 앱 라이브러리: CLI·GUI 바이너리와 통합 테스트가 공유하는 양방향 AirDrop 파이프라인.

pub mod chipset_db;
pub mod radio;
pub mod pipeline;

use std::fs::{self, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use awdl_core::MacAddr;

fn random_mac() -> MacAddr {
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let b = h.finish().to_le_bytes();
    [(b[0] & 0xfc) | 0x02, b[1], b[2], b[3], b[4], b[5]]
}

/// Use the same local unicast address across CLI and GUI restarts.
pub fn persistent_mac() -> MacAddr {
    std::env::var_os("LOCALAPPDATA")
        .filter(|dir| !dir.is_empty())
        .and_then(|dir| load_or_create_mac(&Path::new(&dir).join("WinDrop")).ok())
        .unwrap_or_else(random_mac)
}

fn load_or_create_mac(dir: &Path) -> io::Result<MacAddr> {
    fs::create_dir_all(dir)?;
    let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(dir.join("device_mac.txt"))?;
    // Serialize first use and repair across concurrently starting CLI and GUI processes.
    file.lock()?;
    if file.metadata()?.len() <= 64 {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if let Some(mac) = std::str::from_utf8(&bytes).ok().and_then(parse_local_mac) {
            return Ok(mac);
        }
    }
    let mac = random_mac();
    file.rewind()?;
    file.set_len(0)?;
    writeln!(file, "{}", pipeline::fmt_mac(&mac))?;
    file.sync_all()?;
    Ok(mac)
}

fn parse_local_mac(text: &str) -> Option<MacAddr> {
    let mut parts = text.trim().split(':');
    let mut mac = [0; 6];
    for octet in &mut mac {
        let part = parts.next()?;
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *octet = u8::from_str_radix(part, 16).ok()?;
    }
    (parts.next().is_none() && mac[0] & 3 == 2).then_some(mac)
}

pub fn default_computer_name() -> String {
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "WinDrop".into())
}

/// 사용자 지정 PC 표시 이름을 정리한다 (제어문자 제거, 양끝 공백 제거, 최대 40자).
pub fn sanitize_device_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(40)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// 사용자별 설정 폴더 `%LOCALAPPDATA%\WinDrop` (기기 이름, GUI 언어 등).
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(&dir).join("WinDrop"))
}

fn load_device_name_in(dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(dir.join("device_name.txt")).ok()?;
    sanitize_device_name(&raw)
}

fn save_device_name_in(dir: &Path, raw: &str) -> io::Result<String> {
    let name = sanitize_device_name(raw)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Empty device name"))?;
    fs::create_dir_all(dir)?;
    fs::write(dir.join("device_name.txt"), format!("{name}\n"))?;
    Ok(name)
}

/// 저장된 사용자 지정 PC 이름이 있으면 불러오고, 없으면 Windows 컴퓨터 이름을 돌려준다.
pub fn preferred_computer_name() -> String {
    config_dir()
        .and_then(|dir| load_device_name_in(&dir))
        .unwrap_or_else(default_computer_name)
}

/// 사용자 지정 PC 이름을 `%LOCALAPPDATA%\WinDrop\device_name.txt`에 저장한다.
pub fn save_device_name(raw: &str) -> io::Result<String> {
    let dir = config_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA not set"))?;
    save_device_name_in(&dir, raw)
}

pub fn find_default_asset(rel: &str) -> Option<PathBuf> {
    let local = PathBuf::from(rel);
    if local.exists() {
        return Some(local);
    }
    std::env::current_exe().ok()?.parent()?.ancestors().take(3)
        .map(|dir| dir.join(rel))
        .find(|path| path.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_starts_and_repairs_share_a_valid_mac() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device_mac.txt");
        for invalid in [None, Some("01:23:45:67:89:ab"), Some("02:+1:zz"), Some("00:00:00:00:00:00")] {
            if let Some(value) = invalid {
                fs::write(&path, value).unwrap();
            }
            let mac = std::thread::scope(|scope| {
                let other = scope.spawn(|| load_or_create_mac(dir.path()).unwrap());
                let mac = load_or_create_mac(dir.path()).unwrap();
                assert_eq!(other.join().unwrap(), mac);
                mac
            });
            assert_eq!(mac[0] & 3, 2);
            assert_eq!(fs::read_to_string(&path).unwrap().trim(), pipeline::fmt_mac(&mac));
        }
    }

    #[test]
    fn device_name_sanitizes_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(sanitize_device_name("   \r\n\t  "), None);
        assert_eq!(sanitize_device_name("  내 윈도우\nPC  ").as_deref(), Some("내 윈도우PC"));
        assert_eq!(sanitize_device_name(&"가".repeat(60)).unwrap().chars().count(), 40);

        let saved = save_device_name_in(dir.path(), "  홍길동 PC  ").unwrap();
        assert_eq!(saved, "홍길동 PC");
        assert_eq!(load_device_name_in(dir.path()).as_deref(), Some("홍길동 PC"));
    }
}
