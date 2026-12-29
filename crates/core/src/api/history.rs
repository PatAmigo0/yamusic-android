//! История прослушиваний: дни, в каждом — откуда слушали и какие треки.

use super::json::{Json, Reply};
use super::target;
use super::types::{hex_color, parse_album, parse_artist, parse_playlist, parse_track, str_of, Res, Track};
use super::Api;
use crate::fmt::MONTHS;
use chrono::{Datelike, NaiveDate};
use serde_json::json;
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
pub struct Day {
    /// "2026-11-21"
    pub date: String,
    pub groups: Vec<Group>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Wave,
    Album,
    Playlist,
    Artist,
    Other,
}

#[derive(Clone)]
pub struct Group {
    pub kind: Kind,
    /// `album:<id>`, `playlist:<uid>:<kind>`, `artist:<id>`, у волны — станция.
    pub target: String,
    pub title: String,
    pub subtitle: String,
    pub cover: Option<String>,
    pub bg: Option<[u8; 3]>,
    pub tracks: Vec<Track>,
}

/// Больше оригинал не показывает.
const MAX_TRACKS: usize = 1000;

pub fn load(api: &Api) -> Res<Vec<Day>> {
    let history = api.get_raw("/music-history?fullModelsCount=50")?;
    let days = days(history.root());
    let rest = rest(api, &days)?;
    let mut models = Models::new();
    for it in rest.iter().flat_map(|r| arr(r.root(), "items")) {
        if let Some(model) = it.pointer("/data/fullModel") {
            models.insert(key(it), model);
        }
    }
    Ok(parse(&days, &models))
}

fn arr<'a>(v: Json<'a>, key: &str) -> impl Iterator<Item = Json<'a>> {
    v.get(key).and_then(Json::as_array).into_iter().flatten()
}

/// Полные данные, которых не было в самой истории.
type Models<'a> = HashMap<String, Json<'a>>;

/// Откуда слушали и какие треки, лишние уже отрезаны.
struct Item<'a> {
    context: Option<Json<'a>>,
    tracks: Vec<Json<'a>>,
}

/// Дата и что в этот день слушали.
fn days(v: Json) -> Vec<(String, Vec<Item>)> {
    let mut left = MAX_TRACKS;
    let mut item = |it| {
        let tracks: Vec<_> = arr(it, "tracks").take(left).collect();
        left -= tracks.len();
        Item { context: it.get("context"), tracks }
    };
    arr(v, "historyTabs").map(|tab| (str_of(tab, "date"), arr(tab, "items").map(&mut item).collect())).collect()
}

fn key(it: Json) -> String {
    format!("{}{}", str_of(it, "type"), it.pointer("/data/itemId").map(|x| x.to_value().to_string()).unwrap_or_default())
}

/// Полные данные сервер присылает только для первых треков, остальное — запросом items.
fn rest(api: &Api, days: &[(String, Vec<Item>)]) -> Res<Vec<Reply>> {
    let mut seen = HashSet::new();
    let mut want = Vec::new();
    for it in days.iter().flat_map(|(_, items)| items).flat_map(|item| item.context.iter().chain(&item.tracks)) {
        if it.pointer("/data/fullModel").is_none() && seen.insert(key(*it)) {
            let field = |path: &str| it.pointer(path).map(Json::to_value);
            want.push(json!({ "type": field("/type"), "data": { "itemId": field("/data/itemId") } }));
        }
    }
    let mut got = Vec::new();
    for chunk in want.chunks(200) {
        match api.post_raw("/music-history/items", &json!({ "items": chunk })) {
            Ok(reply) => got.push(reply),
            // День остался бы без части треков, и это сошло бы за всю историю.
            Err(e) if super::client::is_temporary(&e) => return Err(e),
            Err(e) => {
                crate::config::log(format!("история: {e}"));
                break;
            }
        }
    }
    Ok(got)
}

fn parse(days: &[(String, Vec<Item>)], models: &Models) -> Vec<Day> {
    days.iter()
        .map(|(date, items)| Day { date: date.clone(), groups: items.iter().map(|it| group(it, models)).filter(|g| !g.tracks.is_empty()).collect() })
        .filter(|d| !d.groups.is_empty())
        .collect()
}

