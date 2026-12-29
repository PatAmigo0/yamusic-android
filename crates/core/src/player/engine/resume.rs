//! Где остановились. Трек и очередь лежат на диске и видны сразу после запуска, с сервером
//! сверяемся, когда он ответит.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::api::Track;
use crate::config::log;
use crate::player::wave_session::Resume;
use crate::player::{Repeat, Source};

use super::Engine;

#[derive(Serialize, Deserialize)]
struct Place {
    uid: String,
    source: Source,
    tracks: Vec<Track>,
    index: usize,
    order: Option<Vec<usize>>,
    repeat: Repeat,
    position: f32,
}

fn path() -> PathBuf {
    crate::config::dir().join("place.json")
}

fn save_at(path: &Path, place: &Place) {
    let saved = serde_json::to_vec(place).map_err(std::io::Error::from).and_then(|json| crate::config::replace_file(path, &json));
    if let Err(e) = saved {
        log(format!("place.json: {e}"));
    }
}

fn load_at(path: &Path) -> Option<Place> {
    serde_json::from_slice(&std::fs::read(path).ok()?).inspect_err(|e| log(format!("place.json: {e}"))).ok()
}

/// Записать в фоне. Из нескольких записей подряд нужна только последняя.
fn save_later(place: Place) {
    static WRITING: Mutex<()> = Mutex::new(());
    static LATEST: AtomicU64 = AtomicU64::new(0);
    let number = LATEST.fetch_add(1, Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        let _one = WRITING.lock();
        if LATEST.load(Ordering::Relaxed) == number {
            save_at(&path(), &place);
        }
    });
}

impl Engine {
    fn place(&self) -> Option<Place> {
        if self.uid.is_empty() {
            return None;
        }
        let position = self.playback()?.progress_ms as f32 / 1000.0;
        let (tracks, index, order) = self.q.nearby()?;
        Some(Place { uid: self.uid.clone(), source: self.q.source.clone(), tracks, index, order, repeat: self.q.repeat, position })
    }

    pub(super) fn remember_place(&self) {
        if let Some(place) = self.place().filter(|_| !cfg!(test)) {
            save_later(place);
        }
    }

    /// То же перед самым выходом: фоновый поток дописать уже не успел бы.
    pub(super) fn remember_place_now(&self) {
        if let Some(place) = self.place().filter(|_| !cfg!(test)) {
            save_at(&path(), &place);
        }
    }

    pub(super) fn forget_place(&self) {
        if !cfg!(test) {
            let _ = std::fs::remove_file(path());
        }
    }

    /// Показать прошлый трек, не дожидаясь сервера.
    pub(super) fn restore_place(&mut self) {
        if cfg!(test) || self.q.current.is_some() {
            return;
        }
        if let Some(place) = load_at(&path()) {
            self.show_place(place);
        }
    }

    fn show_place(&mut self, place: Place) {
        self.uid = place.uid;
        let Place { source, tracks, index, order, repeat, position, .. } = place;
        self.restored = self.apply_resume(Resume { source, tracks, index, position, repeat, order, foreign: false }, true);
    }

    /// Сервер сказал, где остановились, а трек с диска уже на экране и его не трогали.
    pub(super) fn reconcile(&mut self, r: Resume) {
        self.restored = false;
        let same = r.tracks.get(r.index).zip(self.q.current.as_ref()).is_some_and(|(theirs, ours)| theirs.id == ours.id);
        if !same {
            // После нас слушали на другом устройстве: там и продолжаем. Иначе на диске свежее.
            if r.foreign {
                self.apply_resume(r, true);
            }
            return;
        }
        if r.foreign && (r.position - self.awaited_pos()).abs() > 1.0 {
            self.move_to(r.position);
        }
        // На диске только соседние треки, у сервера список целиком.
        if self.q.list.is_some() && self.q.source == r.source {
            self.q.refill(r.tracks, r.index, r.order);
        }
    }

    fn move_to(&mut self, position: f32) {
        if self.loaded {
            self.seek_to(position);
        } else {
            self.resume_at = self.q.current.as_ref().map(|t| (t.id.clone(), position));
        }
    }

