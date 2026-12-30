//! Один таймер на всё, что повторяется: место трека, волна и линия проигрывания.
//!
//! Частое дело задаёт такт, редкие попадают на его удары: отдельного кадра они не просят.
//! Пока повторять нечего, таймер стоит.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Что повторяется.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Beat {
    /// Место трека, строка песни и таймер сна.
    Place,
    /// Пятно «Моей волны».
    Wave,
    /// Волна на полосе проигрывания.
    Line,
}

const BEATS: [Beat; 3] = [Beat::Place, Beat::Wave, Beat::Line];

/// Частота украшений по режиму: 0 стоят, 1 30 раз в секунду, 2 60, 3 с каждым кадром экрана.
/// Волна на паузе: -1 20 раз, -2 30, -3 60. Частота обязана делить 60 Гц нацело, иначе кадры
/// держатся на экране то дольше, то меньше, и движение кажется рваным.
pub fn pace(setting: i32) -> Option<Duration> {
    let frames = match setting {
        -1 => 20,
        1 | -2 => 30,
        2 | -3 => 60,
        _ => return None,
    };
    Some(Duration::from_secs(1) / frames)
}

/// Когда чему пора. Время считает своими ударами, часов не спрашивает.
#[derive(Default)]
struct Schedule {
    /// Раз в сколько нужно каждое дело и сколько до него осталось.
    jobs: [Option<(Duration, Duration)>; BEATS.len()],
}

impl Schedule {
    fn period(&self) -> Option<Duration> {
        self.jobs.iter().flatten().map(|(every, _)| *every).min()
    }

    fn set(&mut self, beat: Beat, every: Option<Duration>) {
        let job = &mut self.jobs[beat as usize];
        if job.map(|(old, _)| old) != every {
            *job = every.map(|every| (every, every));
        }
    }

    /// Прошёл такт: чьё время пришло, по номеру `Beat`. Дело, которому осталось меньше половины
    /// такта, не ждёт следующего.
    fn strike(&mut self) -> [bool; BEATS.len()] {
        let mut due = [false; BEATS.len()];
        let Some(period) = self.period() else { return due };
        for (due, job) in due.iter_mut().zip(&mut self.jobs) {
            let Some((every, left)) = job else { continue };
            *left = left.saturating_sub(period);
            if *left < period / 2 {
                *left = *every;
                *due = true;
            }
        }
        due
    }
}

#[derive(Default)]
struct Pulse {
    timer: slint::Timer,
    /// Срок следующего удара.
    next: Cell<Option<Instant>>,
    schedule: RefCell<Schedule>,
    runs: RefCell<Vec<(Beat, Rc<dyn Fn()>)>>,
}

thread_local! {
    static PULSE: Pulse = Pulse::default();
}

/// Что делать, когда придёт время.
pub fn on(beat: Beat, run: impl Fn() + 'static) {
    PULSE.with(|p| p.runs.borrow_mut().push((beat, Rc::new(run))));
}

/// Повторять раз в `every`; `None`: больше не нужно. Можно звать и из самого дела.
pub fn every(beat: Beat, every: Option<Duration>) {
    PULSE.with(|p| {
        let mut schedule = p.schedule.borrow_mut();
        let before = schedule.period();
        schedule.set(beat, every);
        let period = schedule.period();
        if period == before {
            return;
        }
        drop(schedule);
        p.next.set(None);
        p.arm();
    });
}

impl Pulse {
    /// Завести таймер до следующего срока. Срок считается от прошлого, а не от удара: опоздания не
    /// копятся, и кадры идут ровно.
    fn arm(&self) {
        let Some(period) = self.schedule.borrow().period() else { return self.timer.stop() };
        let now = Instant::now();
        let next = self.next.get().unwrap_or(now) + period;
        // Поток долго стоял: пропущенные удары не догоняем.
        let next = if next < now { now + period / 2 } else { next };
        self.next.set(Some(next));
        self.timer.start(slint::TimerMode::SingleShot, (next - now).min(period), strike);
    }
}

/// Как часто бьётся такт сейчас.
pub fn period() -> Option<Duration> {
    PULSE.with(|p| p.schedule.borrow().period())
}

fn strike() {
    PULSE.with(|p| {
        let due = p.schedule.borrow_mut().strike();
        // Заводим до самих дел: их работа не должна сдвигать следующий удар.
        p.arm();
        let count = p.runs.borrow().len();
        for i in 0..count {
            // Дело вправе поменять расписание: ничего не держим взятым.
            let (beat, run) = p.runs.borrow()[i].clone();
            if due[beat as usize] {
                run();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Option<Duration> {
        Some(Duration::from_millis(ms))
    }

    fn strike(s: &mut Schedule) -> Vec<Beat> {
        let due = s.strike();
        BEATS.into_iter().filter(|beat| due[*beat as usize]).collect()
    }

    #[test]
    fn a_rare_job_rides_on_the_beats_of_a_frequent_one() {
        let mut s = Schedule::default();
        s.set(Beat::Place, ms(200));
        s.set(Beat::Line, ms(33));
        assert_eq!(s.period(), ms(33));
        let strikes: Vec<_> = (0..60).map(|_| strike(&mut s)).collect();
        assert!(strikes.iter().all(|due| due.contains(&Beat::Line)));
        let places: Vec<_> = strikes.iter().enumerate().filter(|(_, due)| due.contains(&Beat::Place)).map(|(i, _)| i).collect();
        // Раз в шесть ударов по 33 мс: 198 мс.
        assert_eq!(places, (5..60).step_by(6).collect::<Vec<_>>());
    }

    #[test]
    fn the_beat_slows_down_and_stops_with_the_last_job() {
        let mut s = Schedule::default();
        s.set(Beat::Place, ms(1000));
        s.set(Beat::Wave, ms(33));
        s.set(Beat::Wave, None);
        assert_eq!(s.period(), ms(1000));
        assert_eq!(strike(&mut s), [Beat::Place]);
        s.set(Beat::Place, None);
        assert_eq!((s.period(), strike(&mut s).len()), (None, 0));
    }

    #[test]
    fn asking_for_the_same_again_does_not_put_a_job_off() {
        let mut s = Schedule::default();
        s.set(Beat::Line, ms(100));
        s.set(Beat::Place, ms(200));
        assert_eq!(strike(&mut s), [Beat::Line]);
        s.set(Beat::Place, ms(200));
        assert_eq!(strike(&mut s), [Beat::Place, Beat::Line]);
    }

    #[test]
    fn every_pace_keeps_a_frame_for_the_same_number_of_refreshes() {
        for setting in [-3, -2, -1, 1, 2] {
            let refreshes = pace(setting).unwrap().as_secs_f64() * 60.0;
            assert!((refreshes - refreshes.round()).abs() < 1e-6, "{setting}: {refreshes}");
        }
        assert_eq!((pace(0), pace(3)), (None, None));
    }
}
