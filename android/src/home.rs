//! Колесо волн под плашкой трека. Данные качаются в фоне, состояние живёт в UI-потоке.

use crate::blob::{self, Blob};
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

/// Колесо без сети ждёт около десяти минут.
const TRIES: u32 = 15;
const PAUSE: Duration = Duration::from_secs(5);

struct Home {
    ui: slint::Weak<App>,
    images: Images,
    wheel: Vec<WheelItem>,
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
        *h.borrow_mut() = Some(Home { ui: ui.as_weak(), images, wheel: Vec::new() });
    });
    let session = Session::now();
    std::thread::spawn(move || {
        for attempt in 1..=TRIES {
            match api.wheel(&[]) {
                Ok(items) => {
                    let blobs = blob::for_colors(items.iter().map(|w| w.color));
                    return session.post(move || {
                        with_home(|h| h.set_wheel(items, blobs));
                    });
                }
                Err(e) => log(format!("колесо: {e}")),
            }
            std::thread::sleep(PAUSE * attempt);
            if !session.is_current() {
                return;
            }
        }
    });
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
    fn set_wheel(&mut self, items: Vec<WheelItem>, blobs: Vec<Blob>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let rows: Vec<WheelCard> = items
            .iter()
            .zip(blobs)
            .map(|(w, blob)| WheelCard {
                name: w.name.clone().into(),
                description: w.description.clone().into(),
                cover: Default::default(),
                round: w.round,
                blob: slint::Image::from_rgba8(blob),
            })
            .collect();
        let model = Rc::new(VecModel::from(rows));
        let px = (64.0 * ui.window().scale_factor()).round() as u32;
        for (i, w) in items.iter().enumerate() {
            let Some(uri) = &w.cover else { continue };
            let m = model.clone();
            self.images.get(&api::pic(uri, px), px, move |img| {
                if let Some(mut row) = m.row_data(i) {
                    row.cover = img.clone();
                    m.set_row_data(i, row);
                }
            });
        }
        ui.set_wheel(ModelRc::from(model));
        // У оригинала по центру вторая карточка, первая выглядывает слева.
        if items.len() > 1 {
            ui.set_wheel_offset(ui.get_wheel_home());
        }
        self.wheel = items;
    }
}
