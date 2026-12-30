//! Сохранение трека в файл с тегами: общее для десктопа и Android.

use crate::api::client::Partial;
use crate::api::{Api, Track, STOPPED};
use crate::config::log;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Файловая система берёт имена до 255 байт; запас на самое длинное окончание, `.tagged.part`.
const MAX_NAME_BYTES: usize = 240;

/// Имя файла или папки, которое Windows точно примет: без запрещённых и управляющих
/// символов, без точки и пробела в конце, не зарезервированное (CON, NUL, COM1…), не длиннее `max`.
pub fn file_name_max(s: &str, max: usize) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || (c as u32) < 0x20 { '_' } else { c })
        .collect();
    if out.chars().count() > max {
        out = out.chars().take(max).collect();
    }
    out.truncate(out.floor_char_boundary(MAX_NAME_BYTES));
    let out = out.trim_end_matches(['.', ' ']).trim_start().to_string();
    if out.is_empty() {
        return "_".into();
    }
    let stem = out.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        format!("_{out}")
    } else {
        out
    }
}

/// Расширение по первым байтам: mp3, AAC (ADTS), MP4 или FLAC.
pub fn audio_ext(b: &[u8]) -> &'static str {
    match b {
        [b'I', b'D', b'3', ..] => "mp3",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "m4a",
        [b'f', b'L', b'a', b'C', ..] => "flac",
        [0xFF, x, ..] if x & 0xF6 == 0xF0 => "aac",
        _ => "mp3",
    }
}

/// Как называть файл трека.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Naming {
    /// «Исполнитель - Название».
    Plain,
    /// «01 - Исполнитель - Название» по номеру трека в альбоме.
    Numbered,
}

/// «Название (Remix)»: без версии разные записи одного трека получили бы одно имя.
fn full_title(t: &Track) -> String {
    if t.version.is_empty() { t.title.clone() } else { format!("{} ({})", t.title, t.version) }
}

/// Имя, которое файлу давали раньше. Версии в нём не было, поэтому ремикс по нему не узнать.
fn old_stem(t: &Track) -> Option<String> {
    t.version.is_empty().then(|| file_name_max(&format!("{} — {}", t.artists, t.title), 120))
}

pub fn track_file_stem(t: &Track, naming: Naming) -> String {
    let name = format!("{} - {}", t.artists, full_title(t));
    match (naming, t.position) {
        (Naming::Numbered, Some(n)) => file_name_max(&format!("{n:02} - {name}"), 120),
        _ => file_name_max(&name, 120),
    }
}

/// Папка списка внутри папки загрузок: альбом ложится в «Исполнитель/Альбом» с номерами треков.
pub fn list_dir(album_artist: Option<&str>, title: &str) -> (std::path::PathBuf, Naming) {
    match album_artist.filter(|a| !a.is_empty()) {
        Some(a) => (std::path::Path::new(&file_name_max(a, 100)).join(file_name_max(title, 100)), Naming::Numbered),
        None => (file_name_max(title, 100).into(), Naming::Plain),
    }
}

/// Уже скачанный трек: готовый файл (не `.part`) с ненулевым размером.
pub fn saved_file(dir: &std::path::Path, t: &Track, naming: Naming) -> Option<std::path::PathBuf> {
    // Загрузки со старым именем через длинное тире второй раз не качаем.
    [Some(track_file_stem(t, naming)), old_stem(t)].iter().flatten().find_map(|stem| {
        ["mp3", "m4a", "aac", "flac"]
            .iter()
            .map(|e| dir.join(format!("{stem}.{e}")))
            .find(|path| std::fs::metadata(path).is_ok_and(|m| m.len() > 0))
    })
}

/// Имена (без расширения, в нижнем регистре) уже скачанных непустых аудиофайлов в папке.
pub fn saved_stems(dir: &std::path::Path) -> std::collections::HashSet<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Default::default() };
    rd.flatten()
        .filter_map(|e| {
            let p = e.path();
            let ext = p.extension()?.to_str()?.to_ascii_lowercase();
            if !matches!(ext.as_str(), "mp3" | "m4a" | "aac" | "flac") {
                return None;
            }
            if !e.metadata().is_ok_and(|m| m.len() > 0) {
                return None;
            }
            Some(p.file_stem()?.to_str()?.to_lowercase())
        })
        .collect()
}

/// Есть ли трек среди заранее прочитанных `saved_stems`.
pub fn is_saved_in(stems: &std::collections::HashSet<String>, t: &Track, naming: Naming) -> bool {
    if stems.is_empty() {
        return false;
    }
    stems.contains(&track_file_stem(t, naming).to_lowercase())
        || old_stem(t).is_some_and(|stem| stems.contains(&stem.to_lowercase()))
}

