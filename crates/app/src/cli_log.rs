pub(crate) fn console_text(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().all(|b| b.is_ascii() && !b.is_ascii_control()) {
        return s.into();
    }
    let mut text = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_control() {
            text.extend(c.escape_default());
        } else if c.is_ascii() {
            text.push(c);
        } else {
            text.extend(c.escape_unicode());
        }
    }
    text.into()
}

/// 의존성 없는 최소 stderr 로거. `RUST_LOG=debug|info|warn|error|trace`.
struct StderrLogger;

impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("[{:<5} {}] {}", record.level(), console_text(record.target()), console_text(&record.args().to_string()));
        }
    }

    fn flush(&self) {}
}

pub(crate) fn init_logger(default: log::LevelFilter) {
    let level = std::env::var("RUST_LOG").ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    if log::set_logger(&StderrLogger).is_ok() {
        log::set_max_level(level);
    }
}
