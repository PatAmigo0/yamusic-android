//! Описания треков на диске, каждое под своим id: из сети едут только те, которых здесь ещё нет.
//!
//! Ответы сервера целиком для списков не годятся: один новый лайк сдвигает все пачки, и каждая
//! становится незнакомой.

use super::replies::{ReplyKey, ReplyStore};
use crate::api::Track;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

/// Через столько описание спрашивают снова: обложку или название могли поменять.
const FRESH: Duration = Duration::from_secs(7 * 24 * 3600);
/// Сколько отдельных корзин на диске: обновление пачки трогает только свои корзины, а не 20 000 треков.
const BUCKETS: usize = 32;
/// Предел треков в одной корзине: в сумме около 20 000.
const PER_BUCKET: usize = 625;

#[derive(Serialize, Deserialize)]
struct Kept {
    /// Когда пришло, в секундах от 1970 года.
    at: u64,
    track: Track,
}

fn bucket_of(id: &str) -> usize {
    let mut hash = 0x811c_9dc5u32;
    for &b in id.as_bytes() {
        hash = (hash ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    (hash as usize) % BUCKETS
}

pub(crate) struct TrackShelf<'a> {
    store: &'a ReplyStore,
    token: &'a str,
}

impl<'a> TrackShelf<'a> {
    pub(crate) fn new(store: &'a ReplyStore, token: &'a str) -> Self {
        Self { store, token }
    }

    fn key(&self, bucket: usize) -> ReplyKey {
        ReplyKey::named(self.token, &format!("tracks-{bucket:02x}"))
    }

    /// Все известные треки из `ids`, даже давние.
    pub(crate) fn known(&self, ids: &[String]) -> Vec<Track> {
        self.pick(ids, |_| true)
    }

    /// Треки из `ids`, которые незачем спрашивать снова.
    pub(crate) fn fresh(&self, ids: &[String]) -> Vec<Track> {
        let now = now();
        self.pick(ids, |kept| now.saturating_sub(kept.at) < FRESH.as_secs())
    }

    pub(crate) fn add(&self, tracks: &[Track]) {
        /// Две страницы, пришедшие вместе, не должны затереть друг друга.
        static WRITING: Mutex<()> = Mutex::new(());
        // Место в подкасте или книге меняется без нас: такие треки всегда берём у сервера.
        let mut by_bucket: HashMap<usize, Vec<&Track>> = HashMap::new();
        for t in tracks.iter().filter(|t| !t.remember_position && t.stream_progress.is_none()) {
            by_bucket.entry(bucket_of(&t.id)).or_default().push(t);
        }
        if by_bucket.is_empty() {
            return;
        }
        let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let at = now();
        for (bucket, batch) in by_bucket {
            let mut all = self.load_bucket(bucket);
            all.extend(batch.into_iter().map(|t| (t.id.clone(), Kept { at, track: t.clone() })));
            forget_oldest(&mut all, PER_BUCKET);
            if let Ok(text) = serde_json::to_string(&all) {
                self.store.write(&self.key(bucket), &text);
            }
        }
    }

    fn pick(&self, ids: &[String], is_wanted: impl Fn(&Kept) -> bool) -> Vec<Track> {
        let mut buckets: HashMap<usize, HashMap<String, Kept>> = HashMap::new();
        for id in ids {
            let b = bucket_of(id);
            buckets.entry(b).or_insert_with(|| self.load_bucket(b));
        }
        ids.iter()
            .filter_map(|id| buckets.get_mut(&bucket_of(id))?.remove(id).filter(&is_wanted))
            .map(|kept| kept.track)
            .collect()
    }

    /// Файл прошлой версии с другими полями читается как пустой: треки приедут заново.
    fn load_bucket(&self, bucket: usize) -> HashMap<String, Kept> {
        self.store.read(&self.key(bucket)).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }
}

fn forget_oldest(all: &mut HashMap<String, Kept>, most: usize) {
    if all.len() <= most {
        return;
    }
    let mut ages: Vec<_> = all.values().map(|kept| kept.at).collect();
    ages.sort_unstable_by(|a, b| b.cmp(a));
    let (oldest, mut room) = (ages[most - 1], most);
    // Сначала место занимают более новые, а ровесникам последнего достаётся остаток.
    room -= ages.iter().take_while(|&&at| at > oldest).count();
    all.retain(|_, kept| {
        kept.at > oldest || kept.at == oldest && room > 0 && {
            room -= 1;
            true
        }
    });
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |t| t.as_secs())
}

#[cfg(test)]
mod tests {
    use super::super::disk::{DiskCache, TempDir};
    use super::*;

    fn track(id: u32) -> Track {
        crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": id, "title": "t"}).clone())).unwrap()
    }

    fn ids(tracks: &[Track]) -> Vec<&str> {
        tracks.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn old_description_is_shown_but_asked_again() {
        let dir = TempDir::new("shelf-old");
        let store = ReplyStore::of(DiskCache::new(dir.0.clone(), 1 << 20));
        let shelf = TrackShelf::new(&store, "one");
        let old = now() - FRESH.as_secs() - 1;
        for (id, at) in [("1", old), ("2", now())] {
            let b = bucket_of(id);
            let mut map = shelf.load_bucket(b);
            map.insert(id.into(), Kept { at, track: track(id.parse().unwrap()) });
            store.write(&shelf.key(b), &serde_json::to_string(&map).unwrap());
        }
        let asked = ["2".to_string(), "1".into(), "3".into()];
        assert_eq!(ids(&shelf.known(&asked)), ["2", "1"]);
        assert_eq!(ids(&shelf.fresh(&asked)), ["2"]);
        assert!(TrackShelf::new(&store, "two").known(&asked).is_empty(), "чужой аккаунт");
    }

    #[test]
    fn adding_one_track_writes_only_its_bucket() {
        let dir = TempDir::new("shelf-bucket");
        let store = ReplyStore::of(DiskCache::new(dir.0.clone(), 1 << 20));
        let shelf = TrackShelf::new(&store, "one");
        shelf.add(&[track(42)]);
        let files = std::fs::read_dir(&dir.0).unwrap().count();
        assert_eq!(files, 1);
        assert_eq!(ids(&shelf.fresh(&["42".into()])), ["42"]);
    }

    #[test]
    fn place_in_a_podcast_always_comes_from_the_server() {
        let dir = TempDir::new("shelf-podcast");
        let store = ReplyStore::of(DiskCache::new(dir.0.clone(), 1 << 20));
        let shelf = TrackShelf::new(&store, "one");
        let mut podcast = track(1);
        podcast.remember_position = true;
        shelf.add(&[podcast, track(2)]);
        assert_eq!(ids(&shelf.known(&["1".to_string(), "2".into()])), ["2"]);
    }

    #[test]
    fn the_oldest_leave_a_full_shelf() {
        let mut all: HashMap<_, _> = (0..10).map(|i| (i.to_string(), Kept { at: u64::from(i / 2), track: track(i) })).collect();
        forget_oldest(&mut all, 5);
        assert_eq!(all.len(), 5);
        assert!((6..10).all(|i| all.contains_key(&i.to_string())));
    }
}
