//! «Автоматическое» качество: по скорости последних загрузок и по тому, платный ли трафик.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

/// Значения `QUALITY`.
pub const LOSSLESS: u8 = 0;
const MP3_192: u8 = 1;
const MP3_LOW: u8 = 2;
/// Настройка «Автоматическое». Для ссылки на файл то же число значит лучший mp3.
pub const AUTO: u8 = 3;
const MP3_BEST: u8 = AUTO;

/// С какой скорости (бит/с) хватает на каждую ступень с запасом: сам FLAC идёт на 1-1,7 Мбит/с.
const FOR_LOSSLESS: u64 = 5_000_000;
const FOR_BEST_MP3: u64 = 1_000_000;
const FOR_192: u64 = 500_000;

/// Скорость сети по загрузкам треков.
#[derive(Default)]
pub(crate) struct Speed {
    /// Ноль: ещё не мерили.
    bits_per_second: AtomicU64,
}

pub(crate) static SPEED: Speed = Speed { bits_per_second: AtomicU64::new(0) };

impl Speed {
    /// Вниз оценка идёт быстро, вверх медленно: ошибка в большую сторону слышна как пауза.
    pub(crate) fn sample(&self, bytes: u64, took: Duration) {
        let now = (bytes as f64 * 8.0 / took.as_secs_f64().max(1e-3)) as u64;
        let blend = |old: u64| {
            let next = match old {
                0 => now,
                _ if now < old => old.midpoint(now),
                _ => old + (now - old) / 4,
            };
            next.max(1)
        };
        self.bits_per_second.update(Ordering::Relaxed, Ordering::Relaxed, blend);
    }

    fn known(&self) -> Option<u64> {
        Some(self.bits_per_second.load(Ordering::Relaxed)).filter(|&bits| bits > 0)
    }
}

static METERED: OnceLock<fn() -> bool> = OnceLock::new();

/// Как узнать у системы, что сеть лимитная (мобильная, раздача с телефона).
pub fn set_metered_check(check: fn() -> bool) {
    let _ = METERED.set(check);
}

/// Качество для следующего трека: выбранное руками как есть, «Автоматическое» по сети.
pub(crate) fn resolve(setting: u8) -> u8 {
    if setting != AUTO {
        return setting;
    }
    choose(SPEED.known(), is_metered())
}

pub(crate) fn is_metered() -> bool {
    METERED.get().is_some_and(|check| check())
}

fn choose(speed: Option<u64>, metered: bool) -> u8 {
    match speed {
        // Первый трек: mp3 начинается быстрее, а скорость станет известна по нему.
        None => MP3_BEST,
        Some(bits) if bits >= FOR_LOSSLESS && !metered => LOSSLESS,
        Some(bits) if bits >= FOR_BEST_MP3 => MP3_BEST,
        Some(bits) if bits >= FOR_192 => MP3_192,
        Some(_) => MP3_LOW,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_follows_speed_and_spares_metered_traffic() {
        for (speed, metered, expected) in [
            (None, false, MP3_BEST),
            (Some(20_000_000), false, LOSSLESS),
            (Some(20_000_000), true, MP3_BEST),
            (Some(2_000_000), false, MP3_BEST),
            (Some(700_000), false, MP3_192),
            (Some(100_000), true, MP3_LOW),
        ] {
            assert_eq!(choose(speed, metered), expected, "{speed:?}, лимитная: {metered}");
        }
    }

    #[test]
    fn quality_picked_by_hand_is_kept() {
        for setting in [LOSSLESS, MP3_192, MP3_LOW] {
            assert_eq!(resolve(setting), setting);
        }
    }

    #[test]
    fn speed_drops_fast_and_recovers_slowly() {
        let speed = Speed::default();
        let second = Duration::from_secs(1);
        speed.sample(1_000_000, second);
        assert_eq!(speed.known(), Some(8_000_000));
        speed.sample(0, second);
        assert_eq!(speed.known(), Some(4_000_000));
        speed.sample(1_000_000, second);
        assert_eq!(speed.known(), Some(5_000_000));
    }
}
