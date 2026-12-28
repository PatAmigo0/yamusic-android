//! Ответы API на диске: страница, которую уже открывали, показывается сразу, пока едет свежая.

use reqwest::blocking::Request;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

/// Сколько места занимают все ответы. Лишнее удаляется, начиная с самых старых.
const LIMIT: u64 = 32 << 20;
/// Быстрое сжатие: JSON и на первой ступени уменьшается в разы.
const LEVEL: u8 = 1;

fn default_dir() -> PathBuf {
    crate::config::cache_dir().join("replies")
}

/// Забыть всё сохранённое: при выходе из аккаунта.
pub fn clear() {
    let _ = std::fs::remove_dir_all(default_dir());
}

/// Имя ответа. Токен входит в хэш, чтобы страницы одного аккаунта не попали другому.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplyKey(String);

impl ReplyKey {
    pub(crate) fn new(token: &str, request: &Request) -> Self {
        let body = request.body().and_then(|b| b.as_bytes()).unwrap_or_default();
        let mut hash = Sha256::new();
        for part in [token.as_bytes(), request.method().as_str().as_bytes(), request.url().as_str().as_bytes(), body] {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part);
        }
        Self(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ReplyStore {
    dir: PathBuf,
    limit: u64,
}

impl ReplyStore {
    pub(crate) fn open() -> Self {
        Self::at(default_dir(), LIMIT)
    }

    pub(crate) fn at(dir: PathBuf, limit: u64) -> Self {
        Self { dir, limit }
    }

    pub(crate) fn read(&self, key: &ReplyKey) -> Option<String> {
        let packed = std::fs::read(self.dir.join(&key.0)).ok()?;
        String::from_utf8(miniz_oxide::inflate::decompress_to_vec(&packed).ok()?).ok()
    }

    /// Кэш не обязателен: если записать не вышло, страница в следующий раз придёт из сети.
    pub(crate) fn write(&self, key: &ReplyKey, text: &str) {
        let packed = miniz_oxide::deflate::compress_to_vec(text.as_bytes(), LEVEL);
        if let Err(e) = self.replace(&self.dir.join(&key.0), &packed) {
            crate::config::log(format!("кэш страниц: {e}"));
        }
        self.trim();
    }

    /// Через соседний файл: читатель не увидит ответ, записанный наполовину.
    fn replace(&self, path: &Path, data: &[u8]) -> std::io::Result<()> {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        std::fs::create_dir_all(&self.dir)?;
        let part = path.with_extension(format!("{}.part", SERIAL.fetch_add(1, Ordering::Relaxed)));
        std::fs::write(&part, data)?;
        std::fs::rename(&part, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&part);
        })
    }

    fn trim(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                Some((meta.modified().ok()?, meta.len(), e.path()))
            })
            .collect();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        if total <= self.limit {
            return;
        }
        files.sort();
        for (_, len, path) in files {
            if total <= self.limit {
                break;
            }
            let _ = std::fs::remove_file(path);
            total -= len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            Self(std::env::temp_dir().join(format!("yamusic-replies-{name}-{}", std::process::id())))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn key(token: &str, body: &str) -> ReplyKey {
        let request = reqwest::blocking::Client::new().post("https://example.com/tracks").body(body.to_string()).build().unwrap();
        ReplyKey::new(token, &request)
    }

    #[test]
    fn reply_is_found_only_for_the_same_account_and_body() {
        let dir = TempDir::new("key");
        let store = ReplyStore::at(dir.0.clone(), LIMIT);
        store.write(&key("one", "ids=1"), "ответ");
        assert_eq!(store.read(&key("one", "ids=1")).as_deref(), Some("ответ"));
        assert_eq!(store.read(&key("two", "ids=1")), None);
        assert_eq!(store.read(&key("one", "ids=2")), None);
    }

    #[test]
    fn oldest_replies_leave_when_the_store_is_full() {
        let dir = TempDir::new("trim");
        // Один ответ занимает на диске несколько байт, в предел влезают не все.
        let store = ReplyStore::at(dir.0.clone(), 40);
        let keys: Vec<ReplyKey> = (0..8).map(|n| key("one", &n.to_string())).collect();
        for (n, k) in keys.iter().enumerate() {
            store.write(k, &format!("reply-{n}"));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let kept: Vec<bool> = keys.iter().map(|k| store.read(k).is_some()).collect();
        assert!(!kept[0] && kept[7], "{kept:?}");
        let size: u64 = std::fs::read_dir(&dir.0).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
        assert!(size <= 40, "{size}");
    }

    #[test]
    fn damaged_reply_reads_as_missing() {
        let dir = TempDir::new("damaged");
        let store = ReplyStore::at(dir.0.clone(), LIMIT);
        let k = key("one", "ids=1");
        store.write(&k, "ответ");
        std::fs::write(dir.0.join(&k.0), b"\xff\xff\xff").unwrap();
        assert_eq!(store.read(&k), None);
    }
}