fn group<'a>(it: &Item<'a>, models: &Models<'a>) -> Group {
    let model = |it: Json<'a>| it.pointer("/data/fullModel").or_else(|| models.get(&key(it)).copied());
    let c = it.context.unwrap_or(Json::NULL);
    let fm = model(c).unwrap_or(Json::NULL);
    let mut g = Group {
        kind: Kind::Other,
        target: String::new(),
        title: String::new(),
        subtitle: String::new(),
        cover: None,
        bg: None,
        tracks: it.tracks.iter().filter_map(|t| parse_track(model(*t)?)).collect(),
    };
    match str_of(c, "type").as_str() {
        "wave" => {
            let w = fm.get("wave").unwrap_or(Json::NULL);
            g.kind = Kind::Wave;
            g.target = format!("station:{}", c.pointer("/data/itemId/seeds/0").and_then(|s| s.as_str()).unwrap_or(crate::api::WAVE));
            g.title = Some(str_of(w, "title")).filter(|t| !t.is_empty()).unwrap_or_else(|| "Моя волна".into());
            g.subtitle = Some(str_of(w, "header")).filter(|t| !t.is_empty()).unwrap_or_else(|| "Моя волна".into());
            g.cover = fm.get("simpleWaveForegroundImageUrl").and_then(|u| u.as_str()).map(String::from);
            g.bg = hex_color(fm.get("simpleWaveBackgroundColor"));
        }
        "album" => {
            if let Some(a) = fm.get("album").and_then(parse_album) {
                g.kind = Kind::Album;
                g.target = target::album(&a.id);
                g.title = a.title;
                g.cover = a.cover;
                g.subtitle = arr(fm, "artists").map(|a| str_of(a, "name")).collect::<Vec<_>>().join(", ");
            }
        }
        "playlist" => {
            if let Some(p) = fm.get("playlist").and_then(parse_playlist) {
                g.kind = Kind::Playlist;
                g.target = target::playlist(&p.uid, &p.kind);
                g.title = p.title;
                g.cover = p.covers.into_iter().next();
                g.subtitle = fm.get("tracksCount").and_then(|n| n.as_u64()).map(crate::fmt::tracks_word).unwrap_or_default();
            }
        }
        "artist" => {
            if let Some(a) = fm.get("artist").and_then(parse_artist) {
                g.kind = Kind::Artist;
                g.target = target::artist(&a.id);
                g.title = a.name;
                g.cover = a.cover;
            }
        }
        _ => {}
    }
    g
}

/// Вкладка и заголовок дня: «Вчера» и «Вчера, 20 ноября», дальше просто «16 ноября».
pub fn day_titles(date: &str, today: NaiveDate) -> (String, String) {
    let Ok(d) = NaiveDate::parse_from_str(date, "%Y-%m-%d") else { return (date.into(), date.into()) };
    let mut full = format!("{} {}", d.day(), MONTHS[d.month0() as usize]);
    if d.year() != today.year() {
        full = format!("{full} {}", d.year());
    }
    let near = match (today - d).num_days() {
        0 => "Сегодня",
        1 => "Вчера",
        2 => "Позавчера",
        _ => return (full.clone(), full),
    };
    (near.into(), format!("{near}, {full}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        let today = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        assert_eq!(day_titles("2026-01-01", today), ("Сегодня".into(), "Сегодня, 1 января".into()));
        assert_eq!(day_titles("2025-12-31", today), ("Вчера".into(), "Вчера, 31 декабря 2025".into()));
        assert_eq!(day_titles("2025-12-20", today), ("20 декабря 2025".into(), "20 декабря 2025".into()));
    }

    #[test]
    fn trims_to_limit() {
        let tracks: Vec<serde_json::Value> = (0..700).map(|i| json!({ "type": "track", "data": { "itemId": { "trackId": i.to_string() } } })).collect();
        let v = Reply::from(json!({ "historyTabs": [
            { "date": "2026-01-02", "items": [{ "tracks": tracks }] },
            { "date": "2026-01-01", "items": [{ "tracks": tracks }, { "tracks": tracks }] },
        ]}));
        let n: Vec<usize> = days(v.root()).iter().flat_map(|(_, items)| items).map(|item| item.tracks.len()).collect();
        assert_eq!(n, [700, 300, 0]);
    }
}
