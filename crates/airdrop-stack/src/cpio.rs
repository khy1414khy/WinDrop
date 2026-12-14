//! ODC(`070707`) cpio 스트리밍 추출기.
//!
//! `std::io::Write`로 바이트를 밀어 넣는(push) 방식이라 `flate2::write::GzDecoder`
//! 뒤에 그대로 연결할 수 있다. 보안 가드:
//! - `..` 경로 성분과 절대 경로(`/`, `\` 시작)는 거부
//! - Windows 금지 문자(`: ? * " < > | \`, 제어 문자)는 `_`로 치환, 성분 끝의 `.`/공백 제거,
//!   예약 장치 이름(`CON`, `NUL`, `COM1` ...)은 `_` 접두, 이름은 유니코드 NFC로 정규화
//!   (macOS/iOS의 NFD 한글·악센트 파일명이 자모 분리되거나 `/Ask` 선언과 어긋나지 않도록)
//! - 심볼릭 링크·장치 파일 등 일반 파일/디렉터리 이외의 엔트리 거부
//! - 전체 해제 크기 상한(선언 파일 크기 + 헤더/이름/패딩을 포함한 모든 해제 바이트),
//!   엔트리 수 상한, 파일별 가용 디스크 공간 확인, `TRAILER!!!` 이후 과도한 데이터 거부
//! - 실제 생성 경로를 canonicalize 하여 루트 밖(기존 junction/symlink 경유)을 차단
//! - 목적지 아래 전송별 고유 스테이징 디렉터리에 추출한 뒤, 완료 시 최상위 항목을
//!   덮어쓰기 없이 rename으로 커밋하고 실패/중단 시 스테이징 디렉터리째 제거
//! - (선택) `/Ask`에서 선언된 최상위 이름 이외의 엔트리 거부

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rand_core::RngCore;
use unicode_normalization::UnicodeNormalization;

const ODC_HEADER_LEN: usize = 76;
const NEWC_HEADER_LEN: usize = 110;
const BIN_HEADER_LEN: usize = 26;
const MAGIC_ODC: &[u8; 6] = b"070707";
const MAGIC_NEWC: &[u8; 6] = b"070701";
const MAGIC_CRC: &[u8; 6] = b"070702";
const TRAILER: &str = "TRAILER!!!";
/// `TRAILER!!!` 뒤에 허용하는 블록 패딩 상한.
pub const MAX_TRAILING_BYTES: u64 = 64 * 1024;
const STAGING_PREFIX: &str = ".airdrop-";
const STAGING_SUFFIX: &str = ".partial";

const S_IFMT: u32 = 0o170000;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;
const S_IFLNK: u32 = 0o120000;

#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error("path traversal rejected: {0}")]
    PathTraversal(String),
    #[error("absolute path rejected: {0}")]
    AbsolutePath(String),
    #[error("invalid filename: {0}")]
    InvalidName(String),
    #[error("symlink rejected: {0}")]
    Symlink(String),
    #[error("unsupported entry type {mode:o}: {name}")]
    UnsupportedType { name: String, mode: u32 },
    #[error("invalid cpio header")]
    BadHeader,
    #[error("max transfer size exceeded (limit {limit} bytes)")]
    TooLarge { limit: u64 },
    #[error("max entry count exceeded (limit {limit})")]
    TooManyEntries { limit: usize },
    #[error("insufficient disk space (needed {needed}, available {available})")]
    InsufficientDisk { needed: u64, available: u64 },
    #[error("archive ended without TRAILER")]
    Truncated,
    #[error("excess trailing data after TRAILER (limit {limit} bytes)")]
    TrailingData { limit: u64 },
    #[error("undeclared entry rejected: {0}")]
    Undeclared(String),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

impl ExtractError {
    /// 보안 정책 위반(클라이언트 잘못) 여부.
    pub fn is_policy_violation(&self) -> bool {
        matches!(
            self,
            Self::PathTraversal(_)
                | Self::AbsolutePath(_)
                | Self::InvalidName(_)
                | Self::Symlink(_)
                | Self::UnsupportedType { .. }
                | Self::Undeclared(_)
        )
    }
}

/// 추출 상한 설정.
#[derive(Debug, Clone)]
pub struct ExtractLimits {
    /// 해제된 파일 데이터 총합 상한(gzip bomb 방어 포함).
    pub max_total_bytes: u64,
    /// 파일 데이터 외에 허용하는 해제 바이트(헤더·이름·패딩). 추출기에 들어오는 전체
    /// 해제 바이트는 `max_total_bytes + max_archive_overhead`를 넘을 수 없다.
    pub max_archive_overhead: u64,
    pub max_entries: usize,
    pub max_name_len: usize,
    /// 파일 기록 후에도 남겨둘 최소 디스크 여유 공간.
    pub disk_reserve_bytes: u64,
}

impl ExtractLimits {
    /// 추출기에 기록될 수 있는 전체 해제 바이트 상한.
    pub fn max_stream_bytes(&self) -> u64 {
        self.max_total_bytes.saturating_add(self.max_archive_overhead)
    }
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            max_total_bytes: 8 * 1024 * 1024 * 1024,
            max_archive_overhead: 32 * 1024 * 1024,
            max_entries: 10_000,
            max_name_len: 1024,
            disk_reserve_bytes: 256 * 1024 * 1024,
        }
    }
}

/// 추출 완료 결과.
#[derive(Debug, Clone, Default)]
pub struct ExtractSummary {
    pub files: Vec<PathBuf>,
    pub dirs: Vec<PathBuf>,
    pub total_bytes: u64,
}

/// 가용 디스크 공간 조회 함수 (테스트에서 교체 가능).
pub type DiskSpaceFn = fn(&Path) -> io::Result<u64>;

fn system_available_space(path: &Path) -> io::Result<u64> {
    fs2::available_space(path)
}

/// `/Ask`에서 선언된 파일·디렉터리 경로 항목 (정규화된 경로 성분 보존).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredEntry {
    pub path: Vec<String>,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileId {
    vol_or_dev: u64,
    index_or_ino: u64,
}

struct DeclaredGrant {
    /// 정규화된 단일 성분 일반 파일명 -> (선언 수, 수신 수).
    files: HashMap<String, (usize, usize)>,
    /// 선언된 디렉터리 경로와 해당 디렉터리 또는 자손을 수신했는지 여부.
    dirs: BTreeMap<Vec<String>, bool>,
}

impl DeclaredGrant {
    fn has_dir_at_or_below(&self, path: &[String]) -> bool {
        use std::ops::Bound::{Included, Unbounded};
        self.dirs.range::<[String], _>((Included(path), Unbounded))
            .next().is_some_and(|(declared, _)| declared.starts_with(path))
    }

    fn permits_dir_or_child(&mut self, path: &[String], is_dir: bool) -> bool {
        let depth = if is_dir { path.len() } else { path.len().saturating_sub(1) };
        let mut under_declared_dir = false;
        for n in 1..=depth {
            if let Some(received) = self.dirs.get_mut(&path[..n]) {
                *received = true;
                under_declared_dir = true;
            }
        }
        // 중첩 경로의 상위 디렉터리 헤더는 허용하되 선언 경로 자체의 수신으로 세지 않는다.
        under_declared_dir || (is_dir && self.has_dir_at_or_below(path))
    }
}

enum State {
    Header,
    Name { namesize: usize, name_pad: usize, filesize: u64, data_pad: usize, mode: u32 },
    Data { remaining: u64, pad: usize, file: Option<BufWriter<File>> },
    Done,
    Aborted,
}

pub struct CpioExtractor {
    /// 최종 목적지(canonical).
    dest: PathBuf,
    /// 이번 전송 전용 스테이징 디렉터리(canonical, `dest` 바로 아래). 모든 엔트리는 여기에 추출된다.
    root: PathBuf,
    root_id: FileId,
    limits: ExtractLimits,
    disk_space: DiskSpaceFn,
    allowed_top: Option<HashMap<String, bool>>,
    declared: Option<DeclaredGrant>,
    /// 부모 디렉터리(배정된 상대 경로)별 `원본 성분 → 배정된 Windows 이름` 매핑.
    dir_names: HashMap<PathBuf, DirNames>,
    buf: Vec<u8>,
    state: State,
    /// SVR4 CRC 엔트리의 선언값과 지금까지 읽은 파일 데이터의 합.
    entry_checksum: Option<(u32, u32)>,
    total: u64,
    /// 추출기에 기록된 전체(해제된) 바이트.
    stream_bytes: u64,
    /// `TRAILER!!!` 이후 받은 바이트.
    trailing: u64,
    entries: usize,
    created_files: Vec<PathBuf>,
    created_dirs: Vec<PathBuf>,
    /// 커밋 도중 목적지로 옮긴 파일·디렉터리(고유 ID 포함, 롤백 시 우리 항목만 원자적으로 삭제).
    moved_files: Vec<(PathBuf, FileId)>,
    moved_dirs: Vec<(PathBuf, FileId)>,
    failed: Option<String>,
    committed: bool,
    observed_file_size: Option<Arc<AtomicU64>>,
    trailer_seen: Option<Arc<AtomicBool>>,
}

impl CpioExtractor {
    pub fn new(root: impl AsRef<Path>, limits: ExtractLimits) -> Result<Self, ExtractError> {
        Self::with_disk_space_fn(root, limits, system_available_space)
    }

