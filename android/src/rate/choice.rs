//! Какой из способов просить и помогает ли он. Сам ничего не просит, поэтому проверяется тестами.

use std::time::{Duration, Instant};

/// Через столько экран уже перешёл, если вообще перейдёт: система держит высокую частоту ещё
/// около трёх секунд после касания.
const PROOF: Duration = Duration::from_secs(4);
/// Экран успокоился. Чуть больше 60: частоты бывают дробными.
const CALM_SCREEN: f32 = 61.0;

/// Что сделать со способами, они здесь номера.
#[derive(Debug, PartialEq)]
pub enum Order {
    Nothing,
    Ask(usize),
    Swap { from: usize, to: usize },
    GiveUp(usize),
}

pub struct Choice {
    count: usize,
    /// Кого просим; `count`: просить некого.
    way: usize,
    /// Этот способ уже помогал.
    is_proven: bool,
    asked: Option<Instant>,
    /// Сколько картинок в секунду просили в последний раз.
    frames: f32,
}

impl Choice {
    pub fn new(count: usize) -> Self {
        Self { count, way: 0, is_proven: false, asked: None, frames: 0.0 }
    }

    /// Частоту могли поменять в настройках. Помогавший способ проверяется ещё раз, а если не
    /// помог ни один, они пробуются с начала. Действующая просьба остаётся.
    pub fn recheck(&mut self, now: Instant) {
        if self.way == self.count {
            *self = Self::new(self.count);
        }
        self.is_proven = false;
        self.asked = self.asked.map(|_| now);
    }

    /// Движутся одни украшения, `frames` раз в секунду. `screen` отвечает, сколько герц у экрана сейчас.
    pub fn calm(&mut self, now: Instant, frames: f32, screen: impl FnOnce() -> Option<f32>) -> Order {
        if self.way == self.count {
            return Order::Nothing;
        }
        let is_new_pace = std::mem::replace(&mut self.frames, frames) != frames;
        let Some(asked) = self.asked else {
            self.asked = Some(now);
            return Order::Ask(self.way);
        };
        // Музыку включили кнопкой гарнитуры: экран не трогали, а волна пошла быстрее.
        if is_new_pace {
            return Order::Ask(self.way);
        }
        if self.is_proven || now.duration_since(asked) < PROOF {
            return Order::Nothing;
        }
        // Частоту узнать не вышло: оставляем как есть, хуже от просьбы не будет.
        if screen().is_none_or(|hz| hz <= CALM_SCREEN) {
            self.is_proven = true;
            return Order::Nothing;
        }
        let from = self.way;
        self.way += 1;
        if self.way == self.count {
            self.asked = None;
            return Order::GiveUp(from);
        }
        self.asked = Some(now);
        Order::Swap { from, to: self.way }
    }

    /// Просьба больше не нужна. Возвращает, у кого её забрать.
    pub fn rest(&mut self) -> Option<usize> {
        self.asked.take().map(|_| self.way)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn the_first_way_stays_when_the_screen_obeys() {
        let (mut c, t) = (Choice::new(2), Instant::now());
        assert_eq!(c.calm(t, 30.0, || panic!("рано спрашивать")), Order::Ask(0));
        assert_eq!(c.calm(after(t, 1), 30.0, || panic!("рано спрашивать")), Order::Nothing);
        assert_eq!(c.calm(after(t, 5), 30.0, || Some(60.0)), Order::Nothing);
        assert_eq!(c.rest(), Some(0));
        assert_eq!(c.rest(), None);
        // Помогший способ второй раз не проверяют.
        assert_eq!(c.calm(after(t, 6), 30.0, || panic!("уже проверен")), Order::Ask(0));
        assert_eq!(c.calm(after(t, 60), 30.0, || panic!("уже проверен")), Order::Nothing);
    }

    #[test]
    fn a_new_pace_is_asked_for_even_when_the_way_is_proven() {
        let (mut c, t) = (Choice::new(2), Instant::now());
        c.calm(t, 30.0, || None);
        c.calm(after(t, 5), 30.0, || Some(60.0));
        assert_eq!(c.calm(after(t, 6), 60.0, || panic!("уже проверен")), Order::Ask(0));
        assert_eq!(c.calm(after(t, 7), 60.0, || panic!("уже проверен")), Order::Nothing);
    }

    #[test]
    fn a_deaf_screen_gets_the_next_way() {
        let (mut c, t) = (Choice::new(2), Instant::now());
        c.calm(t, 30.0, || None);
        assert_eq!(c.calm(after(t, 5), 30.0, || Some(120.0)), Order::Swap { from: 0, to: 1 });
        assert_eq!(c.calm(after(t, 6), 30.0, || panic!("рано спрашивать")), Order::Nothing);
        assert_eq!(c.calm(after(t, 10), 30.0, || Some(59.94)), Order::Nothing);
        assert_eq!(c.rest(), Some(1));
        assert_eq!(c.calm(after(t, 20), 30.0, || None), Order::Ask(1), "найденный способ запомнен");
    }

    #[test]
    fn when_nothing_helps_the_screen_is_left_alone_until_the_next_start() {
        let (mut c, t) = (Choice::new(1), Instant::now());
        c.calm(t, 30.0, || None);
        assert_eq!(c.calm(after(t, 5), 30.0, || Some(120.0)), Order::GiveUp(0));
        assert_eq!((c.calm(after(t, 9), 30.0, || Some(120.0)), c.rest()), (Order::Nothing, None));
        c.recheck(after(t, 10));
        assert_eq!(c.calm(after(t, 10), 30.0, || None), Order::Ask(0));
    }

    /// Экран стоял на 60 Гц сам, и первый способ казался помогшим.
    #[test]
    fn a_way_that_only_seemed_to_help_is_caught_after_the_next_start() {
        let (mut c, t) = (Choice::new(2), Instant::now());
        c.calm(t, 30.0, || None);
        c.calm(after(t, 5), 30.0, || Some(60.0));
        c.recheck(after(t, 100));
        assert_eq!(c.calm(after(t, 101), 30.0, || panic!("экран только включился")), Order::Nothing);
        assert_eq!(c.calm(after(t, 105), 30.0, || Some(120.0)), Order::Swap { from: 0, to: 1 });
    }
}
