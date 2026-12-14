//! 안전한 저장 디렉터리 해석 및 파일명 충돌 처리.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "LPT0", "COM1", "COM2", "COM3", "COM4", "COM5",
    "COM6", "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT1", "LPT2", "LPT3", "LPT4",
    "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// 정리된 파일명의 최대 UTF-16 길이. NTFS 구성요소 한도(255)에서 충돌 접미사 ` (n)`과
/// 예약어 접두사 `_`가 붙을 여유를 남긴다.
const MAX_NAME_UTF16: usize = 200;
/// 확장자로 인정하는 최대 UTF-16 길이. 더 길면 확장자 보존 없이 전체를 자른다.
const MAX_EXT_UTF16: usize = 32;
/// 같은 이름 충돌 시 시도할 최대 접미사 번호.
const MAX_COLLISION_SUFFIX: u32 = 9_999;

/// 표시 순서를 바꿔 확장자를 위장할 수 있는 양방향(bidi) 서식 문자인지 확인한다
/// (예: `invoice\u{202E}gpj.exe`가 탐색기에서 `invoiceexe.jpg`로 보이는 RLO 공격).
pub fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// UTF-16 길이 `max` 이하가 되도록 문자 경계에서 자른다.
fn truncate_utf16(s: &str, max: usize) -> &str {
    let mut used = 0;
    for (i, c) in s.char_indices() {
        used += c.len_utf16();
        if used > max {
            return &s[..i];
        }
    }
    s
}

/// 너무 긴 이름을 확장자를 보존하며 `MAX_NAME_UTF16` 이하로 줄인다.
fn limit_length(name: &str) -> String {
    if name.encode_utf16().count() <= MAX_NAME_UTF16 {
        return name.to_owned();
    }
    let ext = name
        .rfind('.')
        .map(|i| &name[i..])
        .filter(|e| e.len() > 1 && e.encode_utf16().count() <= MAX_EXT_UTF16);
    let ext = ext.unwrap_or("");
    let stem = &name[..name.len() - ext.len()];
    let stem = truncate_utf16(stem, MAX_NAME_UTF16 - ext.encode_utf16().count());
    format!("{}{ext}", stem.trim_end_matches([' ', '.']))
}

/// 송신자가 제공한 파일명을 안전한 단일 파일명으로 정리한다 (경로 탈출 방지).
pub fn sanitize_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || is_bidi_control(c) || "<>:\"|?*".contains(c) { '_' } else { c }
        })
        .collect();
    let cleaned = limit_length(cleaned.trim_matches(|c: char| c == ' ' || c == '.'));
    let cleaned = cleaned.trim_matches(|c: char| c == ' ' || c == '.');
    if cleaned.is_empty() {
        return "file".into();
    }
    let stem = cleaned.split('.').next().unwrap_or("").trim_end_matches(' ');
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        return format!("_{cleaned}");
    }
    cleaned.to_owned()
}

/// 충돌 없는 이름 후보를 반환한다. 경로를 예약하려면 `SaveDir::create_file`을 사용한다.
/// 모든 접미사가 사용 중이면 마지막 후보를 돌려준다(생성 시 `AlreadyExists`로 실패).
pub fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let name = sanitize_file_name(file_name);
    let mut last = dir.join(&name);
    for p in file_candidates(dir, &name) {
        if std::fs::symlink_metadata(&p).is_err() {
            return p;
        }
        last = p;
    }
    last
}

fn file_candidates<'a>(dir: &'a Path, name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = p.extension().and_then(|s| s.to_str());
    std::iter::once_with(move || dir.join(name)).chain((1..=MAX_COLLISION_SUFFIX).map(move |n| match ext {
        Some(e) => dir.join(format!("{stem} ({n}).{e}")),
        None => dir.join(format!("{stem} ({n})")),
    }))
}

/// 수신 파일 저장 위치.
#[derive(Debug, Clone)]
pub struct SaveDir {
    dir: PathBuf,
}