    pub fn with_disk_space_fn(
        root: impl AsRef<Path>,
        limits: ExtractLimits,
        disk_space: DiskSpaceFn,
    ) -> Result<Self, ExtractError> {
        fs::create_dir_all(root.as_ref())?;
        let dest = fs::canonicalize(root.as_ref())?;
        let available = disk_space(&dest)?;
        if available <= limits.disk_reserve_bytes {
            return Err(ExtractError::InsufficientDisk { needed: limits.disk_reserve_bytes, available });
        }
        let staging = create_staging_dir(&dest)?;
        let root = match fs::canonicalize(&staging) {
            Ok(p) if p.parent() == Some(dest.as_path()) => p,
            _ => {
                let _ = fs::remove_dir(&staging);
                return Err(ExtractError::PathTraversal(staging.display().to_string()));
            }
        };
        let root_id = require_file_id(&root).inspect_err(|_| {
            let _ = fs::remove_dir(&root);
        })?;
        Ok(Self {
            dest,
            root,
            root_id,
            limits,
            disk_space,
            allowed_top: None,
            declared: None,
            dir_names: HashMap::new(),
            buf: Vec::with_capacity(NEWC_HEADER_LEN + 1024),
            state: State::Header,
            entry_checksum: None,
            total: 0,
            stream_bytes: 0,
            trailing: 0,
            entries: 0,
            created_files: Vec::new(),
            created_dirs: Vec::new(),
            moved_files: Vec::new(),
            moved_dirs: Vec::new(),
            failed: None,
            committed: false,
            observed_file_size: None,
            trailer_seen: None,
        })
    }

    /// 단일 파일 전송 시 첫 일반 파일 헤더에서 확인된 실제 파일 크기를 기록할 atomic을 연결한다.
    pub fn set_observed_file_size(&mut self, slot: Arc<AtomicU64>) {
        self.observed_file_size = Some(slot);
    }

    /// `TRAILER!!!` 도달 여부를 알릴 atomic 플래그를 연결한다.
    pub fn set_trailer_seen(&mut self, flag: Arc<AtomicBool>) {
        self.trailer_seen = Some(flag);
    }

    /// 최상위 경로 성분이 `names` 중 하나인 엔트리만 허용한다 (`/Ask` 선언 목록).
    pub fn restrict_top_level<I, S>(&mut self, names: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.restrict_top_entries(names.into_iter().map(|n| (n.into(), true)).collect());
    }

    /// 최상위 경로 성분과 디렉터리 허용 여부(`FileIsDirectory`)를 함께 제한한다.
    /// 이름은 엔트리 이름과 같은 정규화([`normalize_component`])를 거쳐 비교된다.
    pub fn restrict_top_entries(&mut self, entries: HashMap<String, bool>) {
        let mut allowed = HashMap::with_capacity(entries.len());
        for (name, allow_dir) in entries {
            *allowed.entry(normalize_component(&name)).or_insert(false) |= allow_dir;
        }
        self.allowed_top = Some(allowed);
    }

    /// `/Ask`에서 선언된 전체 경로(디렉터리 중첩 경로 포함)와 일반 파일 수량을 엄격하게 제한한다.
    /// 일반 파일의 중복 전송과 누락을 모두 차단한다.
    pub fn restrict_declared_entries(&mut self, entries: Vec<DeclaredEntry>) {
        let mut files: HashMap<String, (usize, usize)> = HashMap::new();
        let mut dirs = BTreeMap::new();
        for entry in entries {
            if entry.path.is_empty() {
                continue;
            }
            if entry.is_dir {
                // 서로 다른 Mac 폴더가 같은 Windows 이름으로 치환되어도 각각의 승인을 요구한다.
                let norm = entry.path.iter().map(|c| c.nfc().collect()).collect();
                dirs.insert(norm, false);
            } else if entry.path.len() == 1 {
                files.entry(normalize_component(&entry.path[0])).and_modify(|(exp, _)| *exp += 1).or_insert((1, 0));
            }
        }
        self.declared = Some(DeclaredGrant { files, dirs });
    }

    /// 이번 전송의 스테이징 디렉터리 경로.
    pub fn staging_dir(&self) -> &Path {
        &self.root
    }

    /// TRAILER까지 정상 수신했는지 확인하고, 스테이징된 항목을 목적지로 커밋한다.
    pub fn finish(mut self) -> Result<ExtractSummary, ExtractError> {
        if let Some(msg) = &self.failed {
            return Err(ExtractError::Io(io::Error::other(msg.clone())));
        }
        if !matches!(self.state, State::Done) {
            self.abort();
            return Err(ExtractError::Truncated);
        }
        if let Some(grant) = &self.declared
            && (grant.files.values().any(|&(expected, received)| received < expected)
                || grant.dirs.values().any(|received| !received))
        {
            self.abort();
            return Err(ExtractError::Truncated);
        }
        match self.commit() {
            Ok(summary) => {
                self.committed = true;
                Ok(summary)
            }
            Err(e) => {
                self.abort();
                Err(e)
            }
        }
    }

    /// 스테이징 디렉터리와 (커밋 도중이었다면) 이번 전송이 공개한 파일·빈 디렉터리만 안전하게 되돌린다.
    /// 이미 공개된 디렉터리에 다른 프로세스가 만든 파일이나 덮어쓴 파일은 절대 지우지 않는다.
    pub fn abort(&mut self) {
        if matches!(self.state, State::Aborted) {
            return;
        }
        self.state = State::Aborted;
        self.created_files.clear();
        self.created_dirs.clear();
        for (path, expected_id) in self.moved_files.drain(..).rev() {
            delete_if_matching_id(&path, expected_id, false);
        }
        let mut dirs: Vec<(PathBuf, FileId)> = std::mem::take(&mut self.moved_dirs);
        dirs.sort_by_key(|(p, _)| std::cmp::Reverse(p.components().count()));
        for (dir, expected_id) in dirs {
            // 같은 핸들에서 ID가 일치하고 비어 있는 디렉터리일 때만 삭제된다(외부 항목 보존).
            delete_if_matching_id(&dir, expected_id, true);
        }
        // 스테이징 디렉터리 자체는 공개 전 전용 공간이며 remove_dir_all은 심볼릭 링크를 따라가지 않는다.
        if file_id_of(&self.root) == Some(self.root_id)
            && let Err(e) = fs::remove_dir_all(&self.root)
            && e.kind() != io::ErrorKind::NotFound
        {
            log::warn!("failed to remove staging dir {}: {e}", self.root.display());
        }
    }

