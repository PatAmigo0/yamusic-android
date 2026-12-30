//! Шрифты и иконки. В репозитории их нет: один раз скачиваются с открытых адресов Яндекса в кэш
//! (`config::cache_dir`) и дальше читаются оттуда.

use crate::config::{log, replace_file};
use std::collections::HashMap;
use std::path::PathBuf;

/// Имя файла в кэше и откуда он берётся.
const FONTS: &[(&str, &str)] = &[
    ("YSText-Regular.ttf", "https://music.yandex.ru/fonts/YSText-Regular.woff"),
    ("YSText-Medium.ttf", "https://music.yandex.ru/fonts/YSText-Medium.woff"),
    ("YSText-Bold.ttf", "https://music.yandex.ru/fonts/YSText-Bold.woff"),
    ("YSMusic-HeadlineBold.ttf", "https://music.yandex.ru/fonts/YSMusic-HeadlineBold.woff"),
    ("YSDisplay-Medium.ttf", "https://yastatic.net/s3/home/fonts/ys/1/display-medium.woff"),
    ("YSDisplay-Bold.ttf", "https://yastatic.net/s3/home/fonts/ys/1/display-bold.woff"),
];
const SPRITE: &str = "https://music.yandex.ru/icons/sprite.svg";
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Папка шрифтов в кэше.
const FONTS_DIR: &str = "fonts";

/// Файлы шрифтов, часть из них может быть ещё не скачана.
pub fn font_files() -> impl Iterator<Item = PathBuf> {
    let dir = crate::config::cache_dir().join(FONTS_DIR);
    FONTS.iter().map(move |(name, _)| dir.join(name))
}

fn sprite_file() -> PathBuf {
    crate::config::cache_dir().join("icons.svg")
}

/// Все ли шрифты на месте. Содержимое проверено ещё при скачивании.
pub fn has_fonts() -> bool {
    font_files().all(|file| file.metadata().is_ok_and(|m| m.len() > 0))
}

/// Скачать недостающее, все файлы сразу. Возвращает, всё ли теперь на месте.
pub fn download() -> bool {
    std::thread::scope(|scope| {
        let fonts = font_files().zip(FONTS).filter(|(file, _)| !file.exists());
        for (file, (_, url)) in fonts {
            scope.spawn(move || save(file, url, woff_to_sfnt));
        }
        if Sprite::saved().is_none() {
            scope.spawn(|| save(sprite_file(), SPRITE, |bytes| is_sprite(bytes).then(|| bytes.to_vec())));
        }
    });
    has_fonts() && Sprite::saved().is_some()
}

/// `unpack` отсеивает чужое: публичный Wi-Fi отвечает своей страницей с кодом 200.
fn save(file: PathBuf, url: &str, unpack: impl Fn(&[u8]) -> Option<Vec<u8>>) {
    let get = || -> Result<(), String> {
        let resp = crate::api::client::http().get(url).timeout(TIMEOUT).send().and_then(|r| r.error_for_status());
        let bytes = resp.and_then(|r| r.bytes()).map_err(|e| crate::config::chain(&e))?;
        let data = unpack(&bytes).ok_or("неожиданный ответ")?;
        file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| replace_file(&file, &data)).map_err(|e| e.to_string())
    };
    if let Err(e) = get() {
        log(format!("{url}: {e}"));
    }
}

/// Спрайт, а не страница со своим логотипом внутри.
fn is_sprite(bytes: &[u8]) -> bool {
    let head = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes).trim_ascii_start();
    (head.starts_with(b"<svg") || head.starts_with(b"<?xml")) && bytes.windows(7).any(|w| w == b"<symbol")
}

/// WOFF 1.0 → обычный sfnt (TTF/OTF), который понимает fontique.
fn woff_to_sfnt(w: &[u8]) -> Option<Vec<u8>> {
    let be32 = |i: usize| -> Option<u32> { Some(u32::from_be_bytes(w.get(i..i + 4)?.try_into().ok()?)) };
    let be16 = |i: usize| -> Option<u16> { Some(u16::from_be_bytes(w.get(i..i + 2)?.try_into().ok()?)) };
    if w.get(0..4)? != b"wOFF" {
        return None;
    }
    let flavor = be32(4)?;
    let n = be16(12)? as usize;
    if n == 0 {
        return None;
    }
    let mut tables = Vec::with_capacity(n);
    for i in 0..n {
        let e = 44 + i * 20;
        let (tag, off, comp, orig, sum) = (be32(e)?, be32(e + 4)? as usize, be32(e + 8)? as usize, be32(e + 12)? as usize, be32(e + 16)?);
        let raw = w.get(off..off.checked_add(comp)?)?;
        let data = if comp < orig { miniz_oxide::inflate::decompress_to_vec_zlib(raw).ok()? } else { raw.to_vec() };
        tables.push((tag, sum, data));
    }
    let mut pow = 1;
    let mut log2 = 0u16;
    while pow * 2 <= n {
        pow *= 2;
        log2 += 1;
    }
    let mut out = Vec::new();
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&((pow * 16) as u16).to_be_bytes());
    out.extend_from_slice(&log2.to_be_bytes());
    out.extend_from_slice(&((n * 16 - pow * 16) as u16).to_be_bytes());
    let mut offset = 12 + n * 16;
    for (tag, sum, data) in &tables {
        out.extend_from_slice(&tag.to_be_bytes());
        out.extend_from_slice(&sum.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, _, data) in &tables {
        out.extend_from_slice(data);
        out.resize((out.len() + 3) & !3, 0);
    }
    Some(out)
}

