//! Часы, которые идут и пока телефон спит. `Instant` на Android во сне стоит.

use std::time::Duration;

/// Время с загрузки системы вместе со сном.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(in crate::api::ynison) fn uptime() -> Duration {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: указатель ведёт на живую структуру нужного типа, вызов только заполняет её.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(in crate::api::ynison) fn uptime() -> Duration {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed() + Duration::from_secs(3600)
}