    /// 스테이징 디렉터리의 최상위 항목을 덮어쓰기 없이 목적지로 옮긴다.
    fn commit(&mut self) -> Result<ExtractSummary, ExtractError> {
        if file_id_of(&self.root) != Some(self.root_id) {
            return Err(ExtractError::PathTraversal(self.root.display().to_string()));
        }
        let mut renamed: HashMap<OsString, PathBuf> = HashMap::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_symlink() || !(ty.is_dir() || ty.is_file()) {
                return Err(ExtractError::Symlink(entry.path().display().to_string()));
            }
            let name = entry.file_name();
            let staged_path = entry.path();
            if ty.is_dir() {
                let top_id = require_file_id(&staged_path)?;
                let mut staged_files = Vec::new();
                let mut staged_dirs = Vec::new();
                collect_staged_tree(&staged_path, Path::new(""), &mut staged_files, &mut staged_dirs)?;
                let final_path = move_no_clobber(&staged_path, &self.dest.join(&name), true)?;
                self.moved_dirs.push((final_path.clone(), top_id));
                for (rel_dir, did) in staged_dirs {
                    self.moved_dirs.push((final_path.join(rel_dir), did));
                }
                for (rel_file, fid) in staged_files {
                    self.moved_files.push((final_path.join(rel_file), fid));
                }
                renamed.insert(name, final_path);
            } else {
                let fid = require_file_id(&staged_path)?;
                let final_path = move_no_clobber(&staged_path, &self.dest.join(&name), false)?;
                self.moved_files.push((final_path.clone(), fid));
                renamed.insert(name, final_path);
            }
        }
        fs::remove_dir(&self.root)?;
        let relocate = |p: &PathBuf| -> PathBuf {
            let rel = p.strip_prefix(&self.root).unwrap_or(p);
            let mut comps = rel.components();
            match comps.next().and_then(|c| renamed.get(c.as_os_str())) {
                Some(top) if comps.as_path().as_os_str().is_empty() => top.clone(),
                Some(top) => top.join(comps.as_path()),
                None => self.dest.join(rel),
            }
        };
        let files = self.created_files.iter().map(relocate).collect();
        let dirs = self.created_dirs.iter().map(relocate).collect();
        self.created_files.clear();
        self.created_dirs.clear();
        self.moved_files.clear();
        self.moved_dirs.clear();
        Ok(ExtractSummary { files, dirs, total_bytes: self.total })
    }

    fn process(&mut self, mut input: &[u8]) -> Result<(), ExtractError> {
        let mut pending = std::mem::take(&mut self.buf);
        while !pending.is_empty() {
            let (consumed, field_len) = self.consume(&pending)?;
            pending.drain(..consumed);
            if pending.is_empty() || input.is_empty() {
                break;
            }
            let take = (field_len - pending.len()).min(input.len());
            pending.extend_from_slice(&input[..take]);
            input = &input[take..];
        }
        if pending.is_empty() {
            let (consumed, _) = self.consume(input)?;
            pending.extend_from_slice(&input[consumed..]);
        }
        self.buf = pending;
        Ok(())
    }

    /// 입력에서 소비한 바이트 수와 미완성 헤더·이름·패딩을 채울 길이를 반환한다.
    fn consume(&mut self, input: &[u8]) -> Result<(usize, usize), ExtractError> {
        let mut pos = 0;
        let field_len = loop {
            let avail = &input[pos..];
            match &mut self.state {
                State::Aborted => return Err(ExtractError::Truncated),
                State::Done => {
                    // TRAILER 이후 블록 패딩은 상한까지만 허용하고 버린다
                    self.trailing += avail.len() as u64;
                    if self.trailing > MAX_TRAILING_BYTES {
                        return Err(ExtractError::TrailingData { limit: MAX_TRAILING_BYTES });
                    }
                    if avail.iter().any(|&byte| byte != 0) {
                        return Err(ExtractError::BadHeader);
                    }
                    pos = input.len();
                    break 0;
                }
                State::Header => {
                    let Some(hdr) = parse_header_any(avail)? else {
                        break NEWC_HEADER_LEN;
                    };
                    if hdr.namesize == 0 || hdr.namesize - 1 > self.limits.max_name_len {
                        return Err(ExtractError::InvalidName(format!("이름 길이 {}", hdr.namesize)));
                    }
                    pos += hdr.header_len;
                    self.entry_checksum = hdr.checksum.map(|expected| (expected, 0));
                    self.state = State::Name {
                        namesize: hdr.namesize,
                        name_pad: hdr.name_pad,
                        filesize: hdr.filesize,
                        data_pad: hdr.data_pad,
                        mode: hdr.mode,
                    };
                }
                State::Name { namesize, name_pad, filesize, data_pad, mode } => {
                    let (namesize, name_pad, filesize, data_pad, mode) =
                        (*namesize, *name_pad, *filesize, *data_pad, *mode);
                    let total_name = namesize.checked_add(name_pad).ok_or(ExtractError::BadHeader)?;
                    if avail.len() < total_name {
                        break total_name;
                    }
                    let raw = &avail[..namesize];
                    if raw[namesize - 1] != 0 || raw[..namesize - 1].contains(&0) {
                        return Err(ExtractError::BadHeader);
                    }
                    let name = std::str::from_utf8(&raw[..namesize - 1])
                        .map_err(|_| ExtractError::InvalidName("UTF-8 아님".into()))?;
                    pos += total_name;
                    if name == TRAILER {
                        if filesize != 0 || self.entry_checksum.is_some_and(|(expected, _)| expected != 0) {
                            return Err(ExtractError::BadHeader);
                        }
                        log::info!("cpio TRAILER reached: {} files, {} bytes", self.created_files.len(), self.total);
                        if let Some(flag) = &self.trailer_seen {
                            flag.store(true, Ordering::Release);
                        }
                        self.state = State::Done;
                        continue;
                    }
                    self.state = self.begin_entry(name, filesize, data_pad, mode)?;
                }
                State::Data { remaining, pad, file } => {
                    if *remaining == 0 {
                        if self.entry_checksum.take().is_some_and(|(expected, sum)| expected != sum) {
                            return Err(ExtractError::BadHeader);
                        }
                        if *pad > 0 {
                            if avail.len() < *pad {
                                break *pad;
                            }
                            pos += *pad;
                            *pad = 0;
                        }
                        if let Some(f) = file {
                            f.flush()?;
                        }
                        self.state = State::Header;
                        continue;
                    }
                    if avail.is_empty() {
                        break 0;
                    }
                    let n = (*remaining).min(avail.len() as u64) as usize;
                    if let Some((_, sum)) = &mut self.entry_checksum {
                        *sum = avail[..n].iter().fold(*sum, |acc, &byte| acc.wrapping_add(u32::from(byte)));
                    }
                    if let Some(f) = file {
                        f.write_all(&avail[..n])?;
                    }
                    *remaining -= n as u64;
                    pos += n;
                }
            }
        };
        Ok((pos, field_len))
    }

    fn begin_entry(&mut self, name: &str, filesize: u64, data_pad: usize, mode: u32) -> Result<State, ExtractError> {
        self.entries += 1;
        if self.entries > self.limits.max_entries {
            return Err(ExtractError::TooManyEntries { limit: self.limits.max_entries });
        }
        let kind = mode & S_IFMT;
        match kind {
            S_IFREG | S_IFDIR => {}
            S_IFLNK => return Err(ExtractError::Symlink(name.to_owned())),
            _ => return Err(ExtractError::UnsupportedType { name: name.to_owned(), mode }),
        }
        let mut rel = sanitize_path(name, self.limits.max_name_len)?;
        // iOS 다중 파일 전송 시 최상위에 임시 래퍼 디렉터리(`NSIRD_AirDrop_xxxxxx`)가
        // 포함되는 경우가 있다. 래퍼 성분은 벗겨내어 목적지 폴더에 바로 저장한다.
        // `raw`는 `rel`과 성분 수가 같은 치환 전 이름으로, 디렉터리 이름 충돌 구분에 쓴다.
        let mut raw = raw_components(name);
        if let Some(first) = rel.iter().next().and_then(|s| s.to_str())
            && first.starts_with("NSIRD_AirDrop_")
            && (raw.len() > 1 || kind == S_IFDIR)
            && !self.declared.as_ref().is_some_and(|grant| grant.has_dir_at_or_below(&raw[..1]))
            && !self.allowed_top.as_ref().is_some_and(|allowed| allowed.contains_key(first))
        {
            let rest: PathBuf = rel.components().skip(1).collect();
            if rest.as_os_str().is_empty() && kind == S_IFDIR {
                if filesize != 0 {
                    return Err(ExtractError::BadHeader);
                }
                return Ok(State::Data { remaining: 0, pad: data_pad, file: None });
            }
            rel = rest;
            raw.remove(0);
        }
        // AppleDouble 메타데이터(`._파일명`)는 Windows에서 불필요하므로 안전하게 건너뛴다.
        if kind == S_IFREG
            && rel.file_name().and_then(|s| s.to_str()).is_some_and(|s| s.starts_with("._"))
        {
            return Ok(State::Data { remaining: filesize, pad: data_pad, file: None });
        }
        if let Some(grant) = &mut self.declared {
            if !raw.is_empty() && !grant.permits_dir_or_child(&raw, kind == S_IFDIR) {
                if kind != S_IFREG || raw.len() != 1 {
                    return Err(ExtractError::Undeclared(name.to_owned()));
                }
                let actual_name = normalize_component(&raw[0]);
                let matched_key = if grant.files.get(&actual_name).is_some_and(|&(exp, rec)| rec < exp) {
                    Some(actual_name)
                } else if grant.files.contains_key(&actual_name) {
                    // 이미 선언 수량만큼 수신한 일반 파일의 중복 사본 거부.
                    return Err(ExtractError::Undeclared(name.to_owned()));
                } else {
                    find_media_conversion_match(&grant.files, &actual_name)
                };
                let Some(key) = matched_key else {
                    return Err(ExtractError::Undeclared(name.to_owned()));
                };
                if let Some((_, rec)) = grant.files.get_mut(&key) {
                    *rec += 1;
                }
            }
        } else if let (Some(allowed), Some(Component::Normal(top))) = (&self.allowed_top, rel.components().next()) {
            let top_str = top.to_str();
            let allow_dir = top_str.and_then(|t| allowed.get(t).copied()).or_else(|| {
                // iOS가 `/Ask`에서는 `IMG_1234.HEIC`로 알린 뒤 `/Upload`에서 `IMG_1234.JPG`로 변환해
                // 보내는 경우, 명시된 Apple 미디어 변환 확장자 쌍에 한해 동일한 파일 stem을 허용한다.
                if kind != S_IFREG || rel.components().count() != 1 {
                    return None;
                }
                let actual_path = Path::new(top_str?);
                let stem = actual_path.file_stem()?.to_str()?;
                let actual_ext = actual_path.extension()?.to_str()?.to_ascii_lowercase();
                if stem.is_empty() {
                    return None;
                }
                allowed
                    .iter()
                    .any(|(decl, &is_dir)| {
                        if is_dir {
                            return false;
                        }
                        let decl_path = Path::new(decl);
                        let same_stem = decl_path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .is_some_and(|s| s.eq_ignore_ascii_case(stem));
                        let decl_ext = decl_path
                            .extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s.to_ascii_lowercase());
                        same_stem
                            && matches!(
                                (decl_ext.as_deref(), actual_ext.as_str()),
                                (Some("heic" | "heif" | "png" | "dng"), "jpg" | "jpeg")
                                    | (Some("mov"), "mp4")
                            )
                    })
                    .then_some(false)
            });
            let Some(allow_dir) = allow_dir else {
                return Err(ExtractError::Undeclared(name.to_owned()));
            };
            if !allow_dir && (kind == S_IFDIR || rel.components().count() != 1) {
                return Err(ExtractError::Undeclared(name.to_owned()));
            }
        }

        if kind == S_IFDIR {
            if filesize != 0 {
                return Err(ExtractError::BadHeader);
            }
            if !rel.as_os_str().is_empty() {
                let assigned = self.assign_dirs(&raw)?;
                self.ensure_dirs(&assigned)?;
            }
            return Ok(State::Data { remaining: 0, pad: data_pad, file: None });
        }

        if rel.as_os_str().is_empty() {
            return Err(ExtractError::InvalidName(name.to_owned()));
        }
        let new_total = self.total.saturating_add(filesize);
        if new_total > self.limits.max_total_bytes {
            return Err(ExtractError::TooLarge { limit: self.limits.max_total_bytes });
        }
        self.check_disk_space(filesize)?;
        self.total = new_total;
        if let Some(slot) = &self.observed_file_size
            && filesize > 0
        {
            let _ = slot.compare_exchange(0, filesize, Ordering::Relaxed, Ordering::Relaxed);
        }

        let (Some(file_name), Some((_, raw_parents))) = (rel.file_name(), raw.split_last()) else {
            return Err(ExtractError::InvalidName(name.to_owned()));
        };
        let parent = self.assign_dirs(raw_parents)?;
        if !parent.as_os_str().is_empty() {
            self.ensure_dirs(&parent)?;
        }
        let (path, file) = self.create_unique(&parent.join(file_name))?;
        log::debug!("Extracting cpio entry: {} ({filesize} bytes)", path.display());
        let capacity = filesize.min(128 * 1024) as usize;
        Ok(State::Data { remaining: filesize, pad: data_pad, file: Some(BufWriter::with_capacity(capacity, file)) })
    }

    /// 원본 디렉터리 성분들을 스테이징 기준 상대 경로로 바꾼다. 같은 부모 아래에서 서로 다른
    /// 원본 이름이 같은 Windows 이름으로 치환되면(`A?`·`A*` → `A_`) 두 번째부터 `A_ (2)`,
    /// `A_ (3)` ...을 배정해 별개 폴더가 조용히 합쳐지지 않게 한다. 같은 원본 이름은 항상 같은
    /// 이름을 돌려받으므로 그 폴더의 하위 엔트리에도 일관되게 적용된다.
    fn assign_dirs(&mut self, raw_dirs: &[String]) -> Result<PathBuf, ExtractError> {
        let mut rel = PathBuf::new();
        for raw in raw_dirs {
            let names = self.dir_names.entry(rel.clone()).or_default();
            let seg = match names.by_raw.get(raw) {
                Some(seg) => seg.clone(),
                None => {
                    let base = sanitize_component(raw);
                    let parent = self.root.join(&rel);
                    // Windows는 대소문자를 구분하지 않으므로 소문자로 비교하고, 같은 자리에
                    // 이미 만들어진 파일과도 겹치지 않게 한다.
                    let seg = (1..=1000usize)
                        .map(|n| if n == 1 { base.clone() } else { format!("{base} ({n})") })
                        .find(|c| {
                            !names.used.contains(&c.to_lowercase()) && fs::symlink_metadata(parent.join(c)).is_err()
                        })
                        .ok_or_else(|| ExtractError::InvalidName(raw.clone()))?;
                    names.used.insert(seg.to_lowercase());
                    names.by_raw.insert(raw.clone(), seg.clone());
                    seg
                }
            };
            rel.push(seg);
        }
        Ok(rel)
    }

    /// 루트 아래 디렉터리를 성분 단위로 만들며, 각 단계가 실제 디렉터리(링크 아님)이고
    /// canonical 경로가 루트 아래인지 검증한다.
    fn ensure_dirs(&mut self, rel: &Path) -> Result<(), ExtractError> {
        let mut cur = self.root.clone();
        for comp in rel.components() {
            cur.push(comp);
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(ExtractError::Symlink(cur.display().to_string()));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // 자기 헤더 없이 자동 생성되는 상위 디렉터리도 엔트리 상한과 디스크 여유
                    // 검사를 거친다 (헤더 하나로 디렉터리를 수백 개 만드는 우회 차단).
                    self.check_object_budget()?;
                    self.check_disk_space(0)?;
                    fs::create_dir(&cur)?;
                    self.created_dirs.push(cur.clone());
                }
                Err(e) => return Err(e.into()),
            }
            self.check_within_root(&cur)?;
        }
        Ok(())
    }

    /// 스테이징에 실제로 만든 파일·디렉터리 수가 `max_entries`에 도달했으면 더 만들지 않는다.
    /// 헤더 수(`entries`)와 별도로 실제 생성 객체를 세므로, 명시적 디렉터리 헤더와 자동 생성된
    /// 상위 디렉터리가 이중으로 계산되지 않는다.
    fn check_object_budget(&self) -> Result<(), ExtractError> {
        if self.created_files.len() + self.created_dirs.len() >= self.limits.max_entries {
            return Err(ExtractError::TooManyEntries { limit: self.limits.max_entries });
        }
        Ok(())
    }

    /// `bytes`를 더 기록한 뒤에도 `disk_reserve_bytes`만큼 여유가 남는지 확인한다.
    fn check_disk_space(&self, bytes: u64) -> Result<(), ExtractError> {
        let available = (self.disk_space)(&self.root)?;
        let needed = bytes.saturating_add(self.limits.disk_reserve_bytes);
        if available < needed {
            return Err(ExtractError::InsufficientDisk { needed, available });
        }
        Ok(())
    }

    fn check_within_root(&self, path: &Path) -> Result<(), ExtractError> {
        let canon = fs::canonicalize(path)?;
        if !canon.starts_with(&self.root) {
            return Err(ExtractError::PathTraversal(path.display().to_string()));
        }
        Ok(())
    }

    /// 스테이징 안에 덮어쓰기 없이 새 파일을 만든다. 같은 이름이 있으면 `이름 (n).확장자`.
    fn create_unique(&mut self, rel: &Path) -> Result<(PathBuf, File), ExtractError> {
        self.check_object_budget()?;
        let base = self.root.join(rel);
        for n in 0..1000 {
            let candidate = unique_candidate(&base, n, false);
            match OpenOptions::new().write(true).create_new(true).open(&candidate) {
                Ok(file) => {
                    self.created_files.push(candidate.clone());
                    self.check_within_root(&candidate)?;
                    return Ok((candidate, file));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(ExtractError::InvalidName(rel.display().to_string()))
    }
}

impl Write for CpioExtractor {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Some(msg) = &self.failed {
            return Err(io::Error::other(msg.clone()));
        }
        // gzip 해제기와 파서 사이에서 헤더·이름·패딩을 포함한 모든 해제 바이트를 센다
        self.stream_bytes = self.stream_bytes.saturating_add(data.len() as u64);
        let result = if self.stream_bytes > self.limits.max_stream_bytes() {
            Err(ExtractError::TooLarge { limit: self.limits.max_stream_bytes() })
        } else {
            self.process(data)
        };
        match result {
            Ok(()) => Ok(data.len()),
            Err(e) => {
                let msg = e.to_string();
                self.failed = Some(msg);
                self.abort();
                Err(io::Error::other(e))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if let State::Data { file: Some(f), .. } = &mut self.state {
            f.flush()?;
        }
        Ok(())
    }
}

impl Drop for CpioExtractor {
    fn drop(&mut self) {
        if !self.committed {
            self.abort();
        }
    }
}

/// 선언된 일반 파일 중 Apple 미디어 변환 화이트리스트(`.HEIC`→`.JPG`, `.MOV`→`.MP4`)에
/// 부합하고 아직 수신 수량이 남은 항목 키를 돌려준다.
fn find_media_conversion_match(files: &HashMap<String, (usize, usize)>, actual_name: &str) -> Option<String> {
    let actual_path = Path::new(actual_name);
    let stem = actual_path.file_stem()?.to_str()?;
    let actual_ext = actual_path.extension()?.to_str()?.to_ascii_lowercase();
    if stem.is_empty() {
        return None;
    }
    files
        .iter()
        .find(|(decl, (exp, rec))| {
            if rec >= exp {
                return false;
            }
            let decl_path = Path::new(decl);
            let same_stem = decl_path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(stem));
            let decl_ext = decl_path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase());
            same_stem
                && matches!(
                    (decl_ext.as_deref(), actual_ext.as_str()),
                    (Some("heic" | "heif" | "png" | "dng"), "jpg" | "jpeg") | (Some("mov"), "mp4")
                )
        })
        .map(|(decl, _)| decl.clone())
}

#[cfg(windows)]
mod win_fs {
    use super::FileId;
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const DELETE: u32 = 0x0001_0000;
    const FILE_SHARE_ALL: u32 = 0x0000_0007;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
    const FILE_DISPOSITION_INFO_CLASS: u32 = 4;
    const ERROR_FILE_EXISTS: i32 = 80;
    const ERROR_ALREADY_EXISTS: i32 = 183;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            sec: *const c_void,
            disp: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn GetFileInformationByHandle(handle: *mut c_void, info: *mut [u32; 13]) -> i32;
        fn SetFileInformationByHandle(handle: *mut c_void, class: u32, info: *const c_void, size: u32) -> i32;
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }

    struct HandleGuard(*mut c_void);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn wide_nul(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn handle_info(handle: *mut c_void) -> Option<(FileId, u32)> {
        let mut info = [0u32; 13];
        // SAFETY: `handle` is an open Win32 file/directory HANDLE and `info` matches BY_HANDLE_FILE_INFORMATION (52 bytes).
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return None;
        }
        let attrs = info[0];
        let vol = u64::from(info[7]);
        let idx = (u64::from(info[11]) << 32) | u64::from(info[12]);
        Some((FileId { vol_or_dev: vol, index_or_ino: idx }, attrs))
    }

    pub fn file_id_of(path: &Path) -> Option<FileId> {
        let wide = wide_nul(path);
        // SAFETY: `wide` is NUL-terminated UTF-16; OPEN_REPARSE_POINT prevents symlink traversal.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_ALL,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let _guard = HandleGuard(handle);
        let (id, attrs) = handle_info(handle)?;
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
        Some(id)
    }

    /// 같은 HANDLE에서 FileId·종류를 검증한 직후 `FileDispositionInfo`로 삭제해 TOCTOU 경쟁을 제거한다.
    pub fn delete_if_matching_id(path: &Path, expected: FileId, expect_dir: bool) {
        let wide = wide_nul(path);
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                DELETE | FILE_READ_ATTRIBUTES,
                FILE_SHARE_ALL,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return;
        }
        let _guard = HandleGuard(handle);
        let Some((actual, attrs)) = handle_info(handle) else { return };
        let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
        if actual != expected || attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 || is_dir != expect_dir {
            return;
        }
        let delete_flag: u8 = 1;
        // SAFETY: `FileDispositionInfo` takes a 1-byte BOOLEAN (`DeleteFile`); non-empty dirs fail cleanly with ERROR_DIR_NOT_EMPTY.
        unsafe {
            let _ = SetFileInformationByHandle(
                handle,
                FILE_DISPOSITION_INFO_CLASS,
                (&delete_flag as *const u8).cast::<c_void>(),
                1,
            );
        }
    }

    /// `MoveFileExW(..., 0)`는 `MOVEFILE_REPLACE_EXISTING`이 없으므로 대상이 이미 있으면 덮어쓰지 않고 원자적으로 실패한다.
    pub fn move_no_replace(staged: &Path, candidate: &Path) -> io::Result<()> {
        let src = wide_nul(staged);
        let dst = wide_nul(candidate);
        // SAFETY: both paths are NUL-terminated UTF-16 strings.
        if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), 0) } != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS)) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, err));
        }
        Err(err)
    }
}

