//! Где остановились. Трек и очередь лежат на диске и видны сразу после запуска, с сервером
//! сверяемся, когда он ответит.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};

use crate::api::Track;
use crate::audio::decode::Decoded;
use crate::audio::stream::Buf;
use crate::config::log;
use crate::player::wave_session::Resume;
use crate::player::{Audio, PrefetchKey, Repeat, Source};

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
    #[serde(default)]
    audio: Option<Kept>,
}

/// Файл трека в кэше: с ним звук готов сразу и без сети.
#[derive(Serialize, Deserialize)]
struct Kept {
    file: String,
    size: u64,
    format: String,
    quality: u8,
}

impl Kept {
    fn open(&self) -> Result<Audio, String> {
        let buf = Buf::reopen(&self.file, self.size).map_err(|e| e.to_string())?;
        let decoded = Decoded::of(&buf, self.format == "FLAC")?;
        Ok((buf, decoded, self.format.clone()))
    }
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

/// Один фоновый поток и один замок на запись и удаление `place.json`: частые паузы и перемотки
/// не плодят потоки, а старый снимок не затрёт свежий или удалённый файл.
struct PlaceLock {
    writing: Mutex<()>,
    latest: AtomicU64,
    pending: Mutex<Option<(u64, PathBuf, Place)>>,
    wake: Condvar,
    worker: OnceLock<()>,
}

impl PlaceLock {
    const fn new() -> Self {
        Self {
            writing: Mutex::new(()),
            latest: AtomicU64::new(0),
            pending: Mutex::new(None),
            wake: Condvar::new(),
            worker: OnceLock::new(),
        }
    }

    fn save_later(&'static self, path: PathBuf, place: Place) {
        self.worker.get_or_init(|| {
            let _ = std::thread::Builder::new().name("place".into()).spawn(move || loop {
                let task = {
                    let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
                    while pending.is_none() {
                        pending = self.wake.wait(pending).unwrap_or_else(PoisonError::into_inner);
                    }
                    pending.take().unwrap()
                };
                let (number, path, place) = task;
                let _one = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
                if self.latest.load(Ordering::Relaxed) == number {
                    save_at(&path, &place);
                }
            });
        });
        let number = self.latest.fetch_add(1, Ordering::Relaxed) + 1;
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some((number, path, place));
        self.wake.notify_one();
    }

    fn save_now(&self, path: &Path, place: &Place) {
        self.latest.fetch_add(1, Ordering::Relaxed);
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let _one = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        save_at(path, place);
    }

    fn forget(&self, path: &Path) {
        self.latest.fetch_add(1, Ordering::Relaxed);
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let _one = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = std::fs::remove_file(path);
    }
}

static PLACE: PlaceLock = PlaceLock::new();

/// Записать в фоне. Из нескольких записей подряд нужна только последняя.
fn save_later(place: Place) {
    PLACE.save_later(path(), place);
}

impl Engine {
    fn place(&self) -> Option<Place> {
        if self.uid.is_empty() {
            return None;
        }
        let position = self.playback()?.progress_ms as f32 / 1000.0;
        let (tracks, index, order) = self.q.nearby()?;
        let audio = self.kept_audio();
        Some(Place { uid: self.uid.clone(), source: self.q.source.clone(), tracks, index, order, repeat: self.q.repeat, position, audio })
    }

    fn kept_audio(&self) -> Option<Kept> {
        let (file, size) = self.current_buf.as_ref().filter(|_| self.loaded)?.whole()?;
        let quality = crate::api::QUALITY.load(Ordering::Relaxed);
        Some(Kept { file, size, format: self.sh().format.clone(), quality })
    }

    /// Оставить скачанный файл текущего трека на диске при закрытии движка.
    pub(super) fn keep_audio_on_exit(&self) {
        if let Some(buf) = self.current_buf.as_ref().filter(|b| self.loaded && b.whole().is_some()) {
            buf.keep();
        }
    }

    pub(super) fn remember_place(&self) {
        if let Some(place) = self.place().filter(|_| !cfg!(test)) {
            save_later(place);
        }
    }

    /// То же перед самым выходом: фоновый поток дописать уже не успел бы.
    pub(super) fn remember_place_now(&self) {
        if let Some(place) = self.place().filter(|_| !cfg!(test)) {
            PLACE.save_now(&path(), &place);
        }
    }