/// Символы спрайта как отдельные SVG. `currentColor` становится белым, цвет задаёт `colorize` в Slint.
pub struct Sprite {
    src: String,
    /// Где в `src` начинается элемент с таким `id`.
    places: HashMap<Box<str>, usize>,
}

impl Sprite {
    /// Уже скачанный спрайт.
    pub fn saved() -> Option<Sprite> {
        let bytes = std::fs::read(sprite_file()).ok().filter(|bytes| is_sprite(bytes))?;
        Some(Sprite::new(String::from_utf8(bytes).ok()?))
    }

    fn new(src: String) -> Sprite {
        const ID: &str = " id=\"";
        let place = |(at, _): (usize, &str)| {
            let id = src[at + ID.len()..].split('"').next()?;
            Some((id.into(), src[..at].rfind('<')?))
        };
        let places = src.match_indices(ID).filter_map(place).collect();
        Sprite { src, places }
    }

    fn element_by_id(&self, id: &str) -> Option<&str> {
        let start = *self.places.get(id)?;
        let tag = self.src[start + 1..].split(|c: char| !c.is_alphanumeric()).next()?;
        let close = format!("</{tag}>");
        let head_end = start + self.src[start..].find('>')?;
        if self.src[..=head_end].ends_with("/>") {
            return Some(&self.src[start..=head_end]);
        }
        let end = head_end + self.src[head_end..].find(&close)? + close.len();
        Some(&self.src[start..end])
    }

    pub fn svg(&self, id: &str, vars: &HashMap<&str, &str>) -> Option<String> {
        let sym = self.element_by_id(id)?;
        if !sym.starts_with("<symbol") {
            return None;
        }
        let head_end = sym.find('>')?;
        let head = &sym[..head_end];
        let view_box = head.split("viewBox=\"").nth(1)?.split('"').next()?;
        let body = sym[head_end + 1..].strip_suffix("</symbol>")?;
        let mut defs = String::new();
        for part in body.split("url(#").skip(1) {
            let rid = part.split(')').next().unwrap_or("");
            if !body.contains(&format!("id=\"{rid}\"")) {
                if let Some(el) = self.element_by_id(rid) {
                    defs.push_str(el);
                }
            }
        }
        let mut body = body.replace("currentColor", vars.get("currentColor").copied().unwrap_or("#fff"));
        while let Some(at) = body.find("var(--") {
            let end = at + body[at..].find(')')?;
            let inner = &body[at + 4..end];
            let (name, fallback) = inner.split_once(',').unwrap_or((inner, "#000"));
            let value = vars.get(name.trim()).copied().unwrap_or(fallback.trim()).to_string();
            body.replace_range(at..=end, &value);
        }
        // Заливка корня — как у символа: без атрибута путь заливается чёрным, как в браузере.
        let fill = if head.contains("fill=\"none\"") { " fill=\"none\"" } else { "" };
        Some(format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{view_box}\"{fill}><defs>{defs}</defs>{body}</svg>"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_a_public_wifi_is_neither_a_font_nor_a_sprite() {
        let page = b"<!DOCTYPE html><html><svg><symbol id=\"logo\"/></svg></html>";
        assert!(!is_sprite(page));
        assert!(woff_to_sfnt(page).is_none());
        assert!(is_sprite(b"\xEF\xBB\xBF <svg><symbol id=\"a\"/></svg>"));
    }

    #[test]
    fn sprite_svg_rejects_self_closing_and_non_symbol_without_panicking() {
        let sprite = Sprite::new(
            concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg">"#,
                r#"<symbol id="empty" viewBox="0 0 24 24"/>"#,
                r#"<path id="not_sym" viewBox="0 0 24 24" d="M0 0"></path>"#,
                r#"<symbol viewBox="0 0 24 24" id="ok"><path d="M1 1h2"/></symbol>"#,
                r#"</svg>"#,
            )
            .into(),
        );
        let vars = HashMap::new();
        assert_eq!(sprite.svg("empty", &vars), None);
        assert_eq!(sprite.svg("not_sym", &vars), None);
        assert_eq!(sprite.svg("missing", &vars), None);
        assert!(sprite.svg("ok", &vars).is_some_and(|s| s.contains(r#"<path d="M1 1h2"/>"#)));
    }

    /// Рисунок символа ссылается на обрезку, которая лежит в спрайте отдельно.
    #[test]
    fn a_shape_from_elsewhere_in_the_sprite_comes_along() {
        let sprite = Sprite::new(
            r#"<svg><defs><clipPath id="cut"><path d="M0 0h9"/></clipPath></defs><symbol id="a" viewBox="0 0 9 9"><g clip-path="url(#cut)"/></symbol></svg>"#.into(),
        );
        assert!(sprite.svg("a", &HashMap::new()).unwrap().contains(r#"<defs><clipPath id="cut"><path d="M0 0h9"/></clipPath></defs>"#));
    }
}
