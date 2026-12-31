//! Скачивание треков в «Музыку» телефона, с тегами и обложкой, как на десктопе.

use crate::{sys, toast};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use yamusic_core::api::{self, Api, Track};
use yamusic_core::config::log;
use yamusic_core::data::save::{save_track, saved_file, Naming};

/// Кем подписан FLAC.
const VENDOR: &str = concat!("yamusic-rs ", env!("APP_VERSION"));

static BUSY: AtomicBool = AtomicBool::new(false);

/// `folder` пустой — файлы ложатся прямо в «Музыка/Яндекс Музыка».
pub fn start(api: Arc<Api>, folder: &Path, naming: Naming, tracks: Vec<Track>) {
    if tracks.is_empty() {
        return;
    }
    if !sys::storage_permission() {
        toast(tr!("Разрешите доступ к файлам и нажмите ещё раз"));
        return;
    }
    let Some(music) = sys::music_dir() else {
        toast(tr!("Не нашлась папка «Музыка»"));
        return;
    };
    if BUSY.swap(true, Ordering::SeqCst) {
        toast(tr!("Скачивание уже идёт"));
        return;
    }
    let dir = music.join("Яндекс Музыка").join(folder);
    let folder = folder.to_path_buf();
    // Lossless качаем, когда в настройках выбрано «Превосходное».
    let flac = api::QUALITY.load(Ordering::Relaxed) == 0;
    let total = tracks.len();
    toast(if total == 1 { tr!("Скачиваем трек").into() } else { tr!("Скачиваем {tracks}", tracks = yamusic_core::fmt::tracks_word(total as u64)) });
    std::thread::spawn(move || {
        // Папка своя и в кэше: в двух альбомах бывают файлы с одним именем.
        let tmp = sys::cache_base().join("downloads").join(&folder);
        let (mut ok, mut failed) = (0, 0);
        for t in &tracks {
            // Готовый файл в кэше значит, что прошлый перенос оборвался: в «Музыке» лежит его начало.
            let ready = saved_file(&tmp, t, naming);
            if ready.is_none() && saved_file(&dir, t, naming).is_some() {
                ok += 1;
                continue;
            }
            let file = ready.map_or_else(|| save_track(&api, &tmp, t, naming, flac, VENDOR, &AtomicBool::new(false)), Ok);
            // Не перенёсся, скажем, из-за нехватки места: копия в кэше только занимала бы его дальше.
            let moved = file.and_then(|file| move_to(&file, &dir).inspect_err(|_| drop(std::fs::remove_file(&file))));
            match moved {
                Ok(path) => {
                    sys::scan_file(&path);
                    ok += 1;
                }
                Err(e) => {
                    failed += 1;
                    log(format!("скачивание {}: {e}", t.id));
                }
            }
        }
        BUSY.store(false, Ordering::SeqCst);
        toast(match (total, failed) {
            (1, 0) => tr!("Трек сохранён в «Музыку»").into(),
            (1, _) => tr!("Не удалось скачать трек").into(),
            (_, 0) => tr!("Скачано {ok} из {total}", ok, total),
            _ => tr!("Скачано {ok} из {total}, не удалось {failed}", ok, total, failed),
        });
    });
}

/// Перенести готовый трек из кэша в «Музыку»: создать там .part Android 11+ не даёт.
fn move_to(file: &Path, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let dst = dir.join(file.file_name().ok_or("пустое имя файла")?);
    if std::fs::rename(file, &dst).is_err() {
        std::fs::copy(file, &dst).map_err(|e| {
            let _ = std::fs::remove_file(&dst);
            e.to_string()
        })?;
        let _ = std::fs::remove_file(file);
    }
    Ok(dst)
}