/// Сколько раз пробовать скачать один трек.
const ATTEMPTS: u64 = 3;

/// Файл, который ещё не готов: не дошёл до своего имени, значит, удаляется.
struct Draft(std::path::PathBuf);

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Скачать трек: сначала в `.part`, теги — в mp3 и FLAC, и только после этого переименовать в
/// готовое имя. Обрыв оставит лишь `.part`, который следующая попытка перезапишет.
/// Скачать трек в `dir`. Поднятый `stop` прерывает загрузку, недокачанный файл удаляется.
pub fn save_track(api: &Api, dir: &std::path::Path, t: &Track, naming: Naming, flac: bool, vendor: &str, stop: &AtomicBool) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let stem = track_file_stem(t, naming);
    let part = dir.join(format!("{stem}.part"));
    let _draft = Draft(part.clone());
    let mut partial = Partial::default();
    let mut last = String::new();
    let mp3 = || {
        // Без «Скачивать в FLAC» файл — mp3, даже если плеер играет lossless.
        let quality = crate::api::QUALITY.load(Ordering::Relaxed);
        api.mp3_url(&t.id, quality, &|| stop.load(Ordering::Relaxed)).map(|link| link.url)
    };
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(2 * attempt));
        }
        let url = || {
            if flac {
                match api.flac_url(&t.id) {
                    Ok(Some(u)) => return Ok(u),
                    Ok(None) => {}
                    // Сервер занят: FLAC ещё может прийти. MP3 вместо него берём, когда попытки вышли.
                    Err(e) if attempt + 1 < ATTEMPTS && crate::api::is_temporary(&e) => return Err(e),
                    Err(e) => log(format!("flac {}: {e}", t.id)),
                }
            }
            mp3()
        };
        let size = match url() {
            Ok(link) => api.download_to(&link, &part, &mut partial, stop),
            // Ни вход, ни сам трек за следующие секунды не появятся.
            Err(e) if crate::api::is_auth_error(&e) || !crate::api::is_temporary(&e) => return Err(e),
            Err(e) => Err(e),
        };
        match size {
            Ok(n) if n > 0 => {
                last.clear();
                break;
            }
            Ok(_) => last = "пустой файл".into(),
            Err(e) => last = e,
        }
        if stop.load(Ordering::Relaxed) {
            last = STOPPED.into();
            break;
        }
    }
    if !last.is_empty() && flac && !stop.load(Ordering::Relaxed) {
        log(format!("flac {}: {last}, берём mp3", t.id));
        last = mp3().and_then(|link| api.download_to(&link, &part, &mut partial, stop)).err().unwrap_or_default();
    }
    if !last.is_empty() {
        return Err(last);
    }
    let finish = || -> Result<std::path::PathBuf, String> {
        let mut head = [0u8; 16];
        {
            use std::io::Read as _;
            let mut f = std::fs::File::open(&part).map_err(|e| e.to_string())?;
            let n = f.read(&mut head).map_err(|e| e.to_string())?;
            if n < head.len() {
                return Err("файл слишком короткий".into());
            }
        }
        // Публичный Wi-Fi вместо трека присылает свою страницу, и тоже с кодом 200.
        let text = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&head).trim_ascii_start();
        if matches!(text.first(), None | Some(b'<' | b'{')) {
            return Err("вместо трека пришла веб-страница".into());
        }
        let ext = audio_ext(&head);
        let path = dir.join(format!("{stem}.{ext}"));
        let remux = flac && ext == "m4a";
        let title = full_title(t);
        let cover = if matches!(ext, "mp3" | "flac") || remux {
            t.cover_url(400).and_then(|u| api.fetch_bytes(&u).ok()).filter(|c| super::tags::is_cover(c))
        } else {
            None
        };
        let tags = super::tags::Tags { title: &title, artist: &t.artists, album: &t.album_title, year: t.year, track: t.position, cover: cover.as_deref() };
        if remux {
            let path = dir.join(format!("{stem}.flac"));
            let tmp = dir.join(format!("{stem}.flac.part"));
            let _draft = Draft(tmp.clone());
            match crate::audio::flac::from_mp4(&part, &tmp, super::tags::flac_blocks(&tags, vendor)) {
                Ok(()) => {
                    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
                    return Ok(path);
                }
                // Не разобрали MP4 — сохраним как .m4a, FLAC в нём тоже играется.
                Err(e) => log(format!("flac {}: {e}", t.id)),
            }
        }
        if ext == "flac" {
            let tagged = dir.join(format!("{stem}.tagged.part"));
            let _draft = Draft(tagged.clone());
            match crate::audio::flac::retag(&part, &tagged, super::tags::flac_blocks(&tags, vendor)) {
                Ok(()) => {
                    std::fs::rename(&tagged, &path).map_err(|e| e.to_string())?;
                    return Ok(path);
                }
                Err(e) => log(format!("flac retag {}: {e}", t.id)),
            }
        }
        if ext == "mp3" {
            let tag = super::tags::id3(&tags);
            let tagged = dir.join(format!("{stem}.tagged.part"));
            let _draft = Draft(tagged.clone());
            {
                use std::io::{Read as _, Seek as _, Write as _};
                let mut src = std::fs::File::open(&part).map_err(|e| e.to_string())?;
                let mut probe = vec![0u8; 10];
                let _ = src.read(&mut probe);
                let skip = super::tags::existing_id3_len(&probe) as u64;
                if skip >= src.metadata().map_err(|e| e.to_string())?.len() {
                    return Err("в файле нет звука".into());
                }
                src.seek(std::io::SeekFrom::Start(skip)).map_err(|e| e.to_string())?;
                let mut out = std::fs::File::create(&tagged).map_err(|e| e.to_string())?;
                out.write_all(&tag).map_err(|e| e.to_string())?;
                std::io::copy(&mut src, &mut out).map_err(|e| e.to_string())?;
                out.sync_all().map_err(|e| e.to_string())?;
            }
            std::fs::rename(&tagged, &path).map_err(|e| e.to_string())?;
        } else {
            std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
        }
        Ok(path)
    };
    finish()
}