    /// Где трек сейчас, а если он ещё грузится, откуда заиграет.
    pub(super) fn awaited_pos(&self) -> f32 {
        if self.loaded {
            return self.pos();
        }
        let current = self.q.current.as_ref();
        self.resume_at.as_ref().filter(|(id, _)| current.is_some_and(|t| t.id == *id)).map_or(0.0, |(_, pos)| *pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::ListKind;
    use std::sync::{mpsc, Arc};

    fn engine() -> Engine {
        let mut e = Engine::new(mpsc::channel().0, Default::default(), Default::default(), Arc::new(|| {}), Default::default());
        e.uid = "7".into();
        e
    }

    fn tracks(ids: std::ops::Range<u32>) -> Vec<Track> {
        ids.map(|id| {
            let track = serde_json::json!({"id": id, "title": "Песня", "version": "live", "durationMs": 200_000, "coverUri": "a/%%",
                "artists": [{"id": 1, "name": "Группа"}], "albums": [{"id": 5, "title": "Альбом", "year": 2020}], "pubDate": "2026-12-01T00:00:00Z"});
            crate::api::parse_track(&track).unwrap()
        })
        .collect()
    }

    fn list(index: usize, foreign: bool, position: f32) -> Resume {
        let source = Source::List { kind: ListKind::Album, id: "5".into(), title: "Альбом".into() };
        Resume { source, tracks: tracks(0..500), index, position, repeat: Repeat::All, order: None, foreign }
    }

    fn ids(tracks: impl IntoIterator<Item = Track>) -> Vec<String> {
        tracks.into_iter().map(|t| t.id).collect()
    }

    /// Послушали, закрыли, открыли снова.
    fn reopened(index: usize) -> Engine {
        let mut before = engine();
        assert!(before.apply_resume(list(index, false, 42.0), true));
        let file = std::env::temp_dir().join(format!("yamusic-place-{}-{index}.json", std::process::id()));
        save_at(&file, &before.place().unwrap());
        let mut after = engine();
        after.show_place(load_at(&file).unwrap());
        let _ = std::fs::remove_file(&file);
        // Номер в списке свой: на диске лежит не весь список.
        let mut shown = after.q.current.clone().unwrap();
        shown.queue_index = index;
        assert_eq!(Some(shown), before.q.current);
        after
    }

    #[test]
    fn last_track_comes_back_with_its_place_and_neighbours() {
        let e = reopened(300);
        assert!(e.restored && e.paused);
        assert_eq!(e.awaited_pos(), 42.0);
        assert_eq!(e.q.repeat, Repeat::All);
        assert_eq!(e.q.queue.front().unwrap().id, "301");
        assert_eq!(e.q.history.last().unwrap().id, "299");
        assert!(e.q.queue.len() < 400);
    }

    #[test]
    fn shuffled_order_survives() {
        let mut before = engine();
        let order: Vec<usize> = (0..500).rev().collect();
        assert!(before.apply_resume(Resume { order: Some(order), ..list(300, false, 0.0) }, true));
        let mut after = engine();
        after.show_place(before.place().unwrap());
        assert!(after.q.shuffle);
        assert_eq!(after.q.queue.front().unwrap().id, "299");
        assert_eq!(after.q.history.last().unwrap().id, "301");
    }

    #[test]
    fn server_completes_the_list_around_the_same_track() {
        let mut e = reopened(300);
        let gen = e.gen;
        e.reconcile(list(300, false, 10.0));
        assert_eq!((e.gen, e.awaited_pos()), (gen, 42.0));
        assert_eq!(e.q.current.as_ref().unwrap().id, "300");
        assert_eq!(ids(e.q.queue.iter().cloned()), ids(tracks(301..500)));
        assert_eq!(e.q.history.len(), 300);
    }

    #[test]
    fn another_device_wins_only_when_it_played_last() {
        for (foreign, expected) in [(true, "7"), (false, "300")] {
            let mut e = reopened(300);
            e.reconcile(list(7, foreign, 10.0));
            assert_eq!(e.q.current.as_ref().unwrap().id, expected);
            assert!(!e.restored);
        }
        let mut e = reopened(300);
        e.reconcile(list(300, true, 90.0));
        assert_eq!(e.awaited_pos(), 90.0);
    }
}
