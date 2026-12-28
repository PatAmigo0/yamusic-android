//! Повторы после неудачи: когда пробовать ещё раз и сколько раз уже не вышло.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default)]
pub(super) struct Retry {
    due: Option<Instant>,
    tries: u32,
}

impl Retry {
    /// Не вышло: назначить новую попытку. `pause` получает число прежних неудач.
    pub fn schedule(&mut self, pause: impl FnOnce(u32) -> Duration) {
        self.delay(pause(self.tries));
        self.tries += 1;
    }

    /// Отложить первую попытку, неудачей это не считается.
    pub fn delay(&mut self, pause: Duration) {
        self.due = Some(Instant::now() + pause);
    }

    /// Настал ли срок. Назначенная попытка при этом снимается.
    pub fn take_due(&mut self) -> bool {
        self.due.take_if(|at| *at <= Instant::now()).is_some()
    }

    /// Причина неудачи прошла: назначенную попытку делаем сейчас.
    pub fn hurry(&mut self) {
        if let Some(at) = &mut self.due {
            *at = Instant::now();
        }
    }

    /// Снять назначенную попытку, счёт неудач остаётся.
    pub fn cancel(&mut self) {
        self.due = None;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    pub fn tries(&self) -> u32 {
        self.tries
    }
}
