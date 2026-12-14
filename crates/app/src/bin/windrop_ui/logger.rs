//! GUI 로그를 `%LOCALAPPDATA%\WinDrop\ui.log`에 추가한다. 직전 파일은 `ui.log.1`에 보관한다.
//! `RUST_LOG=debug|info|warn|error|trace`.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: usize = 1024 * 1024;
const TRUNCATED: &str = "...";

struct LogLine(String);

impl fmt::Write for LogLine {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let remaining = MAX_LOG_BYTES - TRUNCATED.len() - 1 - self.0.len();
        if text.len() <= remaining {
            self.0.push_str(text);
            return Ok(());
        }
        let mut end = remaining;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.0.push_str(&text[..end]);
        Err(fmt::Error)
    }
}

fn format_line(args: fmt::Arguments<'_>) -> String {
    let mut line = LogLine(String::new());
    if fmt::write(&mut line, args).is_err() {
        line.0.push_str(TRUNCATED);
    }
    line.0.push('\n');
    line.0
}

struct LogFile {
    path: PathBuf,
    file: Option<File>,
    len: u64,
}

impl LogFile {
    fn new(path: PathBuf) -> Self {
        Self { path, file: None, len: 0 }
    }

    fn archive(&self) -> io::Result<()> {
        let backup = self.path.with_extension("log.1");
        if self.len <= MAX_LOG_BYTES as u64 {
            return fs::rename(&self.path, backup);
        }

        // 구버전의 대용량 파일은 최신 구간만 읽고 기존 백업을 원자적으로 교체한다.
        let mut source = File::open(&self.path)?;
        source.seek(SeekFrom::Start(self.len - MAX_LOG_BYTES as u64))?;
        let mut tail = Vec::with_capacity(MAX_LOG_BYTES);
        source.take(MAX_LOG_BYTES as u64).read_to_end(&mut tail)?;
        let skip = tail.iter().take_while(|&&b| b & 0xc0 == 0x80).count();
        let mut staged = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        staged.write_all(&tail[skip..])?;
        staged.persist(backup)?;
        Ok(())
    }

    fn write_line(&mut self, line: &str) -> io::Result<()> {
        if self.file.is_none() {
            let mut file = File::options().create(true).write(true).truncate(false).open(&self.path)?;
            self.len = file.seek(SeekFrom::End(0))?;
            self.file = Some(file);
        }
        if self.len.saturating_add(line.len() as u64) > MAX_LOG_BYTES as u64 {
            self.archive()?;
            self.file = None;
            self.file = Some(File::create(&self.path)?);
            self.len = 0;
        }
        let file = self.file.as_mut().unwrap();
        if let Err(error) = file.write_all(line.as_bytes()) {
            // 디스크가 가득 차면 UTF-8 레코드의 일부만 남을 수 있다.
            let _ = file.set_len(self.len);
            self.file = None;
            return Err(error);
        }
        self.len += line.len() as u64;
        Ok(())
    }
}

struct FileLogger(Mutex<Option<LogFile>>);

static LOGGER: FileLogger = FileLogger(Mutex::new(None));

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
        let line = format_line(format_args!("[{secs:.3} {:<5} {}] {}", record.level(), record.target(), record.args()));
        if let Ok(mut guard) = self.0.lock()
            && let Some(log) = guard.as_mut()
        {
            let _ = log.write_line(&line);
        }
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.0.lock()
            && let Some(file) = guard.as_mut().and_then(|log| log.file.as_mut())
        {
            let _ = file.flush();
        }
    }
}

pub fn init() {
    let file = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty()).and_then(|dir| {
        let dir = PathBuf::from(dir).join("WinDrop");
        fs::create_dir_all(&dir).ok()?;
        Some(LogFile::new(dir.join("ui.log")))
    });
    if let Ok(mut guard) = LOGGER.0.lock() {
        *guard = file;
    }
    let level = std::env::var("RUST_LOG").ok().and_then(|v| v.parse().ok()).unwrap_or(log::LevelFilter::Info);
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_appends_and_rotation_keeps_only_the_latest_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui.log");
        let backup = dir.path().join("ui.log.1");
        fs::write(&path, "이전\n").unwrap();
        let mut log = LogFile::new(path.clone());
        log.write_line("다음\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "이전\n다음\n");
        let full = format!("{}\n", "a".repeat(MAX_LOG_BYTES - 1));
        log.write_line(&full).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), "이전\n다음\n");
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_LOG_BYTES as u64);
        log.write_line("최신\n").unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), full);
        assert_eq!(fs::read_to_string(path).unwrap(), "최신\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn oversized_record_preserves_utf8_and_truncation_marker() {
        let text = "가".repeat(MAX_LOG_BYTES / 3 + 1);
        let line = format_line(format_args!("ab{text}ignored"));
        assert!(line.len() <= MAX_LOG_BYTES);
        assert!(line.starts_with("ab가"));
        assert!(line.ends_with("가...\n"));
        assert_eq!(format_line(format_args!("정상")), "정상\n");
    }

    #[test]
    fn oversized_legacy_log_archives_a_bounded_utf8_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui.log");
        let legacy = format!("이전\n{}끝!\n", "한".repeat(MAX_LOG_BYTES / 3 + 2));
        fs::write(&path, &legacy).unwrap();
        LogFile::new(path.clone()).write_line("새 로그\n").unwrap();
        let tail = fs::read_to_string(dir.path().join("ui.log.1")).unwrap();
        assert!(tail.len() >= MAX_LOG_BYTES - 3 && tail.len() <= MAX_LOG_BYTES);
        assert!(legacy.ends_with(&tail));
        assert_eq!(fs::read_to_string(path).unwrap(), "새 로그\n");
    }

    #[test]
    fn failed_rotation_preserves_current_file_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui.log");
        let backup = dir.path().join("ui.log.1");
        fs::write(&path, vec![b'x'; MAX_LOG_BYTES]).unwrap();
        fs::create_dir(&backup).unwrap();
        let mut log = LogFile::new(path.clone());
        assert!(log.write_line("실패\n").is_err());
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_LOG_BYTES as u64);
        fs::remove_dir(&backup).unwrap();
        log.write_line("재시도\n").unwrap();
        assert_eq!(fs::metadata(&backup).unwrap().len(), MAX_LOG_BYTES as u64);
        assert_eq!(fs::read_to_string(path).unwrap(), "재시도\n");
    }
}
