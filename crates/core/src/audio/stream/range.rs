//! Какую часть файла прислал сервер и какой версии. Нужно и плееру, и скачиванию.

use reqwest::blocking::Response;
use reqwest::header::{HeaderValue, ETAG};

/// Метка версии файла. Слабая (`W/`) не обещает тех же байтов.
pub(crate) fn strong_etag(resp: &Response) -> Option<HeaderValue> {
    resp.headers().get(ETAG).filter(|v| v.as_bytes().starts_with(b"\"")).cloned()
}

/// Тот ли это файл, начало которого пришло с меткой `known`. Без метки сказать нечего.
pub(crate) fn is_same_version(known: Option<&HeaderValue>, resp: &Response) -> bool {
    known.is_none_or(|tag| resp.headers().get(ETAG) == Some(tag))
}

pub(crate) struct Segment {
    pub(crate) total: Option<u64>,
    pub(crate) end: Option<u64>,
}

impl Segment {
    pub(crate) fn from_response(resp: &Response, from: u64, known_total: Option<u64>) -> Result<Self, String> {
        let length = resp.content_length();
        if from == 0 && resp.status() == reqwest::StatusCode::OK {
            return Ok(Self { total: length, end: length });
        }
        let invalid = "сервер вернул неверный диапазон байтов";
        if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT { return Err(invalid.into()); }
        let raw = resp.headers().get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()).ok_or(invalid)?;
        let (unit, raw) = raw.split_once(' ').ok_or(invalid)?;
        if !unit.eq_ignore_ascii_case("bytes") { return Err(invalid.into()); }
        let (range, total) = raw.split_once('/').ok_or(invalid)?;
        let (start, last) = range.split_once('-').ok_or(invalid)?;
        let number = |s: &str| s.parse::<u64>().map_err(|_| invalid);
        let end = number(last)?.checked_add(1).ok_or(invalid)?;
        let total = if total == "*" { known_total.ok_or(invalid)? } else { number(total)? };
        if number(start)? != from || end <= from || end > total || length.is_some_and(|n| n != end - from) {
            return Err(invalid.into());
        }
        Ok(Self { total: Some(total), end: Some(end) })
    }
}
