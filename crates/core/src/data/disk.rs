//! Папка с файлами под общим пределом: лишнее удаляется, начиная с давно не нужного.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Как часто обновлять время файла, который читают: писать на каждое чтение незачем.
const TOUCH_EVERY: Duration = Duration::from_secs(24 * 3600);

/// Имя файла: хэш частей ключа, границы между частями значимы.
pub(crate) fn file_name(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone)]
pub(crate) struct DiskCache(Arc<Inner>);

struct Inner {
    dir: PathBuf,
    limit: u64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Растёт при очистке: ответ на запрос, отправленный до неё, на диск уже не попадёт.
    epoch: u64,
    /// Сколько байтов на диске; до первой записи неизвестно.
    total: Option<u64>,
}

impl DiskCache {
    pub(crate) fn new(dir: PathBuf, limit: u64) -> Self {
        // Очистка, которую прервало закрытие приложения.
        for old in Self::cleared(&dir) {
            let _ = std::fs::remove_dir_all(old);
        }
        Self(Arc::new(Inner { dir, limit, state: Mutex::default() }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.state().epoch
    }

    pub(crate) fn read(&self, name: &str) -> Option<Vec<u8>> {
        let path = self.0.dir.join(name);
        let data = std::fs::read(&path).ok()?;
        let old = path.metadata().and_then(|m| m.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|age| age > TOUCH_EVERY));
        if old {
            let _ = std::fs::File::options().write(true).open(&path).and_then(|f| f.set_modified(SystemTime::now()));
        }
        Some(data)
    }

    /// Кэш не обязателен: не записалось, значит, в следующий раз данные придут из сети.
    pub(crate) fn write(&self, name: &str, data: &[u8], epoch: u64) {
        let mut state = self.state();
        if state.epoch != epoch {
            return;
        }
        let path = self.0.dir.join(name);
        let before = path.metadata().map_or(0, |m| m.len());
        if let Err(e) = self.replace(&path, data) {
            return crate::config::log(format!("кэш {}: {e}", self.0.dir.display()));
        }
        let total = match state.total {
            Some(total) => (total + data.len() as u64).saturating_sub(before),
            None => self.files().iter().map(|f| f.1).sum(),
        };
        state.total = Some(if total > self.0.limit { self.trim() } else { total });
    }

    pub(crate) fn clear(&self) {
        let mut state = self.state();
        state.epoch += 1;
        state.total = None;
        // Папка исчезает сразу, а удаление тысяч файлов никого не задерживает.
        let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |t| t.as_nanos());
        let old = self.0.dir.with_extension(format!("old{stamp}-{}", state.epoch));
        match std::fs::rename(&self.0.dir, &old) {
            Ok(()) => drop(std::thread::spawn(move || std::fs::remove_dir_all(old))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Чужие ответы не должны пережить выход из аккаунта.
            Err(_) => drop(std::fs::remove_dir_all(&self.0.dir)),
        }
    }

    /// Папки прежних очисток рядом с кэшем.
    fn cleared(dir: &Path) -> Vec<PathBuf> {
        let Some((parent, name)) = dir.parent().zip(dir.file_stem()) else { return Vec::new() };
        let prefix = format!("{}.old", name.to_string_lossy());
        let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
        entries.filter(|e| e.file_name().to_string_lossy().starts_with(&prefix)).map(|e| e.path()).collect()
    }

    /// Через соседний файл: читатель не увидит данные, записанные наполовину.
    fn replace(&self, path: &Path, data: &[u8]) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.0.dir)?;
        let part = path.with_extension("part");
        std::fs::write(&part, data).and_then(|()| std::fs::rename(&part, path)).inspect_err(|_| {
            let _ = std::fs::remove_file(&part);
        })
    }

    fn files(&self) -> Vec<(SystemTime, u64, PathBuf)> {
        let entries = std::fs::read_dir(&self.0.dir).into_iter().flatten().flatten();
        entries
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                Some((meta.modified().ok()?, meta.len(), e.path()))
            })
            .collect()
    }

    /// Освобождает четверть предела, чтобы не перебирать папку на каждую запись. Возвращает остаток.
    fn trim(&self) -> u64 {
        let mut files = self.files();
        files.sort();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        for (_, len, path) in files {
            if total <= self.0.limit / 4 * 3 {
                break;
            }
            if std::fs::remove_file(path).is_ok() {
                total -= len;
            }
        }
        total
    }
}

/// Папка, которая исчезает вместе с тестом.
#[cfg(test)]
pub(crate) struct TempDir(pub PathBuf);

#[cfg(test)]
impl TempDir {
    pub(crate) fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!("yamusic-{name}-{}", std::process::id())))
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oldest_files_leave_when_the_folder_is_full() {
        let dir = TempDir::new("disk-trim");
        let cache = DiskCache::new(dir.0.clone(), 100);
        for n in 0..12 {
            cache.write(&n.to_string(), &[n; 20], cache.epoch());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(cache.read("0").is_none());
        assert_eq!(cache.read("11").as_deref(), Some(&[11u8; 20][..]));
        assert!(cache.files().iter().map(|f| f.1).sum::<u64>() <= 100);
    }

    #[test]
    fn write_that_started_before_clear_is_dropped() {
        let dir = TempDir::new("disk-clear");
        let cache = DiskCache::new(dir.0.clone(), 100);
        let before = cache.epoch();
        cache.write("kept", b"1", before);
        cache.clear();
        cache.write("late", b"2", before);
        assert!(cache.read("kept").is_none() && cache.read("late").is_none());
        cache.write("new", b"3", cache.epoch());
        assert_eq!(cache.read("new").as_deref(), Some(&b"3"[..]));
    }

    #[test]
    fn folders_left_by_an_interrupted_cleanup_are_swept() {
        let dir = TempDir::new("disk-sweep");
        let cache = DiskCache::new(dir.0.clone(), 100);
        cache.write("kept", b"1", cache.epoch());
        let left = ["old1", "old2", "old17-3"].map(|ext| dir.0.with_extension(ext));
        left.iter().for_each(|path| std::fs::create_dir_all(path.join("x")).unwrap());
        let cache = DiskCache::new(dir.0.clone(), 100);
        assert!(left.iter().all(|path| !path.exists()));
        assert!(cache.read("kept").is_some());
    }

    #[test]
    fn key_parts_do_not_run_together() {
        assert_ne!(file_name(&[b"ab", b"c"]), file_name(&[b"a", b"bc"]));
    }
}
