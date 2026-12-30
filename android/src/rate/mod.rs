//! Просьба к экрану не спешить. Пока движутся одни украшения, 30 картинок в секунду держали бы
//! экран на 120 Гц, а он тратит больше самого приложения.
//!
//! Просить можно по-разному, и прошивки слушают разное. Способы пробуются по порядку, а помог ли
//! способ, видно по самому экрану. Новый способ: ещё один модуль и строка в `ways`.
//!
//! Палец и анимации интерфейса снимают просьбу сразу: с ней и прокрутка шла бы на низкой частоте.

mod choice;
mod vote;
mod window;

use choice::{Choice, Order};
use slint::android::AndroidApp;
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use yamusic_core::config::log;

/// Столько после касания экран не трогаем: список ещё катится.
const QUIET: Duration = Duration::from_secs(3);

/// Способ попросить.
trait Way {
    fn name(&self) -> &'static str;
    /// `frames`: сколько картинок в секунду нужно украшениям; `None`: пусть снова решает система.
    fn ask(&self, frames: Option<f32>);
}

/// Сначала тот, что даёт системе выбрать частоту самой: он не мигает и умеет меньше 60 Гц.
fn ways(app: &AndroidApp) -> Vec<Box<dyn Way>> {
    vec![Box::new(vote::Vote::new(app)), Box::new(window::WindowMode)]
}

struct Rate {
    ways: Vec<Box<dyn Way>>,
    choice: Choice,
}

thread_local! {
    static RATE: RefCell<Option<Rate>> = const { RefCell::new(None) };
    static TOUCHED: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub fn init(app: &AndroidApp) {
    let ways = ways(app);
    let choice = Choice::new(ways.len());
    RATE.set(Some(Rate { ways, choice }));
}

/// Приложение снова на экране.
pub fn started() {
    with(|rate| rate.choice.recheck(Instant::now()));
}

/// Пользователь трогает экран.
pub fn touched() {
    TOUCHED.set(Some(Instant::now()));
    rest();
}

/// Украшения сдвинулись, они делают это `frames` раз в секунду.
pub fn decorated(ui: &crate::App, frames: f32) {
    if ui.window().has_active_animations() {
        return rest();
    }
    if TOUCHED.get().is_some_and(|at| at.elapsed() < QUIET) {
        return;
    }
    with(|rate| match rate.choice.calm(Instant::now(), frames, window::screen_rate) {
        Order::Nothing => {}
        Order::Ask(way) => rate.ways[way].ask(Some(frames)),
        Order::Swap { from, to } => {
            log(format!("частота экрана: «{}» не помогает, пробуем «{}»", rate.ways[from].name(), rate.ways[to].name()));
            rate.ways[from].ask(None);
            rate.ways[to].ask(Some(frames));
        }
        Order::GiveUp(way) => {
            log("частота экрана: ни один способ не помог");
            rate.ways[way].ask(None);
        }
    });
}

/// Украшения остановились или на экране что-то поважнее.
pub fn rest() {
    with(|rate| {
        if let Some(way) = rate.choice.rest() {
            rate.ways[way].ask(None);
        }
    });
}

fn with(f: impl FnOnce(&mut Rate)) {
    RATE.with_borrow_mut(|rate| {
        if let Some(rate) = rate {
            f(rate);
        }
    });
}
