//! 고해상도 waitable timer (AWDL TX 타이밍용).

#[cfg(windows)]
pub use imp::HighResTimer;

#[cfg(windows)]
pub(crate) fn finite_timeout_ms(timeout: std::time::Duration) -> u32 {
    timeout.as_nanos().div_ceil(1_000_000).min(u128::from(u32::MAX - 1)) as u32
}

#[cfg(windows)]
mod imp {
    use crate::{Error, Result};
    use std::time::Duration;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
        TIMER_ALL_ACCESS, WaitForSingleObject,
    };
    use windows::core::PCWSTR;

    /// `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` 타이머 핸들 래퍼.
    pub struct HighResTimer(HANDLE);

    // 커널 핸들은 스레드 간 이동 가능.
    unsafe impl Send for HighResTimer {}

    fn relative_due_time(d: Duration) -> i64 {
        // A nonnegative due time is an absolute FILETIME.
        -(d.as_nanos().div_ceil(100).clamp(1, i64::MAX as u128) as i64)
    }

    impl HighResTimer {
        pub fn new() -> Result<Self> {
            let h = unsafe {
                CreateWaitableTimerExW(
                    None,
                    PCWSTR::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )?
            };
            Ok(Self(h))
        }

        /// 지정 시간 후 한 번 신호되도록 설정(100ns 단위 상대 시간).
        pub fn set_after(&self, d: Duration) -> Result<()> {
            let due = relative_due_time(d);
            unsafe { SetWaitableTimer(self.0, &due, 0, None, None, false)? };
            Ok(())
        }

        /// 타이머가 신호될 때까지 대기. `None` 이면 무한 대기. 신호되면 `true`.
        pub fn wait(&self, timeout: Option<Duration>) -> Result<bool> {
            let ms = timeout.map_or(INFINITE, super::finite_timeout_ms);
            let r = unsafe { WaitForSingleObject(self.0, ms) };
            match r {
                WAIT_OBJECT_0 => Ok(true),
                WAIT_TIMEOUT => Ok(false),
                WAIT_FAILED => Err(std::io::Error::last_os_error().into()),
                _ => Err(Error::Other(format!("Unexpected timer wait status: {:#x}", r.0))),
            }
        }

        /// `set_after` + `wait`.
        pub fn sleep(&self, d: Duration) -> Result<()> {
            self.set_after(d)?;
            self.wait(None)?;
            Ok(())
        }
    }

    impl Drop for HighResTimer {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::Instant;

        #[test]
        fn due_time_is_relative_and_rounds_up_to_a_tick() {
            assert_eq!(relative_due_time(Duration::ZERO), -1);
            assert_eq!(relative_due_time(Duration::from_nanos(1)), -1);
            assert_eq!(relative_due_time(Duration::from_nanos(100)), -1);
            assert_eq!(relative_due_time(Duration::from_nanos(101)), -2);
            assert_eq!(relative_due_time(Duration::MAX), -i64::MAX);
        }

        #[test]
        fn finite_wait_rounds_up_without_using_infinite() {
            use super::super::finite_timeout_ms;
            assert_eq!(finite_timeout_ms(Duration::ZERO), 0);
            assert_eq!(finite_timeout_ms(Duration::from_nanos(1)), 1);
            assert_eq!(finite_timeout_ms(Duration::from_millis(1)), 1);
            assert_eq!(finite_timeout_ms(Duration::MAX), INFINITE - 1);
        }

        #[test]
        fn creates_and_fires() {
            let t = HighResTimer::new().expect("high-res timer 생성");
            let start = Instant::now();
            t.sleep(Duration::from_millis(5)).unwrap();
            assert!(start.elapsed() >= Duration::from_millis(4));
        }

        #[test]
        fn wait_times_out_when_unset() {
            let t = HighResTimer::new().unwrap();
            assert!(!t.wait(Some(Duration::from_millis(1))).unwrap());
        }
    }
}