impl SaveDir {
    /// 지정한 디렉터리를 사용(없으면 생성).
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        if dir.as_os_str().is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty save directory"));
        }
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// 기본값: `Downloads\AirDrop`.
    pub fn default_location() -> io::Result<Self> {
        Self::new(downloads_dir()?.join("AirDrop"))
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// 충돌 없는 새 파일을 원자적으로(`create_new`) 생성해 반환한다.
    pub fn create_file(&self, file_name: &str) -> io::Result<(PathBuf, File)> {
        let name = sanitize_file_name(file_name);
        for path in file_candidates(&self.dir, &name) {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => return Ok((path, f)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                // Windows는 기존 디렉터리와 이름이 겹치면 Access Denied를 반환할 수 있다.
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied
                    && std::fs::symlink_metadata(&path).is_ok() => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("too many files named {name:?} in the save directory"),
        ))
    }
}

#[cfg(windows)]
pub(crate) fn known_folder(id: &windows::core::GUID) -> windows::core::Result<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let path = PathBuf::from(OsString::from_wide(p.as_wide()));
        CoTaskMemFree(Some(p.as_ptr().cast()));
        Ok(path)
    }
}

#[cfg(windows)]
fn downloads_dir() -> io::Result<PathBuf> {
    use windows::Win32::UI::Shell::FOLDERID_Downloads;
    known_folder(&FOLDERID_Downloads).or_else(|_| home_downloads())
}

#[cfg(not(windows))]
fn downloads_dir() -> io::Result<PathBuf> {
    home_downloads()
}

