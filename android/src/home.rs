//! Колесо волн под плашкой трека. Данные качаются в фоне, состояние живёт в UI-потоке.

use crate::blob;
use crate::covers::Images;
use crate::session::Session;
use crate::{App, WheelCard};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use yamusic_core::api::{self, Api, WheelItem};
use yamusic_core::config::log;

/// Сколько новая карточка ждёт обложку, прежде чем встать без неё.
const COVER_WAIT: Duration = Duration::from_secs(3);
/// Сторона обложки в dp, как в разметке ui/app.slint.
const COVER: f32 = 64.0;

struct Home {
    ui: slint::Weak<App>,
    images: Images,
    wheel: Vec<WheelItem>,
    cards: Rc<VecModel<WheelCard>>,
    /// Карточки свежего колеса, у которых ещё нет обложки: на экране пока прежние.
    waiting: Vec<Waiting>,
    /// Номер ответа сервера: обложки для прежнего колеса уже не нужны.
    turn: u64,
}

struct Waiting {
    at: usize,
    item: WheelItem,
    card: WheelCard,
}

thread_local! {
    static HOME: RefCell<Option<Home>> = const { RefCell::new(None) };
}

fn with_home<R>(f: impl FnOnce(&mut Home) -> R) -> Option<R> {
    HOME.with(|h| h.borrow_mut().as_mut().map(f))
}

/// Вошли в аккаунт: загрузить колесо.
pub fn start(ui: &App, api: Arc<Api>, images: Images) {
    HOME.with(|h| {
        *h.borrow_mut() = Some(Home { ui: ui.as_weak(), images, wheel: Vec::new(), cards: Default::default(), waiting: Vec::new(), turn: 0 });
    });
    let session = Session::now();
    std::thread::spawn(move || {
        // Прошлое колесо с диска, пока едет новое.
        if let Ok(items) = api.replaying().wheel(&[]) {
            show(session, items);
        }
        let api = api.recording();
        crate::online::retry(|_| {
            if !session.is_current() {
                return true;
            }
            let items = match api.wheel(&[]) {
                Ok(items) => items,
                Err(e) => {
                    log(format!("колесо: {e}"));
                    // Токен отозван: просить снова незачем.
                    return api::is_auth_error(&e);
                }
            };
            show(session, items);
            true
        })
    });
}

fn show(session: Session, items: Vec<WheelItem>) {
    let blobs = blob::for_colors(items.iter().map(|w| w.color));
    session.post(move || {
        let Some((images, turn, px, covers)) = with_home(|h| h.set_wheel(items, blobs)).flatten() else { return };
        // Обложка из кэша приходит сразу же, поэтому просим её, когда `HOME` уже отпущен.
        for (at, uri) in covers {
            images.get(&api::pic(&uri, px), px, move |img| {
                with_home(|h| h.set_cover(turn, at, img));
            });
        }
        slint::Timer::single_shot(COVER_WAIT, move || {
            with_home(|h| h.stop_waiting(turn));
        });
    });
}

/// Выглядят ли карточки одинаково. Семена волны на экране не видны.
fn is_same_card(a: &WheelItem, b: &WheelItem) -> bool {
    (&a.name, &a.description, &a.cover, a.round, a.color) == (&b.name, &b.description, &b.cover, b.round, b.color)
}

/// Вернулась сеть: догрузить обложки карточек колеса, которые не пришли раньше.
pub fn online() {
    let missing = with_home(|h| {
        let ui = h.ui.upgrade()?;
        let px = (COVER * ui.window().scale_factor()).round() as u32;
        let covers: Vec<_> = h
            .wheel
            .iter()
            .enumerate()
            .filter_map(|(at, item)| {
                let uri = item.cover.as_ref()?;
                let empty = h.cards.row_data(at).is_some_and(|c| c.cover.size().width == 0);
                empty.then(|| (at, uri.clone()))
            })
            .collect();
        (!covers.is_empty()).then_some((h.images.clone(), h.turn, px, covers))
    })
    .flatten();
    if let Some((images, turn, px, covers)) = missing {
        for (at, uri) in covers {
            images.get(&api::pic(&uri, px), px, move |img| {
                with_home(|h| h.set_cover(turn, at, img));
            });
        }
    }
}

