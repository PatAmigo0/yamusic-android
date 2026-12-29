//! Ответы API на диске: страница, которую уже открывали, показывается сразу, пока едет свежая.

use super::disk::{file_name, DiskCache};
use reqwest::blocking::Request;
use std::sync::OnceLock;

/// Сколько места занимают все ответы.
const LIMIT: u64 = 32 << 20;
/// Быстрое сжатие: JSON и на первой ступени уменьшается в разы.
const LEVEL: u8 = 1;

fn cache() -> &'static DiskCache {
    static CACHE: OnceLock<DiskCache> = OnceLock::new();
    CACHE.get_or_init(|| DiskCache::new(crate::config::cache_dir().join("replies"), LIMIT))
}

/// Забыть всё сохранённое: при выходе из аккаунта.
pub fn clear() {
    cache().clear();
}

/// Имя ответа. Токен входит в хэш, чтобы страницы одного аккаунта не попали другому.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplyKey(String);

impl ReplyKey {
    pub(crate) fn new(token: &str, request: &Request) -> Self {
        let body = request.body().and_then(|b| b.as_bytes()).unwrap_or_default();
        Self(file_name(&[token.as_bytes(), request.method().as_str().as_bytes(), request.url().as_str().as_bytes(), body]))
    }

    /// Имя того, что собрано не из одного ответа.
    pub(crate) fn named(token: &str, name: &str) -> Self {
        Self(file_name(&[token.as_bytes(), name.as_bytes()]))
    }
}

/// Ответы, которые запоминает и отдаёт один клиент API.
#[derive(Clone)]
pub(crate) struct ReplyStore {
    cache: DiskCache,
    epoch: u64,
}

impl ReplyStore {
    pub(crate) fn open() -> Self {
        Self::of(cache().clone())
    }

    pub(crate) fn of(cache: DiskCache) -> Self {
        Self { epoch: cache.epoch(), cache }
    }

    pub(crate) fn read(&self, key: &ReplyKey) -> Option<String> {
        let packed = self.cache.read(&key.0)?;
        String::from_utf8(miniz_oxide::inflate::decompress_to_vec(&packed).ok()?).ok()
    }

    pub(crate) fn write(&self, key: &ReplyKey, text: &str) {
        self.cache.write(&key.0, &miniz_oxide::deflate::compress_to_vec(text.as_bytes(), LEVEL), self.epoch);
    }
}

#[cfg(test)]
mod tests {
    use super::super::disk::TempDir;
    use super::*;

    fn key(token: &str, body: &str) -> ReplyKey {
        let request = reqwest::blocking::Client::new().post("https://example.com/tracks").body(body.to_string()).build().unwrap();
        ReplyKey::new(token, &request)
    }

    #[test]
    fn reply_is_found_only_for_the_same_account_and_body() {
        let dir = TempDir::new("replies-key");
        let store = ReplyStore::of(DiskCache::new(dir.0.clone(), LIMIT));
        store.write(&key("one", "ids=1"), "ответ");
        assert_eq!(store.read(&key("one", "ids=1")).as_deref(), Some("ответ"));
        assert_eq!(store.read(&key("two", "ids=1")), None);
        assert_eq!(store.read(&key("one", "ids=2")), None);
    }

    #[test]
    fn damaged_reply_reads_as_missing() {
        let dir = TempDir::new("replies-damaged");
        let store = ReplyStore::of(DiskCache::new(dir.0.clone(), LIMIT));
        let k = key("one", "ids=1");
        store.write(&k, "ответ");
        std::fs::write(dir.0.join(&k.0), b"\xff\xff\xff").unwrap();
        assert_eq!(store.read(&k), None);
    }
}