fn home_downloads() -> io::Result<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .filter(|p| !p.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|p| !p.is_empty()))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory not found"))?;
    Ok(PathBuf::from(home).join("Downloads"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let root = std::env::temp_dir();
        for n in 0u64.. {
            let dir = root.join(format!("win-ui-{tag}-{}-{n}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return dir,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create temporary directory: {e}"),
            }
        }
        unreachable!()
    }

    #[test]
    fn sanitizes_traversal_and_invalid() {
        assert_eq!(sanitize_file_name("..\\..\\evil.txt"), "evil.txt");
        assert_eq!(sanitize_file_name("a/b/c.png"), "c.png");
        assert_eq!(sanitize_file_name("a:b?.txt"), "a_b_.txt");
        assert_eq!(sanitize_file_name(".."), "file");
        assert_eq!(sanitize_file_name("con.txt"), "_con.txt");
    }

    #[test]
    fn protects_reserved_device_stems_and_preserves_ordinary_names() {
        for device in ["cOnOuT$", "CONIN$.txt", "CoM².bin", "lpt³", "nul .txt"] {
            assert_eq!(sanitize_file_name(device), format!("_{device}"));
        }
        for name in ["NULab.txt", "COM10", "LPT10.한글"] {
            assert_eq!(sanitize_file_name(name), name);
        }
    }

    #[test]
    fn strips_bidi_overrides_and_handles_com0_lpt0() {
        assert_eq!(sanitize_file_name("invoice\u{202E}gpj.exe"), "invoice_gpj.exe");
        assert_eq!(sanitize_file_name("a\u{2066}b\u{200F}.txt"), "a_b_.txt");
        assert_eq!(sanitize_file_name("COM0.txt"), "_COM0.txt");
        assert_eq!(sanitize_file_name("lpt0"), "_lpt0");
        assert_eq!(sanitize_file_name("한글 파일.HEIC"), "한글 파일.HEIC");
    }

    #[test]
    fn limits_long_names_and_keeps_the_extension() {
        let long = format!("{}.jpeg", "가".repeat(400));
        let s = sanitize_file_name(&long);
        assert!(s.encode_utf16().count() <= MAX_NAME_UTF16, "{}", s.len());
        assert!(s.ends_with(".jpeg"));
        // 서로게이트 쌍(이모지)을 중간에서 자르지 않는다
        let emoji = format!("{}.png", "😀".repeat(300));
        let s = sanitize_file_name(&emoji);
        assert!(s.encode_utf16().count() <= MAX_NAME_UTF16);
        assert!(s.ends_with("😀.png"));
        // 확장자처럼 보이지 않는 긴 꼬리는 통째로 자르고, 끝 점/공백을 다시 정리한다
        let tail = format!("a.{}", "b".repeat(300));
        assert_eq!(sanitize_file_name(&tail).encode_utf16().count(), MAX_NAME_UTF16);
        let dotted = format!("{}.{}", "x".repeat(199), "y".repeat(100));
        assert_eq!(sanitize_file_name(&dotted), "x".repeat(199));
    }

    #[test]
    fn long_names_can_be_created_with_collision_suffixes() {
        let d = tmp("long");
        let s = SaveDir::new(&d).unwrap();
        let name = format!("{}.mov", "長".repeat(300));
        let (p0, _) = s.create_file(&name).unwrap();
        let (p1, _) = s.create_file(&name).unwrap();
        assert_ne!(p0, p1);
        assert!(p1.file_name().unwrap().to_str().unwrap().ends_with(" (1).mov"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn collision_candidates_are_bounded() {
        let d = Path::new("x");
        assert_eq!(file_candidates(d, "a.txt").count(), MAX_COLLISION_SUFFIX as usize + 1);
        assert_eq!(file_candidates(d, "a.txt").last().unwrap(), d.join("a (9999).txt"));
    }

    #[test]
    fn collision_renaming() {
        let d = tmp("collide");
        let s = SaveDir::new(&d).unwrap();
        let (p0, _) = s.create_file("a.txt").unwrap();
        let (p1, _) = s.create_file("a.txt").unwrap();
        let (p2, _) = s.create_file("a.txt").unwrap();
        assert_eq!(p0.file_name().unwrap(), "a.txt");
        assert_eq!(p1.file_name().unwrap(), "a (1).txt");
        assert_eq!(p2.file_name().unwrap(), "a (2).txt");
        let (n1, _) = s.create_file("noext").unwrap();
        let (n2, _) = s.create_file("noext").unwrap();
        assert_eq!(n1.file_name().unwrap(), "noext");
        assert_eq!(n2.file_name().unwrap(), "noext (1)");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn concurrent_creates_skip_an_existing_directory() {
        let d = tmp("concurrent");
        std::fs::create_dir(d.join("a.txt")).unwrap();
        let s = SaveDir::new(&d).unwrap();
        let barrier = std::sync::Barrier::new(4);
        let mut created = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4).map(|_| scope.spawn(|| {
                barrier.wait();
                s.create_file("a.txt").unwrap().0
            })).collect();
            threads.into_iter().map(|thread| thread.join().unwrap()).collect::<Vec<_>>()
        });
        created.sort();
        let expected: Vec<_> = (1..=4).map(|i| d.join(format!("a ({i}).txt"))).collect();
        assert_eq!(created, expected);
        assert!(d.join("a.txt").is_dir());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn dangling_link_occupies_a_name() {
        let d = tmp("symlink");
        let target = d.join("missing");
        std::os::unix::fs::symlink(&target, d.join("a.txt")).unwrap();
        let s = SaveDir::new(&d).unwrap();
        assert_eq!(unique_path(&d, "a.txt"), d.join("a (1).txt"));
        assert_eq!(s.create_file("a.txt").unwrap().0, d.join("a (1).txt"));
        assert!(!target.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn invalid_save_directories_return_errors() {
        assert_eq!(SaveDir::new("").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        let d = tmp("missing");
        let s = SaveDir::new(&d).unwrap();
        std::fs::remove_dir(&d).unwrap();
        assert_eq!(s.create_file("a.txt").unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn default_location_ends_with_airdrop() {
        let p = downloads_dir().unwrap().join("AirDrop");
        assert!(p.ends_with("AirDrop"));
    }
}