#[cfg(test)]
#[test]
fn album_goes_to_artist_folder() {
    use std::path::Path;
    assert_eq!(list_dir(Some("AC/DC"), "Back in Black"), (Path::new("AC_DC").join("Back in Black"), Naming::Numbered));
    assert_eq!(list_dir(Some(""), "Мне нравится"), ("Мне нравится".into(), Naming::Plain));
    assert_eq!(list_dir(None, "Плейлист: лучшее"), ("Плейлист_ лучшее".into(), Naming::Plain));
}

#[cfg(test)]
#[test]
fn saved_stems_matches_plain_and_legacy_dash() {
    let dir = std::env::temp_dir().join(format!("yamusic-save-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Perfume - Electro World.mp3"), b"ID3").unwrap();
    std::fs::write(dir.join("Old — Track.flac"), b"fLaC").unwrap();
    std::fs::write(dir.join("Empty - Song.mp3"), b"").unwrap();
    std::fs::write(dir.join("Pending - Song.part"), b"123").unwrap();

    let stems = saved_stems(&dir);
    let mk = |artists: &str, title: &str| {
        crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": "1", "title": title, "artists": [{"name": artists}]}).clone())).unwrap()
    };
    assert!(is_saved_in(&stems, &mk("Perfume", "Electro World"), Naming::Plain));
    assert!(is_saved_in(&stems, &mk("Old", "Track"), Naming::Plain));
    assert!(!is_saved_in(&stems, &mk("Empty", "Song"), Naming::Plain));
    assert!(!is_saved_in(&stems, &mk("Pending", "Song"), Naming::Plain));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(test)]
#[test]
fn long_names_fit_the_file_system_and_versions_differ() {
    let mk = |title: &str, version: &str| {
        let t = serde_json::json!({"id": "1", "title": title, "version": version, "artists": [{"name": "Кино"}]});
        crate::api::parse_track(crate::api::json::tree(t.clone())).unwrap()
    };
    let stem = track_file_stem(&mk(&"夜".repeat(300), ""), Naming::Plain);
    assert!(stem.len() <= 255 - ".tagged.part".len() && stem.ends_with('夜'), "{}", stem.len());
    assert_ne!(track_file_stem(&mk("Группа крови", ""), Naming::Plain), track_file_stem(&mk("Группа крови", "Remix"), Naming::Plain));
}

/// Без входа трек не скачается ни со второго раза, ни с третьего.
#[cfg(test)]
#[test]
fn a_lasting_refusal_is_not_waited_out() {
    use std::io::{Read, Write};
    let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let api = Api::local_server(format!("http://{}", server.local_addr().unwrap()));
    std::thread::spawn(move || {
        for client in server.incoming() {
            let mut client = client.unwrap();
            let _ = client.read(&mut [0u8; 4096]);
            let _ = client.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        }
    });
    let track = crate::api::parse_track(crate::api::json::tree(serde_json::json!({"id": "7", "title": "T"}))).unwrap();
    let dir = std::env::temp_dir().join(format!("yamusic-refused-{}", std::process::id()));
    let since = std::time::Instant::now();
    let refused = save_track(&api, &dir, &track, Naming::Plain, false, "test", &AtomicBool::new(false)).unwrap_err();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(crate::api::is_auth_error(&refused), "{refused}");
    assert!(since.elapsed() < Duration::from_secs(2), "ждали {:?}", since.elapsed());
}