    pub(super) fn forget_place(&self) {
        if !cfg!(test) {
            PLACE.forget(&path());
        }
    }

    /// Показать прошлый трек, не дожидаясь сервера.
    pub(super) fn restore_place(&mut self) {
        if cfg!(test) || self.q.current.is_some() {
            return;
        }
        let place = load_at(&path());
        let kept = place.as_ref().and_then(|place| place.audio.as_ref()).map(|audio| audio.file.clone());
        if let Some(place) = place {
            self.show_place(place);
        }
        std::thread::spawn(move || Buf::sweep(kept.as_deref()));
    }

    fn show_place(&mut self, place: Place) {
        self.uid = place.uid;
        let Place { source, tracks, index, order, repeat, position, audio, .. } = place;
        self.kept = audio.zip(tracks.get(index)).and_then(|(audio, track)| {
            let opened = audio.open().inspect_err(|e| log(format!("трек с прошлого раза: {e}"))).ok()?;
            Some((PrefetchKey { id: track.id.clone(), quality: audio.quality }, opened))
        });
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
            crate::api::parse_track(crate::api::json::tree(track.clone())).unwrap()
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
        // Тесты идут одновременно: у каждого свой файл.
        static FILES: AtomicU64 = AtomicU64::new(0);
        let number = FILES.fetch_add(1, Ordering::Relaxed);
        let file = std::env::temp_dir().join(format!("yamusic-place-{}-{number}.json", std::process::id()));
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
    fn downloaded_track_is_ready_without_network() {
        let mut before = engine();
        assert!(before.apply_resume(list(300, false, 0.0), true));
        let buf = Buf::from_bytes(include_bytes!("../../../tests/fixtures/silence.mp3"));
        (before.current_buf, before.loaded) = (Some(buf.clone()), true);
        let place = before.place().unwrap();
        // Процесс закрыли: файл никто не удалил.
        std::mem::forget(buf);
        let mut after = engine();
        after.show_place(place);
        assert!(after.loaded && !after.sh().loading);
        let file = after.current_buf.as_ref().unwrap().whole().unwrap().0;
        assert_eq!(after.place().unwrap().audio.unwrap().file, file);
        after.apply_resume(list(7, true, 0.0), true);
        assert!(!after.loaded);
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

    #[test]
    fn sync_save_and_forget_override_queued_background_writes() {
        static LOCK: PlaceLock = PlaceLock::new();
        let file = std::env::temp_dir().join(format!("yamusic-place-race-{}.json", std::process::id()));
        let make_place = |index: usize| {
            let mut e = engine();
            assert!(e.apply_resume(list(index, false, 15.0), true));
            e.place().unwrap()
        };

        // Держим замок, пока старый снимок ждёт в очереди, затем вызываем синхронную запись.
        let guard = LOCK.writing.lock().unwrap();
        LOCK.save_later(file.clone(), make_place(10));
        let fresh_file = file.clone();
        let fresh_place = make_place(20);
        let sync_save = std::thread::spawn(move || LOCK.save_now(&fresh_file, &fresh_place));
        while LOCK.latest.load(Ordering::Relaxed) < 2 {
            std::thread::yield_now();
        }
        drop(guard);
        sync_save.join().unwrap();
        // Дождаться возможного пробуждения фонового потока: он увидит новый номер и пропустит запись.
        drop(LOCK.writing.lock().unwrap());
        let kept = load_at(&file).unwrap();
        assert_eq!(kept.tracks[kept.index].id, "20");

        // Та же гонка с выходом из аккаунта: старый снимок не должен вернуть удалённый файл.
        let guard = LOCK.writing.lock().unwrap();
        let before_forget = LOCK.latest.load(Ordering::Relaxed);
        LOCK.save_later(file.clone(), make_place(30));
        let del_file = file.clone();
        let forget = std::thread::spawn(move || LOCK.forget(&del_file));
        while LOCK.latest.load(Ordering::Relaxed) < before_forget + 2 {
            std::thread::yield_now();
        }
        drop(guard);
        forget.join().unwrap();
        drop(LOCK.writing.lock().unwrap());
        assert!(!file.exists());
    }
}