/// Вышли из аккаунта.
pub fn clear(ui: &App) {
    HOME.with(|h| *h.borrow_mut() = None);
    ui.set_wheel(ModelRc::default());
}

/// Карточка колеса по номеру.
pub fn wheel_item(i: usize) -> Option<WheelItem> {
    with_home(|h| h.wheel.get(i).cloned()).flatten()
}

impl Home {
    /// Поставить колесо. Возвращает обложки, которых ещё нет: номер карточки и адрес.
    fn set_wheel(&mut self, items: Vec<WheelItem>, blobs: Vec<blob::Painted>) -> Option<(Images, u64, u32, Vec<(usize, String)>)> {
        let ui = self.ui.upgrade()?;
        self.turn += 1;
        self.waiting.clear();
        let cards = items.iter().zip(blob::pictures(blobs)).map(|(w, blob)| WheelCard {
            name: w.name.clone().into(),
            description: w.description.clone().into(),
            cover: Default::default(),
            round: w.round,
            blob,
        });
        let mut covers = Vec::new();
        if items.len() != self.wheel.len() {
            self.cards = Rc::new(VecModel::from(cards.collect::<Vec<_>>()));
            ui.set_wheel(ModelRc::from(self.cards.clone()));
            // У оригинала по центру вторая карточка, первая выглядывает слева.
            if items.len() > 1 {
                ui.set_wheel_offset(ui.get_wheel_home());
            }
            covers.extend(items.iter().enumerate().filter_map(|(at, w)| Some((at, w.cover.clone()?))));
            self.wheel = items;
        } else {
            // Колесо уже на экране: меняем только другие карточки, а место прокрутки не сбиваем.
            let cards: Vec<_> = cards.collect();
            for (at, (item, mut card)) in items.into_iter().zip(cards).enumerate() {
                let old = &self.wheel[at];
                let shown = self.cards.row_data(at).unwrap_or_default();
                let has_cover = shown.cover.size().width > 0;
                if is_same_card(old, &item) {
                    // Обложка могла не прийти: прошлый запрос был без сети.
                    covers.extend(item.cover.clone().filter(|_| !has_cover).map(|uri| (at, uri)));
                    self.wheel[at] = item;
                } else if old.cover == item.cover && has_cover {
                    card.cover = shown.cover;
                    self.put(Waiting { at, item, card });
                } else if let Some(uri) = item.cover.clone() {
                    covers.push((at, uri));
                    self.waiting.push(Waiting { at, item, card });
                } else {
                    self.put(Waiting { at, item, card });
                }
            }
        }
        let px = (COVER * ui.window().scale_factor()).round() as u32;
        Some((self.images.clone(), self.turn, px, covers))
    }

    /// Карточка и то, что она включает, меняются вместе.
    fn put(&mut self, new: Waiting) {
        self.cards.set_row_data(new.at, new.card);
        self.wheel[new.at] = new.item;
    }

    fn set_cover(&mut self, turn: u64, at: usize, cover: &slint::Image) {
        if turn != self.turn {
            return;
        }
        if let Some(i) = self.waiting.iter().position(|w| w.at == at) {
            let mut new = self.waiting.swap_remove(i);
            new.card.cover = cover.clone();
            self.put(new);
        } else if let Some(mut card) = self.cards.row_data(at) {
            card.cover = cover.clone();
            self.cards.set_row_data(at, card);
        }
    }

    /// Обложки так и не пришли: карточки встают без них.
    fn stop_waiting(&mut self, turn: u64) {
        if turn == self.turn {
            std::mem::take(&mut self.waiting).into_iter().for_each(|w| self.put(w));
        }
    }
}
