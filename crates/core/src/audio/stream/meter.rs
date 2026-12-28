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
    /// Первое окно прошло: оно частью лежало в сокете, пока открывался декодер.
    warm: bool,
    stopped: bool,
}

impl Meter {
    /// Пока загрузку держали, байты копились в сокете: их скорость не говорит о сети. После
    /// долгого ожидания соединение новое, и замер начинается сначала.
    pub(super) fn stop(&mut self) {
        self.stopped = true;
    }

    /// Перед чтением: ожидание первых байтов тоже считается.
    pub(super) fn start(&mut self) {
        self.since.get_or_insert_with(Instant::now);
    }

    pub(super) fn waited(&self) -> Duration {
        self.since.map_or(Duration::ZERO, |since| since.elapsed())
    }

    pub(super) fn add(&mut self, bytes: u64) {
        self.bytes += bytes;
        if self.stopped || self.bytes < SPEED_WINDOW {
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
        if !self.stopped && waited >= Duration::from_secs(1) {
            SPEED.sample(self.bytes, waited);
        }
        *self = Self { warm: true, stopped: self.stopped, ..Self::default() };
    }
}
