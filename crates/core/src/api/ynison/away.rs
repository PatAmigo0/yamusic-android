//! Просьба сервера не приходить. Одна на все сессии плеера: новая иначе спросила бы сразу.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::session::uptime;

const KEY: &str = "ynison-go-away-for-seconds";
/// Дольше не ждём, о чём бы ни просили: одна попытка в час сервер не нагрузит.
const LONGEST: u64 = 3600;

/// До какого момента не приходить, в миллисекундах по [`uptime`].
#[derive(Clone, Default)]
pub(crate) struct Away(Arc<AtomicU64>);

impl Away {
    /// Запомнить просьбу, если она есть в отказе. Возвращает, на сколько попросили.
    pub(super) fn hear(&self, refusal: &str) -> Option<Duration> {
        let asked = asked(refusal)?;
        self.0.store((uptime() + asked).as_millis() as u64, Ordering::Relaxed);
        Some(asked)
    }

    pub(super) fn left(&self) -> Duration {
        Duration::from_millis(self.0.load(Ordering::Relaxed)).saturating_sub(uptime())
    }
}

/// Отказ доходит сюда текстом, вместе с JSON сервера: `"ключ":"3600"`.
fn asked(refusal: &str) -> Option<Duration> {
    let (_, rest) = refusal.split_once(KEY)?;
    let digits = rest.trim_start_matches(['"', ':', ' ']);
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let seconds: u64 = digits[..end].parse().ok()?;
    Some(Duration::from_secs(seconds.min(LONGEST)))
}

#[cfg(test)]
#[test]
fn the_request_is_read_from_a_real_refusal() {
    let refusal = r#"сервер отклонил состояние: {"details":{"ynison-error-code":"500140000","ynison-go-away-for-seconds":"3600"},"grpc_code":14,"http_code":503}"#;
    assert_eq!(asked(refusal), Some(Duration::from_secs(3600)));
    assert_eq!(asked(r#"{"ynison-go-away-for-seconds": 5}"#), Some(Duration::from_secs(5)));
    assert_eq!(asked(r#"{"ynison-go-away-for-seconds":"86400"}"#), Some(Duration::from_secs(LONGEST)));
    for other in ["ynison: соединение закрыто", r#"{"ynison-go-away-for-seconds":""}"#] {
        assert_eq!(asked(other), None, "{other}");
    }
    let away = Away::default();
    assert!(away.left().is_zero());
    away.clone().hear(refusal);
    assert!(away.left() > Duration::from_secs(3500), "помнят все копии");
}