/// 심볼릭 링크를 따라가지 않고 대상 파일·디렉터리의 OS 고유 식별자를 읽는다.
fn file_id_of(path: &Path) -> Option<FileId> {
    #[cfg(windows)]
    {
        win_fs::file_id_of(path)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() || !(meta.is_file() || meta.is_dir()) {
            return None;
        }
        Some(FileId { vol_or_dev: meta.dev(), index_or_ino: meta.ino() })
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        None
    }
}

fn require_file_id(path: &Path) -> Result<FileId, ExtractError> {
    file_id_of(path).ok_or_else(|| {
        ExtractError::Io(io::Error::other(format!("unable to read file identifier before commit: {}", path.display())))
    })
}

fn delete_if_matching_id(path: &Path, expected: FileId, is_dir: bool) {
    #[cfg(windows)]
    {
        win_fs::delete_if_matching_id(path, expected, is_dir);
    }
    #[cfg(not(windows))]
    {
        if file_id_of(path) == Some(expected) {
            if is_dir {
                let _ = fs::remove_dir(path);
            } else {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// 커밋 rename 전에 스테이징 디렉터리 안의 모든 파일·하위 디렉터리의 고유 ID와 상대 경로를 수집한다.
fn collect_staged_tree(
    dir: &Path,
    rel_prefix: &Path,
    files: &mut Vec<(PathBuf, FileId)>,
    dirs: &mut Vec<(PathBuf, FileId)>,
) -> Result<(), ExtractError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_symlink() || !(ty.is_dir() || ty.is_file()) {
            return Err(ExtractError::Symlink(entry.path().display().to_string()));
        }
        let rel = rel_prefix.join(entry.file_name());
        let id = require_file_id(&entry.path())?;
        if ty.is_dir() {
            dirs.push((rel.clone(), id));
            collect_staged_tree(&entry.path(), &rel, files, dirs)?;
        } else {
            files.push((rel, id));
        }
    }
    Ok(())
}

/// 목적지 바로 아래에 예측 불가능한 이름의 스테이징 디렉터리를 새로 만든다.
fn create_staging_dir(dest: &Path) -> io::Result<PathBuf> {
    for _ in 0..16 {
        let path = dest.join(format!("{STAGING_PREFIX}{:016x}{STAGING_SUFFIX}", rand_core::OsRng.next_u64()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "스테이징 디렉터리 이름 충돌"))
}

/// 덮어쓰기 없이 이름 후보를 만든다: `이름`, `이름 (1).확장자`, ...
fn unique_candidate(base: &Path, n: usize, is_dir: bool) -> PathBuf {
    if n == 0 {
        return base.to_path_buf();
    }
    let name = base.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = base.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let file_name = match base.extension().filter(|_| !is_dir) {
        Some(ext) => format!("{stem} ({n}).{}", ext.to_string_lossy()),
        None => format!("{name} ({n})"),
    };
    base.with_file_name(file_name)
}

/// 스테이징 항목을 목적지로 원자적으로 옮긴다. 기존 항목은 절대 덮어쓰지 않으며, 이동 실패 시 대상 경로를 건드리지 않는다.
fn move_no_clobber(staged: &Path, base: &Path, is_dir: bool) -> Result<PathBuf, ExtractError> {
    for n in 0..1000 {
        let candidate = unique_candidate(base, n, is_dir);
        #[cfg(windows)]
        {
            match win_fs::move_no_replace(staged, &candidate) {
                Ok(()) => return Ok(candidate),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        #[cfg(not(windows))]
        {
            if is_dir {
                if fs::symlink_metadata(&candidate).is_ok() {
                    continue;
                }
                match fs::rename(staged, &candidate) {
                    Ok(()) => return Ok(candidate),
                    Err(_) if fs::symlink_metadata(&candidate).is_ok() => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            match fs::hard_link(staged, &candidate) {
                Ok(()) => {
                    let _ = fs::remove_file(staged);
                    return Ok(candidate);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
    Err(ExtractError::InvalidName(base.display().to_string()))
}

/// `io::Error`에 감싸진 `ExtractError`를 되찾는다.
pub fn unwrap_io_error(e: io::Error) -> ExtractError {
    if e.get_ref().is_some_and(|inner| inner.is::<ExtractError>()) {
        if let Ok(inner) = e.into_inner().unwrap().downcast::<ExtractError>() {
            return *inner;
        }
        unreachable!()
    }
    ExtractError::Io(e)
}

struct ParsedHeader {
    header_len: usize,
    namesize: usize,
    name_pad: usize,
    filesize: u64,
    data_pad: usize,
    mode: u32,
    checksum: Option<u32>,
}

fn parse_octal(field: &[u8]) -> Result<u64, ExtractError> {
    let s = std::str::from_utf8(field).map_err(|_| ExtractError::BadHeader)?;
    u64::from_str_radix(s, 8).map_err(|_| ExtractError::BadHeader)
}

fn parse_hex(field: &[u8]) -> Result<u64, ExtractError> {
    let s = std::str::from_utf8(field).map_err(|_| ExtractError::BadHeader)?;
    u64::from_str_radix(s, 16).map_err(|_| ExtractError::BadHeader)
}

/// ODC(`070707`), SVR4 newc/crc(`070701`/`070702`), Old Binary(`0x71c7`/`0xc771`) cpio 헤더 자동 판별.
fn parse_header_any(avail: &[u8]) -> Result<Option<ParsedHeader>, ExtractError> {
    if avail.len() < 2 {
        return Ok(None);
    }
    // 1. Old binary cpio (26바이트, 2바이트 정렬)
    if avail[0..2] == [0xc7, 0x71] || avail[0..2] == [0x71, 0xc7] {
        if avail.len() < BIN_HEADER_LEN {
            return Ok(None);
        }
        let le = avail[0..2] == [0xc7, 0x71];
        let u16_at = |off: usize| {
            if le {
                u16::from_le_bytes([avail[off], avail[off + 1]])
            } else {
                u16::from_be_bytes([avail[off], avail[off + 1]])
            }
        };
        let mode = u32::from(u16_at(6));
        let namesize = usize::from(u16_at(20));
        let filesize = (u64::from(u16_at(22)) << 16) | u64::from(u16_at(24));
        return Ok(Some(ParsedHeader {
            header_len: BIN_HEADER_LEN,
            namesize,
            name_pad: namesize & 1,
            filesize,
            data_pad: (filesize & 1) as usize,
            mode,
            checksum: None,
        }));
    }
    if avail.len() < 6 {
        return Ok(None);
    }
    // 2. ODC ASCII (`070707`, 76바이트)
    if &avail[0..6] == MAGIC_ODC {
        if avail.len() < ODC_HEADER_LEN {
            return Ok(None);
        }
        let h = &avail[..ODC_HEADER_LEN];
        let mode = parse_octal(&h[18..24])? as u32;
        let namesize = parse_octal(&h[59..65])? as usize;
        let filesize = parse_octal(&h[65..76])?;
        return Ok(Some(ParsedHeader {
            header_len: ODC_HEADER_LEN,
            namesize,
            name_pad: 0,
            filesize,
            data_pad: 0,
            mode,
            checksum: None,
        }));
    }
    // 3. SVR4 newc / crc (`070701` / `070702`, 110바이트, 4바이트 정렬)
    if &avail[0..6] == MAGIC_NEWC || &avail[0..6] == MAGIC_CRC {
        if avail.len() < NEWC_HEADER_LEN {
            return Ok(None);
        }
        let h = &avail[..NEWC_HEADER_LEN];
        let mode = parse_hex(&h[14..22])? as u32;
        let filesize = parse_hex(&h[54..62])?;
        let namesize = parse_hex(&h[94..102])? as usize;
        let name_pad = (4 - ((NEWC_HEADER_LEN % 4 + namesize % 4) % 4)) % 4;
        let data_pad = ((4 - (filesize % 4)) % 4) as usize;
        return Ok(Some(ParsedHeader {
            header_len: NEWC_HEADER_LEN,
            namesize,
            name_pad,
            filesize,
            data_pad,
            mode,
            checksum: if &h[..6] == MAGIC_CRC { Some(parse_hex(&h[102..110])? as u32) } else { None },
        }));
    }
    let sample = &avail[..avail.len().min(32)];
    let ascii: String = sample
        .iter()
        .map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '.' })
        .collect();
    log::warn!("unknown cpio magic: hex={sample:02X?} ascii={ascii:?}");
    Err(ExtractError::BadHeader)
}

const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6",
    "COM7", "COM8", "COM9", "COM\u{b9}", "COM\u{b2}", "COM\u{b3}", "LPT1", "LPT2", "LPT3", "LPT4",
    "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT\u{b9}", "LPT\u{b2}", "LPT\u{b3}",
];

/// Windows 파일 이름에 쓸 수 없는 문자 (경로 구분자 `/`는 호출 측에서 분리한다).
/// `:`(드라이브 문자·NTFS 대체 데이터 스트림)와 `\`(경로 구분자)도 여기서 무해화된다.
fn is_forbidden_char(ch: char) -> bool {
    ch.is_ascii_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\')
}

/// 이미 NFC인 경로 성분 하나를 Windows에서 안전한 이름으로 바꾼다 (멱등).
fn sanitize_component(comp: &str) -> String {
    let mut s: String = comp.chars().map(|ch| if is_forbidden_char(ch) { '_' } else { ch }).collect();
    // Win32는 성분 끝의 `.`과 공백을 조용히 떼어 버리므로 미리 제거한다
    let kept = s.trim_end_matches(['.', ' ']).len();
    s.truncate(kept);
    if s.is_empty() {
        return "_".into();
    }
    let stem = s.split('.').next().unwrap_or(&s).trim_end().to_ascii_uppercase();
    if RESERVED_NAMES.contains(&stem.as_str()) {
        s.insert(0, '_');
    }
    s
}

/// 경로 성분(최상위 이름) 하나에 [`sanitize_path`]와 동일한 정규화(NFC + 금지 문자 치환)를 적용한다.
pub fn normalize_component(name: &str) -> String {
    sanitize_component(&name.nfc().collect::<String>())
}

/// 한 부모 디렉터리 안에서 배정된 하위 디렉터리 이름.
#[derive(Default)]
struct DirNames {
    /// 원본(NFC, 치환 전) 성분 → 배정된 이름.
    by_raw: HashMap<String, String>,
    /// 이미 배정된 이름 (소문자).
    used: HashSet<String>,
}

/// [`sanitize_path`]와 같은 규칙으로 나눈 치환 전(NFC) 경로 성분. 성분 수는 `sanitize_path` 결과와 같다.
pub(crate) fn raw_components(name: &str) -> Vec<String> {
    let nfc: String = name.nfc().collect();
    nfc.split('/').filter(|c| !matches!(*c, "" | ".")).map(str::to_owned).collect()
}

/// cpio 엔트리 이름을 루트 기준 안전한 상대 경로로 변환한다.
/// `./a/b` 형태의 선행 `.`은 허용하고, 빈 결과는 루트 자신(`.`)을 뜻한다.
///
/// `..` 성분·빈 이름·절대 경로는 거부한다. 그 외 Windows에서 쓸 수 없는 이름(금지 문자,
/// 끝의 `.`/공백, 예약 장치 이름)은 전송을 거부하지 않고 안전한 이름으로 바꾸며, 유니코드는
/// NFC로 정규화한다. `/Ask` 선언 이름과 cpio 엔트리 이름이 모두 이 함수를 거치므로 항상 일치한다.
pub fn sanitize_path(name: &str, max_len: usize) -> Result<PathBuf, ExtractError> {
    if name.is_empty() || name.len() > max_len {
        return Err(ExtractError::InvalidName(name.to_owned()));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(ExtractError::AbsolutePath(name.to_owned()));
    }
    // Windows에서 `\`도 경로 구분자이므로 `..\` 우회는 치환 전에 원천 차단한다
    if name.split(['/', '\\']).any(|c| c == "..") {
        return Err(ExtractError::PathTraversal(name.to_owned()));
    }
    let nfc: String = name.nfc().collect();
    let mut out = PathBuf::new();
    for comp in nfc.split('/') {
        match comp {
            "" | "." => continue,
            ".." => return Err(ExtractError::PathTraversal(name.to_owned())),
            c => out.push(sanitize_component(c)),
        }
    }
    Ok(out)
}

/// ODC cpio 아카이브 작성기 (테스트 및 도구용).
#[derive(Default)]
pub struct CpioWriter {
    out: Vec<u8>,
    ino: u64,
}

impl CpioWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entry(&mut self, name: &str, mode: u32, data: &[u8]) -> &mut Self {
        self.ino += 1;
        let header = format!(
            "070707{:06o}{:06o}{:06o}{:06o}{:06o}{:06o}{:06o}{:011o}{:06o}{:011o}",
            0,
            self.ino,
            mode,
            501,
            20,
            1,
            0,
            0,
            name.len() + 1,
            data.len()
        );
        debug_assert_eq!(header.len(), ODC_HEADER_LEN);
        self.out.extend_from_slice(header.as_bytes());
        self.out.extend_from_slice(name.as_bytes());
        self.out.push(0);
        self.out.extend_from_slice(data);
        self
    }

    pub fn file(&mut self, name: &str, data: &[u8]) -> &mut Self {
        self.entry(name, S_IFREG | 0o644, data)
    }

    pub fn dir(&mut self, name: &str) -> &mut Self {
        self.entry(name, S_IFDIR | 0o755, &[])
    }

    pub fn symlink(&mut self, name: &str, target: &str) -> &mut Self {
        self.entry(name, S_IFLNK | 0o777, target.as_bytes())
    }

    pub fn finish(&mut self) -> Vec<u8> {
        self.ino = 0;
        self.entry(TRAILER, 0, &[]);
        std::mem::take(&mut self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plenty(_: &Path) -> io::Result<u64> {
        Ok(u64::MAX / 2)
    }

    fn tiny_disk(_: &Path) -> io::Result<u64> {
        Ok(1024)
    }

    fn limits() -> ExtractLimits {
        ExtractLimits { disk_reserve_bytes: 0, ..Default::default() }
    }

    #[test]
    fn sanitize_rejects_dangerous_names() {
        for bad in ["", "../x", "a/../../x", "/etc/passwd", "\\x", "a\\..\\b", "..\\x"] {
            assert!(sanitize_path(bad, 1024).is_err(), "{bad:?} 이 허용됨");
        }
        assert!(sanitize_path(&"a".repeat(1025), 1024).is_err());
        assert_eq!(sanitize_path("./a/b.jpg", 1024).unwrap(), Path::new("a").join("b.jpg"));
        assert_eq!(sanitize_path(".", 1024).unwrap(), PathBuf::new());
    }

    /// macOS/iOS에서는 합법이지만 Windows에서 쓸 수 없는 이름은 거부하지 않고 안전하게 바꾼다.
    #[test]
    fn sanitize_rewrites_windows_forbidden_names_instead_of_rejecting() {
        let cases = [
            ("2024:01:02 memo?.txt", "2024_01_02 memo_.txt"),
            ("a<b>c|d\"e*f", "a_b_c_d_e_f"),
            ("x\u{1}y\u{7f}", "x_y_"),
            ("a\\b.txt", "a_b.txt"),
            ("C:/x", "C_/x"),
            ("a/b:ads", "a/b_ads"),
            ("a.", "a"),
            ("dir. /name. . ", "dir/name"),
            ("...", "_"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("com1.tar.gz", "_com1.tar.gz"),
            ("LPT9 .txt", "_LPT9 .txt"),
            ("COM\u{b9}", "_COM\u{b9}"),
            ("console.txt", "console.txt"),
        ];
        for (input, expected) in cases {
            let want: PathBuf = expected.split('/').collect();
            assert_eq!(sanitize_path(input, 1024).unwrap(), want, "{input:?}");
            // 멱등이어야 Ask 선언과 cpio 엔트리가 항상 같은 이름으로 수렴한다
            assert_eq!(sanitize_path(expected, 1024).unwrap(), want, "{expected:?}");
        }
    }

    #[test]
    fn sanitize_normalizes_nfd_names_to_nfc() {
        // "한글 café.txt"의 NFD(자모 분리·결합 악센트) 형태
        let nfd = "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af} cafe\u{301}.txt";
        let nfc = "\u{d55c}\u{ae00} caf\u{e9}.txt";
        assert_eq!(sanitize_path(nfd, 1024).unwrap(), PathBuf::from(nfc));
        assert_eq!(sanitize_path(nfc, 1024).unwrap(), PathBuf::from(nfc));
        assert_eq!(normalize_component(nfd), nfc);
    }

    /// 선언은 NFC·원본 이름, cpio 엔트리는 NFD로 와도 같은 이름으로 매칭·저장된다.
    #[test]
    fn nfd_and_forbidden_entry_names_match_declared_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.restrict_top_entries(HashMap::from([
            ("\u{d55c}\u{ae00}.txt".to_owned(), false),
            ("memo: 1?.txt".to_owned(), false),
        ]));
        let nfd = "./\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}.txt";
        let archive = CpioWriter::new().dir(".").file(nfd, b"k").file("./memo: 1?.txt", b"m").finish();
        ex.write_all(&archive).unwrap();
        let summary = ex.finish().unwrap();
        assert_eq!(summary.files.len(), 2);
        assert_eq!(fs::read(dir.path().join("\u{d55c}\u{ae00}.txt")).unwrap(), b"k");
        assert_eq!(fs::read(dir.path().join("memo_ 1_.txt")).unwrap(), b"m");
    }

    #[test]
    fn byte_by_byte_streaming_extracts() {
        let dir = tempfile::tempdir().unwrap();
        let archive = CpioWriter::new().dir(".").dir("./sub").file("./sub/a.txt", b"hello").finish();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        for b in &archive {
            ex.write_all(std::slice::from_ref(b)).unwrap();
        }
        let summary = ex.finish().unwrap();
        assert_eq!(summary.total_bytes, 5);
        assert_eq!(fs::read(dir.path().join("sub").join("a.txt")).unwrap(), b"hello");
    }

    #[test]
    fn fragmented_file_batches_staging_writes_and_flushes_the_tail() {
        let content = vec![0xa5; 256 * 1024 + 1];
        let archive = CpioWriter::new().file("a", &content).finish();
        let header_len = ODC_HEADER_LEN + 2;
        let dir = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.write_all(&archive[..header_len]).unwrap();
        for fragment in content[..256 * 1024].chunks(1024) {
            ex.write_all(fragment).unwrap();
        }
        let State::Data { file: Some(writer), .. } = &ex.state else { panic!("expected open entry") };
        assert_eq!(writer.get_ref().metadata().unwrap().len(), 128 * 1024);
        assert_eq!(writer.buffer().len(), 128 * 1024);
        ex.write_all(&archive[header_len + 256 * 1024..]).unwrap();
        ex.finish().unwrap();
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), content);
    }

    #[test]
    fn raw_and_gzip_payloads_do_not_grow_the_parser_buffer() {
        use flate2::Compression;
        use flate2::write::{GzDecoder, GzEncoder};

        let content = vec![0x5a; 256 * 1024];
        let archive = CpioWriter::new().file("a.bin", &content).file("b.txt", b"end").finish();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&archive).unwrap();
        let compressed = encoder.finish().unwrap();

        for gzip in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
            let initial_capacity = ex.buf.capacity();
            if gzip {
                let mut decoder = GzDecoder::new(ex);
                decoder.write_all(&compressed).unwrap();
                ex = decoder.finish().unwrap();
            } else {
                ex.write_all(&archive[..1]).unwrap();
                ex.write_all(&archive[1..]).unwrap();
            }
            assert_eq!(ex.buf.capacity(), initial_capacity);
            let summary = ex.finish().unwrap();
            assert_eq!(summary.total_bytes, content.len() as u64 + 3);
            assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), content);
            assert_eq!(fs::read(dir.path().join("b.txt")).unwrap(), b"end");
        }
    }

    #[test]
    fn crc_archive_verifies_payload_across_partial_writes() {
        fn crc_entry(archive: &mut Vec<u8>, name: &str, data: &[u8], checksum: u32) {
            let fields = [1, S_IFREG, 0, 0, 1, 0, data.len() as u32, 0, 0, 0, 0, name.len() as u32 + 1, checksum];
            archive.extend_from_slice(MAGIC_CRC);
            for field in fields {
                write!(archive, "{field:08x}").unwrap();
            }
            archive.extend_from_slice(name.as_bytes());
            archive.push(0);
            archive.resize(archive.len().next_multiple_of(4), 0);
            archive.extend_from_slice(data);
            archive.resize(archive.len().next_multiple_of(4), 0);
        }
        let content = b"abc";
        let expected = content.iter().map(|&byte| u32::from(byte)).sum::<u32>();
        for checksum in [expected, expected + 1] {
            let dir = tempfile::tempdir().unwrap();
            let mut archive = Vec::new();
            crc_entry(&mut archive, "note", content, checksum);
            crc_entry(&mut archive, TRAILER, &[], 0);
            let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
            let write = archive.chunks(2).try_for_each(|chunk| ex.write_all(chunk));
            if checksum == expected {
                write.unwrap();
                ex.finish().unwrap();
                assert_eq!(fs::read(dir.path().join("note")).unwrap(), content);
            } else {
                assert!(matches!(unwrap_io_error(write.unwrap_err()), ExtractError::BadHeader));
                assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
            }
        }
    }

    #[test]
    fn declared_directory_requires_itself_or_a_descendant() {
        let dir = tempfile::tempdir().unwrap();
        let declared = vec![DeclaredEntry { path: vec!["a".into(), "b".into()], is_dir: true }];
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.restrict_declared_entries(declared.clone());
        ex.write_all(&CpioWriter::new().dir("a").finish()).unwrap();
        assert!(matches!(ex.finish(), Err(ExtractError::Truncated)));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.restrict_declared_entries(declared);
        ex.write_all(&CpioWriter::new().file("a/b/note", b"ok").finish()).unwrap();
        ex.finish().unwrap();
        assert_eq!(fs::read(dir.path().join("a/b/note")).unwrap(), b"ok");
    }

    #[test]
    fn size_cap_and_disk_check_and_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let archive = CpioWriter::new().file("a.bin", &[1; 10]).file("b.bin", &[2; 100]).finish();

        let mut lim = limits();
        lim.max_total_bytes = 50;
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), lim, plenty).unwrap();
        let err = unwrap_io_error(ex.write_all(&archive).unwrap_err());
        assert!(matches!(err, ExtractError::TooLarge { .. }));
        assert!(!dir.path().join("a.bin").exists(), "실패 시 롤백되어야 함");

        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), tiny_disk).unwrap();
        let err = unwrap_io_error(ex.write_all(&CpioWriter::new().file("big", &[0; 4096]).finish()).unwrap_err());
        assert!(matches!(err, ExtractError::InsufficientDisk { .. }));
    }

    #[test]
    fn existing_files_are_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"old").unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.write_all(&CpioWriter::new().file("a.txt", b"new").finish()).unwrap();
        ex.finish().unwrap();
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"old");
        assert_eq!(fs::read(dir.path().join("a (1).txt")).unwrap(), b"new");
    }

    #[test]
    fn truncated_archive_is_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        let archive = CpioWriter::new().file("a.txt", b"hello world").finish();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.write_all(&archive[..archive.len() - 20]).unwrap();
        assert!(matches!(ex.finish(), Err(ExtractError::Truncated)));
        assert!(!dir.path().join("a.txt").exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "스테이징 디렉터리도 제거되어야 함");
    }

    #[test]
    fn extraction_is_staged_until_commit() {
        let dir = tempfile::tempdir().unwrap();
        let archive = CpioWriter::new().dir("./d").file("./d/a.txt", b"x").file("b.txt", b"y").finish();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.write_all(&archive).unwrap();
        let staging = ex.staging_dir().to_path_buf();
        assert!(staging.parent() == Some(fs::canonicalize(dir.path()).unwrap().as_path()));
        assert!(staging.join("d").join("a.txt").exists());
        assert!(!dir.path().join("b.txt").exists(), "커밋 전에는 목적지에 보이지 않아야 함");

        fs::create_dir(dir.path().join("d")).unwrap();
        fs::write(dir.path().join("d").join("old.txt"), b"keep").unwrap();
        let summary = ex.finish().unwrap();
        assert!(!staging.exists());
        assert_eq!(fs::read(dir.path().join("d").join("old.txt")).unwrap(), b"keep");
        assert_eq!(fs::read(dir.path().join("d (1)").join("a.txt")).unwrap(), b"x");
        assert_eq!(fs::read(dir.path().join("b.txt")).unwrap(), b"y");
        assert!(summary.files.iter().all(|f| f.exists()), "{:?}", summary.files);
    }

    #[test]
    fn cleanup_preserves_a_replacement_staging_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.write_all(&CpioWriter::new().file("note", b"mine").finish()).unwrap();
        let original = ex.staging_dir().to_path_buf();
        fs::rename(&original, dir.path().join("relocated")).unwrap();
        fs::create_dir(&original).unwrap();
        let other = original.join("other");
        fs::write(&other, b"keep").unwrap();
        assert!(matches!(ex.finish(), Err(ExtractError::PathTraversal(_))));
        assert_eq!(fs::read(&other).unwrap(), b"keep");

        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        let original = ex.staging_dir().to_path_buf();
        ex.abort();
        fs::create_dir(&original).unwrap();
        drop(ex);
        assert!(original.is_dir());
    }

    #[test]
    fn trailing_data_and_stream_bytes_are_capped() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = CpioWriter::new().file("a.txt", b"x").finish();
        archive.extend_from_slice(&[0; 512]);
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.write_all(&archive).unwrap();
        ex.finish().unwrap();

        let mut archive = CpioWriter::new().file("b.txt", b"x").finish();
        archive.extend_from_slice(&vec![0; MAX_TRAILING_BYTES as usize + 1]);
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        let err = unwrap_io_error(ex.write_all(&archive).unwrap_err());
        assert!(matches!(err, ExtractError::TrailingData { .. }), "{err:?}");
        assert!(!dir.path().join("b.txt").exists());

        // 파일 데이터가 아닌 바이트(헤더/이름)도 전체 해제 바이트 상한에 포함된다
        let mut lim = limits();
        lim.max_total_bytes = 100;
        lim.max_archive_overhead = 1000;
        let mut w = CpioWriter::new();
        for i in 0..50 {
            w.dir(&format!("d{i}"));
        }
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), lim, plenty).unwrap();
        let err = unwrap_io_error(ex.write_all(&w.finish()).unwrap_err());
        assert!(matches!(err, ExtractError::TooLarge { .. }), "{err:?}");
        assert!(!dir.path().join("d0").exists());
    }

    /// `A?`와 `A*`는 둘 다 `A_`로 치환되지만 서로 다른 폴더로 유지되고 하위 엔트리도 따라간다.
    #[test]
    fn colliding_sanitized_directories_are_kept_separate() {
        let dir = tempfile::tempdir().unwrap();
        let archive = CpioWriter::new()
            .dir(".")
            .dir("./A?")
            .file("./A?/one.txt", b"1")
            .dir("./A*")
            .file("./A*/two.txt", b"2")
            .file("./A?/three.txt", b"3")
            .file("./A*/sub/four.txt", b"4")
            .finish();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.write_all(&archive).unwrap();
        let summary = ex.finish().unwrap();
        let (first, second) = (dir.path().join("A_"), dir.path().join("A_ (2)"));
        assert_eq!(fs::read(first.join("one.txt")).unwrap(), b"1");
        assert_eq!(fs::read(first.join("three.txt")).unwrap(), b"3");
        assert_eq!(fs::read(second.join("two.txt")).unwrap(), b"2");
        assert_eq!(fs::read(second.join("sub").join("four.txt")).unwrap(), b"4");
        assert!(!first.join("two.txt").exists(), "서로 다른 폴더가 합쳐짐");
        assert_eq!(summary.files.len(), 4);
        assert!(summary.files.iter().chain(&summary.dirs).all(|p| p.exists()), "{summary:?}");
    }

    /// 선언과 다른 확장자는 Apple 미디어 변환 쌍(`.HEIC` → `.JPG` 등)만 허용한다.
    #[test]
    fn media_conversion_whitelist_allows_heic_to_jpg_but_not_txt_to_exe() {
        let dir = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.restrict_top_entries(HashMap::from([("IMG_1234.HEIC".to_owned(), false)]));
        ex.write_all(&CpioWriter::new().file("./IMG_1234.JPG", b"jpeg").finish()).unwrap();
        ex.finish().unwrap();
        assert_eq!(fs::read(dir.path().join("IMG_1234.JPG")).unwrap(), b"jpeg");

        for (declared, actual) in [("notes.txt", "./notes.exe"), ("IMG_1234.HEIC", "./IMG_1234.exe")] {
            let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
            ex.restrict_top_entries(HashMap::from([(declared.to_owned(), false)]));
            let err = unwrap_io_error(ex.write_all(&CpioWriter::new().file(actual, b"MZ").finish()).unwrap_err());
            assert!(matches!(err, ExtractError::Undeclared(_)), "{declared} -> {actual}: {err:?}");
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "거부된 파일이 남음");
    }

    #[test]
    fn undeclared_top_level_names_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.restrict_top_level(["Photos"]);
        let ok = CpioWriter::new().dir(".").dir("./Photos").file("./Photos/a.jpg", b"1").finish();
        ex.write_all(&ok).unwrap();
        ex.finish().unwrap();

        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.restrict_top_level(["a.jpg"]);
        let bad = CpioWriter::new().file("a.jpg", b"1").file("evil.exe", b"2").finish();
        let err = unwrap_io_error(ex.write_all(&bad).unwrap_err());
        assert!(matches!(err, ExtractError::Undeclared(_)), "{err:?}");
        assert!(!dir.path().join("a.jpg").exists());
    }

    /// 헤더 하나가 깊게 중첩된 상위 디렉터리를 자동 생성해 `max_entries`를 우회할 수 없다.
    #[test]
    fn auto_created_parent_dirs_are_capped_by_max_entries() {
        let dir = tempfile::tempdir().unwrap();
        let mut lim = limits();
        lim.max_entries = 8;
        let nested = |depth: usize| format!("./{}f.txt", "d/".repeat(depth));

        // 헤더는 1개뿐이어도 디렉터리 7개 + 파일 1개 = 객체 8개까지는 허용된다
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), lim.clone(), plenty).unwrap();
        ex.write_all(&CpioWriter::new().file(&nested(7), b"x").finish()).unwrap();
        let summary = ex.finish().unwrap();
        assert_eq!((summary.dirs.len(), summary.files.len()), (7, 1));
        fs::remove_dir_all(dir.path().join("d")).unwrap();

        // 9번째 객체부터는 헤더 수와 무관하게 거부되고 스테이징째 롤백된다
        for depth in [8, 200] {
            let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), lim.clone(), plenty).unwrap();
            let archive = CpioWriter::new().file(&nested(depth), b"x").finish();
            let err = unwrap_io_error(ex.write_all(&archive).unwrap_err());
            assert!(matches!(err, ExtractError::TooManyEntries { limit: 8 }), "depth {depth}: {err:?}");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "depth {depth}");
        }

        // 여러 헤더에 나눠 담아도 합계로 센다 (헤더 3개 × 디렉터리 3개 + 파일)
        let mut w = CpioWriter::new();
        for i in 0..3 {
            w.file(&format!("./p{i}/q/r/f.txt"), b"x");
        }
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), lim.clone(), plenty).unwrap();
        let err = unwrap_io_error(ex.write_all(&w.finish()).unwrap_err());
        assert!(matches!(err, ExtractError::TooManyEntries { limit: 8 }), "{err:?}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        // 명시적 디렉터리 헤더와 자동 생성은 이중으로 세지 않는다: 헤더 3개 = 객체 3개 (순서 무관)
        lim.max_entries = 3;
        for archive in [
            CpioWriter::new().dir("./a").dir("./a/b").file("./a/b/f.txt", b"x").finish(),
            CpioWriter::new().file("./a/b/f.txt", b"x").dir("./a/b").dir("./a").finish(),
        ] {
            let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), lim.clone(), plenty).unwrap();
            ex.write_all(&archive).unwrap();
            let summary = ex.finish().unwrap();
            assert_eq!((summary.dirs.len(), summary.files.len()), (2, 1));
            fs::remove_dir_all(dir.path().join("a")).unwrap();
        }
    }

    /// 자동 생성 디렉터리도 파일과 같은 디스크 여유(`disk_reserve_bytes`) 검사를 거친다.
    #[test]
    fn auto_created_dirs_respect_disk_headroom() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        // 생성자 검사(첫 호출)만 통과시키고 이후에는 예약 공간보다 적게 보고한다.
        fn shrinking(_: &Path) -> io::Result<u64> {
            Ok(if CALLS.fetch_add(1, Ordering::Relaxed) == 0 { 4096 } else { 16 })
        }
        let dir = tempfile::tempdir().unwrap();
        let mut lim = limits();
        lim.disk_reserve_bytes = 1024;
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), lim, shrinking).unwrap();
        let err = unwrap_io_error(ex.write_all(&CpioWriter::new().dir("./a/b").finish()).unwrap_err());
        assert!(matches!(err, ExtractError::InsufficientDisk { needed: 1024, available: 16 }), "{err:?}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// 이미 공개된 디렉터리 롤백 시 외부 프로세스가 만든 파일과 rename으로 교체된 파일은 보존된다 (R3-ENG-01).
    #[test]
    fn rollback_preserves_foreign_and_replaced_files_in_published_dir() {
        let dir = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        let pub_dir = dir.path().join("Album");
        fs::create_dir(&pub_dir).unwrap();
        let mine = pub_dir.join("mine.txt");
        let replaced = pub_dir.join("replaced.txt");
        let foreign = pub_dir.join("foreign.txt");
        fs::write(&mine, b"mine").unwrap();
        fs::write(&replaced, b"original").unwrap();
        let pub_dir_id = file_id_of(&pub_dir).unwrap();
        let replaced_dir = dir.path().join("ReplacedEmpty");
        fs::create_dir(&replaced_dir).unwrap();
        let old_dir_id = file_id_of(&replaced_dir).unwrap();
        fs::remove_dir(&replaced_dir).unwrap();
        fs::create_dir(&replaced_dir).unwrap();
        let mine_id = file_id_of(&mine).unwrap();
        let old_replaced_id = file_id_of(&replaced).unwrap();
        ex.moved_dirs.push((pub_dir.clone(), pub_dir_id));
        ex.moved_dirs.push((replaced_dir.clone(), old_dir_id));
        ex.moved_files.push((mine.clone(), mine_id));
        ex.moved_files.push((replaced.clone(), old_replaced_id));

        // 외부 프로세스가 같은 폴더에 새 파일을 만들고, replaced.txt를 새 파일 rename으로 바꿔친다.
        fs::write(&foreign, b"do-not-delete").unwrap();
        let replacement = dir.path().join("fresh.tmp");
        fs::write(&replacement, b"replaced-by-user").unwrap();
        fs::rename(&replacement, &replaced).unwrap();
        assert_ne!(file_id_of(&replaced), Some(old_replaced_id));

        ex.abort();
        assert!(!mine.exists(), "우리 전송 파일은 삭제되어야 함");
        assert_eq!(fs::read(&foreign).unwrap(), b"do-not-delete", "외부 파일이 삭제됨");
        assert_eq!(fs::read(&replaced).unwrap(), b"replaced-by-user", "바꿔치기된 파일이 삭제됨");
        assert!(pub_dir.exists(), "비어 있지 않은 공개 폴더는 보존되어야 함");
        if file_id_of(&replaced_dir) != Some(old_dir_id) {
            assert!(replaced_dir.exists(), "ID가 달라진 빈 폴더는 보존되어야 함");
        }
    }

    /// 중첩 디렉터리 선언(`album/sub`)은 형제 경로(`album/other.txt`)를 거부하고,
    /// 일반 파일 선언은 누락과 중복 사본을 모두 차단한다 (R3-ENG-05, R3-ENG-06).
    #[test]
    fn declared_entries_enforce_nested_dir_scope_and_exact_file_counts() {
        let dir = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir.path(), limits(), plenty).unwrap();
        ex.restrict_declared_entries(vec![DeclaredEntry {
            path: vec!["album".into(), "sub".into()],
            is_dir: true,
        }]);
        let ok = CpioWriter::new()
            .dir("./album")
            .dir("./album/sub")
            .file("./album/sub/photo.jpg", b"ok")
            .finish();
        ex.write_all(&ok).unwrap();
        ex.finish().unwrap();
        assert_eq!(fs::read(dir.path().join("album").join("sub").join("photo.jpg")).unwrap(), b"ok");

        // 형제 파일 거부
        let dir2 = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir2.path(), limits(), plenty).unwrap();
        ex.restrict_declared_entries(vec![DeclaredEntry {
            path: vec!["album".into(), "sub".into()],
            is_dir: true,
        }]);
        let bad = CpioWriter::new().dir("./album").file("./album/other.txt", b"escape").finish();
        let err = unwrap_io_error(ex.write_all(&bad).unwrap_err());
        assert!(matches!(err, ExtractError::Undeclared(_)), "{err:?}");
        assert_eq!(fs::read_dir(dir2.path()).unwrap().count(), 0);

        // 일반 파일 중복 사본 거부 (R3-ENG-06)
        let dir3 = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir3.path(), limits(), plenty).unwrap();
        ex.restrict_declared_entries(vec![DeclaredEntry { path: vec!["one.txt".into()], is_dir: false }]);
        let dup = CpioWriter::new().file("one.txt", b"1").file("one.txt", b"2").finish();
        let err = unwrap_io_error(ex.write_all(&dup).unwrap_err());
        assert!(matches!(err, ExtractError::Undeclared(_)), "{err:?}");
        assert_eq!(fs::read_dir(dir3.path()).unwrap().count(), 0);

        // 선언된 일반 파일 누락 시 finish()가 롤백 (R3-ENG-06)
        let dir4 = tempfile::tempdir().unwrap();
        let mut ex = CpioExtractor::with_disk_space_fn(dir4.path(), limits(), plenty).unwrap();
        ex.restrict_declared_entries(vec![
            DeclaredEntry { path: vec!["a.txt".into()], is_dir: false },
            DeclaredEntry { path: vec!["b.txt".into()], is_dir: false },
        ]);
        ex.write_all(&CpioWriter::new().file("a.txt", b"only-a").finish()).unwrap();
        let err = ex.finish().unwrap_err();
        assert!(matches!(err, ExtractError::Truncated), "{err:?}");
        assert_eq!(fs::read_dir(dir4.path()).unwrap().count(), 0);
    }
}
