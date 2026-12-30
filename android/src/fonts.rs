//! Семейства «YS Text», «YS Display» и «YS Music Headline» доступны в Slint по имени.

use slint::fontique_012::fontique::Blob;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use yamusic_core::config::cache_dir;
use yamusic_core::data::assets;

/// Подключить скачанные шрифты, каждый один раз. Возвращает, все ли на месте.
pub fn register() -> bool {
    thread_local! {
        static DONE: RefCell<HashSet<PathBuf>> = RefCell::default();
    }
    let mut collection = slint::fontique_012::shared_collection();
    DONE.with_borrow_mut(|done| {
        for file in assets::font_files().filter(|file| !done.contains(file)).collect::<Vec<_>>() {
            if let Some(font) = map(&file) {
                collection.register_fonts(font, None);
                done.insert(file);
            }
        }
        assets::font_files().all(|file| done.contains(&file))
    })
}

fn map(path: &Path) -> Option<Blob<u8>> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() == 0 {
        return None;
    }
    // SAFETY: файл пишется через `replace_file` (новый inode и rename) и после не меняется;
    // удаление файла из кэша снимает лишь имя в каталоге, отображённый inode остаётся неизменным.
    let map = unsafe { memmap2::Mmap::map(&file).ok()? };
    Some(Blob::new(std::sync::Arc::new(map)))
}

/// Убрать то, что прежние версии брали из установленной Яндекс Музыки и держали в других папках.
pub fn sweep() {
    let Ok(entries) = std::fs::read_dir(cache_dir()) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with("fonts-") || name == "assets" {
            let _ = std::fs::remove_dir_all(entry.path());
        } else if name.starts_with("wave-") && name.ends_with(".frag") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
