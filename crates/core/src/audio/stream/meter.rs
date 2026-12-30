//! Скорость сети по одной загрузке.

use std::time::{Duration, Instant};

use crate::api::adaptive::SPEED;

/// По скольким байтам её считать.
const SPEED_WINDOW: u64 = 512 * 1024;

/// Скорость одной загрузки для «Автоматического» качества.
#[derive(Default)]
pub(super) struct Meter {
    since: Option<Instant>,
    bytes: u64,
    /// Первое окно прошло: оно частью лежало в сокете, пока открывался декодер или ждал префетч.
    warm: bool,
}

impl Meter {
    /// Перед чтением: ожидание первых байтов тоже считается.
    pub(super) fn start(&mut self) {
        self.since.get_or_insert_with(Instant::now);
    }

    pub(super) fn waited(&self) -> Duration {
        self.since.map_or(Duration::ZERO, |since| since.elapsed())
    }

    pub(super) fn add(&mut self, bytes: u64) {
        self.bytes += bytes;
        if self.bytes < SPEED_WINDOW {
            return;
        }
        if self.warm {
            SPEED.sample(self.bytes, self.waited());
        }
        *self = Self { since: Some(Instant::now()), warm: true, ..Self::default() };
    }

    /// Обрыв после долгого ожидания тоже говорит о скорости, мгновенный ни о чём.
    pub(super) fn broken(&mut self) {
        let waited = self.waited();
        if waited >= Duration::from_secs(1) {
            SPEED.sample(self.bytes, waited);
        }
        *self = Self { warm: true, ..Self::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_meter_warms_first_window_then_resumes_measuring() {
        let mut meter = Meter::default();
        meter.start();
        meter.add(SPEED_WINDOW);
        assert!(meter.warm && meter.bytes == 0);
        // Сброс после hold() возвращает прогрев на одно окно, не выключая замер навсегда.
        meter = Meter::default();
        assert!(!meter.warm);
        meter.start();
        meter.add(SPEED_WINDOW);
        assert!(meter.warm && meter.bytes == 0);
        meter.add(SPEED_WINDOW / 2);
        assert_eq!(meter.bytes, SPEED_WINDOW / 2);
        meter.add(SPEED_WINDOW / 2);
        assert!(meter.warm && meter.bytes == 0 && meter.since.is_some());
    }
}
