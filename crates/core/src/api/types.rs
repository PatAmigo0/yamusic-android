//! Модели данных и разбор JSON-ответов API Яндекс Музыки.

use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;
use std::sync::Arc;

use super::json::{Array, Json};
use super::target;

pub const WAVE: &str = "user:onyourwave";

pub type Res<T> = Result<T, String>;

/// Ссылка на картинку Яндекса: `uri` содержит `%%` вместо размера.
pub fn pic(uri: &str, size: u32) -> String {
    let uri = uri.trim_start_matches("https://").trim_start_matches("http://");
    // get-music-misc отдаёт только эти размеры, на остальные — 404.
    let size = if uri.contains("/get-music-misc/") {
        [30, 40, 50, 75, 80, 100, 150, 160, 200, 300, 400, 460, 600, 700, 800, 1000]
            .into_iter()
            .find(|&s| s >= size)
            .unwrap_or(1000)
    } else if uri.contains("/get-yapic/") {
        // Аватары Яндекс ID оригинал берёт только 200x200.
        200
    } else if uri.contains("/get-music-feed-promotion/") {
        // У промо-картинок есть только 400x400 и 800x800 (`PromotionsCard`: size 400, srcset 2x).
        if size <= 400 { 400 } else { 800 }
    } else if uri.contains("/get-afishanew/") {
        // Афиша концертов: у размеров 50 и 200 картинка не квадратная, 300 и 1000 нет вовсе.
        [100, 400, 500, 600, 700, 800].into_iter().find(|&s| s >= size).unwrap_or(800)
    } else {
        [50, 100, 200, 300, 400, 600, 1000].into_iter().find(|&s| s >= size).unwrap_or(1000)
    };
    format!("https://{}", uri.replace("%%", &format!("{size}x{size}")))
}

/// Промо-картинка целиком, без обрезки до квадрата, как в мобильном клиенте.
pub fn pic_wide(uri: &str) -> String {
    if uri.contains("/get-music-feed-promotion/") {
        // `mWxH` вписывает картинку в рамку, а не обрезает: 1146×765 → 1000×668.
        format!("https://{}", uri.trim_start_matches("https://").replace("%%", "m1000x1000"))
    } else {
        pic(uri, 1000)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Named {
    pub id: String,
    pub name: String,
    pub cover: Option<String>,
    /// Фото без фона: его ставят над названием трека в «Моей волне».
    pub cutout: Option<String>,
    /// «Сборник» вместо исполнителя.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub various: bool,
    /// Составной исполнитель («A & B») по частям: меню трека открывает их по отдельности.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub decomposed: Vec<Named>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct PlaylistSlot {
    pub(super) revision: u64,
    pub(super) index: usize,
    pub(super) album: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// Позиция в исходном списке плеера до перемешивания. У добавленных вручную — `usize::MAX`.
    pub(crate) queue_index: usize,
    /// Поставлен в очередь слушателем: обновление волны его не убирает.
    pub(crate) manual: bool,
    /// Ревизия и серверная позиция строки, выбранной пользователем.
    pub(super) playlist_slot: Option<Box<PlaylistSlot>>,
    pub id: String,
    pub album_id: Option<String>,
    pub title: String,
    /// «Hardtekk», «Remix» — официальное приложение пишет её серым после названия.
    pub version: String,
    pub artists: String,
    pub artist_list: Vec<Named>,
    pub duration_ms: u64,
    pub cover: Option<String>,
    /// Фото без фона, выпущенное к самому релизу (`cutoutCover` трека); есть не у всех.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub cutout: Option<String>,
    pub explicit: bool,
    pub lyrics: bool,
    /// Популярный трек альбома (`bests`): у оригинала молния в строке.
    pub best: bool,
    pub color: Option<[u8; 3]>,
    /// Для тегов скачанного файла: альбом, год, номер трека.
    pub album_title: String,
    pub year: Option<u32>,
    pub position: Option<u32>,
    /// Пакет волны, из которого пришёл трек: с ним уходит фидбек по этому треку.
    pub batch_id: String,
    /// Оттенок и энергия трека: по ним «Моя волна» на телефоне красит фон.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub mood: Option<Mood>,
    /// `type` трека: music, podcast-episode, audiobook, fairy-tale… Пусто — music.
    pub kind: String,
    /// Первый трек тома в альбоме из нескольких томов: номер диска для заголовка «Диск N».
    pub disk: Option<u32>,
    /// День выхода выпуска (`pubDate`) по местному времени.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub pub_date: Option<chrono::NaiveDate>,
    /// Выпуск подкаста или глава книги (`rememberPosition`): место прослушивания хранит сервер.
    pub remember_position: bool,
    /// Где остановились в прошлый раз (`streamProgress.endPositionSec`), в секундах.
    pub stream_progress: Option<f32>,
}

/// `trackParameters` из ответа API.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub struct Mood {
    pub hue: f32,
    pub energy: f32,
}

impl Track {
    /// Проверить трек фильтром списка; `query` уже в нижнем регистре.
    pub fn matches(&self, query: &str) -> bool {
        query.is_empty() || self.title.to_lowercase().contains(query) || self.artists.to_lowercase().contains(query)
    }

    /// Тот же трек, но не привязанный к строке показанного плейлиста.
    pub fn detached(mut self) -> Self {
        self.playlist_slot = None;
        self
    }

    /// Выпуск подкаста (`isTrackPodcast` оригинала).
    pub fn is_episode(&self) -> bool {
        self.kind == "podcast-episode"
    }

    /// Глава аудиокниги. Сказку (`fairy-tale`) оригинал считает обычным треком: «О треке».
    pub fn is_chapter(&self) -> bool {
        self.kind == "audiobook"
    }

    /// Выпуск подкаста, глава книги или сказка (`isNonMusic` оригинала).
    pub fn is_nonmusic(&self) -> bool {
        matches!(self.kind.as_str(), "podcast-episode" | "audiobook" | "fairy-tale")
    }

    /// "trackId:albumId" — такой формат ждут лайки и фидбек волны.
    pub fn full_id(&self) -> String {
        match &self.album_id {
            Some(a) => format!("{}:{}", self.id, a),
            None => self.id.clone(),
        }
    }

    pub fn cover_url(&self, size: u32) -> Option<String> {
        self.cover.as_deref().map(|c| pic(c, size))
    }

    /// Фото над названием в «Моей волне»: сначала фото релиза, иначе фото главного исполнителя.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub fn cutout_url(&self) -> Option<String> {
        let main = self.artist_list.first()?;
        let uri = self.cutout.as_deref().or(main.cutout.as_deref())?;
        Some(format!("https://{}", uri.trim_start_matches("https://").replace("%%", "orig")))
    }
}

#[derive(Clone, Debug)]
pub struct Artist {
    pub id: String,
    pub name: String,
    pub cover: Option<String>,
    pub color: Option<[u8; 3]>,
    pub tracks: u64,
    /// Жанры как в ответе: `rusrap`; названия даёт [`super::catalog::genre_names`].
    pub genres: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Album {
    pub id: String,
    pub title: String,
    pub artists: String,
    pub year: Option<u32>,
    pub kind: String,
    pub cover: Option<String>,
    pub likes: u64,
    pub label: String,
    pub label_id: Option<NonZeroU64>,
    pub artist_cover: Option<String>,
    pub artist_list: Vec<Named>,
    /// Вкладка «О подкасте» / «О книге»; у музыки `None`.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub about: Option<Box<AlbumAbout>>,
}

/// Что показывает вкладка «О …» подкаста, книги и сказки (`NonMusicContent` оригинала).
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub struct AlbumAbout {
    /// `description` текстом: в ответе бывают сущности и `<br>`.
    pub description: String,
    /// `contentWarning: explicit` — «Возрастное ограничение: 18+».
    pub explicit: bool,
    /// `durationSec` (у книг) — «Продолжительность».
    pub duration_sec: u64,
    /// Все `labels`: id (у кого есть — ссылка на страницу лейбла) и название.
    pub labels: Vec<(Option<NonZeroU64>, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playlist {
    pub uid: String,
    pub kind: String,
    pub title: String,
    pub owner: String,
    pub covers: Vec<String>,
    pub description: String,
    /// "2026-10-11T09:24:09+00:00"
    pub modified: String,
    pub color: Option<[u8; 3]>,
    pub likes: u64,
    /// Логин владельца — им адресуется плейлист в коде для вставки.
    pub login: String,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub track_count: u64,
    /// Собран Яндексом для пользователя («Премьера», «Мой 2026»): у владельца служебное имя.
    pub generated: bool,
    pub private: bool,
}

impl Playlist {
    pub fn seed(&self) -> String {
        format!("playlist:{}_{}", self.uid, self.kind)
    }
}

#[derive(Clone, Debug)]
pub struct TopArtist {
    pub artist: Artist,
    pub seconds: u64,
    pub position: u32,
    /// same, up, down, new
    pub progress: String,
}

/// Часть «Коллекции», которую показывает телефон.
#[derive(Clone, Debug, Default)]
pub struct CollectionOverview {
    pub likes_count: u64,
    pub likes_preview: Vec<Track>,
    pub top_artists: Vec<TopArtist>,
    pub playlist_tabs: Vec<(String, Vec<Playlist>)>,
    pub album_tabs: Vec<(String, Vec<Album>)>,
    /// Часть ответов сорвалась: показывать можно, полной не считать.
    pub unsure: bool,
}

/// Блоки страницы «Коллекция» — те же источники, что у официального приложения.
#[derive(Clone, Debug, Default)]
pub struct Collection {
    pub likes_count: u64,
    pub likes_cover: Option<String>,
    pub likes_preview: Vec<Track>,
    pub top_artists: Arc<[TopArtist]>,
    pub playlist_tabs: Arc<[(String, Vec<Playlist>)]>,
    pub album_tabs: Arc<[(String, Vec<Album>)]>,
    /// «Тайник»: забытые лайки, пустой сервер отдаёт как 204.
    pub stash: Option<Arc<super::landing::LBlock>>,
    pub vibe_rooms: Arc<[VibeRoom]>,
}

/// Комната «Моей волны на двоих».
#[derive(Clone, Debug, PartialEq)]
pub struct VibeRoom {
    pub id: String,
    pub name: String,
    /// Аватары участников по порядку `members`: первый у оригинала справа сверху.
    pub avatars: Vec<Option<String>>,
    pub seeds: Vec<String>,
}

impl VibeRoom {
    /// Станция ротора: сиды комнаты через запятую.
    pub fn station(&self) -> String {
        self.seeds.join(",")
    }
}

/// Комната из `wave/rooms`; без сидов волны (приглашение не принято) — None.
pub fn parse_vibe_room(v: Json) -> Option<VibeRoom> {
    let seeds: Vec<String> = v.pointer("/wave/seeds")?.as_array()?.iter().filter_map(|x| x.as_str().map(String::from)).collect();
    if seeds.is_empty() {
        return None;
    }
    let members = v.get("members").and_then(|m| m.as_array()).into_iter().flatten();
    Some(VibeRoom {
        id: str_of(v, "id"),
        name: s(v.pointer("/wave/name")).unwrap_or_else(|| str_of(v, "name")),
        avatars: members.map(|m| s(m.pointer("/cover/uri"))).collect(),
        seeds,
    })
}

/// Вайб на колесе «Моей волны».
#[derive(Clone, Debug, PartialEq)]
pub struct WheelItem {
    pub name: String,
    pub description: String,
    pub cover: Option<String>,
    pub round: bool,
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub control_accent: bool,
    pub seeds: Vec<String>,
    /// Цвет обложки: по его оттенку телефонный клиент красит подложку карточки.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub color: Option<[u8; 3]>,
}

impl WheelItem {
    /// Станция ротора для карточки; None — обычная «Моя волна».
    pub fn station(&self) -> Option<String> {
        let seed = self.seeds.first().filter(|s| s.as_str() != WAVE)?;
        Some(match seed.split_once(':') {
            Some(("artist-tracks", id)) => target::artist(id),
            _ => seed.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pin {
    pub title: String,
    pub subtitle: String,
    pub cover: Option<String>,
    pub round: bool,
    /// album:ID, playlist:UID:KIND, artist:ID, station:STATION
    pub target: String,
}

#[derive(Clone, Debug, Default)]
pub struct Search {
    pub tracks: Vec<Track>,
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub playlists: Vec<Playlist>,
    pub podcasts: Vec<Album>,
    pub podcast_episodes: Vec<Track>,
}

/// Строка синхронного текста: с какой секунды и до какой (до метки следующей строки).
#[derive(Clone, Debug, PartialEq)]
pub struct SyncLine {
    pub from: f32,
    pub to: Option<f32>,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct Lyrics {
    /// Пустой текст — проигрыш: строка есть, но не видна.
    pub synced: Vec<SyncLine>,
    /// Правообладатель текста («Источник: …»).
    pub source: String,
    pub text: Vec<String>,
    pub writers: String,
}

/// Что окно «О треке» берёт из `full-info`: описание и альбом (подкаст, книга).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackInfo {
    pub short_description: String,
    pub album_id: Option<String>,
    pub album_title: String,
}

/// Откуда брать следующий пакет волны.
#[derive(Clone)]
pub enum WaveSession {
    New,
    /// Новая «Моя волна» с этими настройками (seeds `setting…`).
    Tuned(Vec<String>),
    Next(String),
    Clone(String),
}

/// Группа настроек «Моей волны»: «По характеру», «Под настроение» или «По языку».
#[derive(Clone, Debug)]
pub struct WaveSettingGroup {
    pub name: String,
    pub options: Vec<WaveSettingOption>,
}

#[derive(Clone, Debug)]
pub struct WaveSettingOption {
    pub name: String,
    pub seed: String,
    pub image: Option<String>,
    /// «Любое»: настройка не задана.
    pub any: bool,
}

pub struct Batch {
    pub tracks: Vec<Track>,
    pub liked: Vec<String>,
    pub batch_id: String,
    /// Сессия ротора, в которой получены треки (пусто — старый API станций).
    pub session: String,
    /// Параметры новой сессии волны. В следующих пакетах не повторяются.
    pub seeds: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Account {
    pub uid: String,
    pub login: String,
    pub has_plus: bool,
}

/// Карточка из блока лендинга: альбом, плейлист, исполнитель, подборка.
#[derive(Clone, Debug, Default)]
pub struct Card {
    pub title: String,
    pub subtitle: String,
    pub year: String,
    pub likes: Option<u64>,
    pub covers: Vec<String>,
    pub round: bool,
    pub explicit: bool,
    /// album:ID, playlist:UID:KIND, artist:ID, tag:ID
    pub target: String,
    /// Тип альбома (`podcast`, `audiobook`, …), у остальных карточек пусто.
    pub kind: String,
    /// Подписи классического интерфейса, когда они другие.
    pub lines: [String; 2],
}

/// Станция радио: `id` — «тип:тег», `parent` — жанр, чей это поджанр.
#[derive(Clone, Debug)]
pub struct RadioStation {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub color: Option<[u8; 3]>,
    pub parent: Option<String>,
}

impl RadioStation {
    pub fn kind(&self) -> &str {
        self.id.split_once(':').map_or("", |(kind, _)| kind)
    }
}

/// Строка чарта: трек, место и движение.
#[derive(Clone, Debug)]
pub struct ChartTrack {
    pub track: Track,
    pub position: u32,
    /// same, up, down, new
    pub progress: String,
}

/// Элемент истории поиска: трек или карточка сущности.
#[derive(Clone, Debug)]
pub enum SearchHistoryEntry {
    Track(Track),
    Card(Card),
}

impl SearchHistoryEntry {
    pub fn track(&self) -> Option<&Track> {
        match self {
            Self::Track(t) => Some(t),
            Self::Card(_) => None,
        }
    }

    pub fn to_card(&self) -> Card {
        match self {
            Self::Track(t) => track_card(t),
            Self::Card(c) => c.clone(),
        }
    }
}

/// Страница поиска до ввода запроса — блоки скелета `Search`.
#[derive(Clone, Debug, Default)]
pub struct SearchLanding {
    pub suggestions: Vec<String>,
    pub mixes: Vec<Card>,
    pub missed: Vec<Card>,
    pub new_playlists: Vec<Card>,
    pub chart: Vec<ChartTrack>,
    pub history: Vec<SearchHistoryEntry>,
}

/// Страница исполнителя — блоки скелета `artist_web`.
#[derive(Clone, Debug, Default)]
pub struct ArtistFull {
    /// Часть ответов сорвалась: показывать можно, полной не считать.
    pub unsure: bool,
    pub id: String,
    pub name: String,
    pub cover: Option<String>,
    pub color: Option<[u8; 3]>,
    pub listeners: Option<u64>,
    pub popular: Vec<Track>,
    pub familiar_tracks: u64,
    pub familiar_albums: u64,
    pub studio: Vec<Card>,
    pub albums: Vec<Card>,
    pub playlists: Vec<Card>,
    pub compilations: Vec<Card>,
    pub similar: Vec<Card>,
    pub release: Option<Card>,
}

/// Участники записи (`tracks/{id}/credits`): пары «роль — имя» в порядке ответа.
pub fn parse_credits(v: Json) -> Vec<(String, String)> {
    v.get("credits")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let title = c.get("title")?.as_str()?.trim();
            let value = c.get("value")?.as_str()?.trim();
            (!title.is_empty() && !value.is_empty()).then(|| (title.to_string(), value.to_string()))
        })
        .collect()
}

/// Текст из HTML описания выпуска: теги убираются, `<br>` и абзацы — переводы строк.
pub fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    let mut has_gt = true;
    while let Some(i) = rest.find(['<', '&']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with('<') {
            if !has_gt {
                out.push('<');
                rest = &tail[1..];
                continue;
            }
            let looks_like_tag = tail
                .as_bytes()
                .get(1)
                .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?'));
            if !looks_like_tag {
                out.push('<');
                rest = &tail[1..];
                continue;
            }
            let Some(j) = tail.find('>') else {
                has_gt = false;
                out.push('<');
                rest = &tail[1..];
                continue;
            };
            let inside = tail[1..j].trim_start_matches('/');
            let name_len = inside.find(|c: char| c.is_whitespace() || c == '/').unwrap_or(inside.len());
            let name = &inside[..name_len];
            let is_break = name.eq_ignore_ascii_case("br")
                || name.eq_ignore_ascii_case("p")
                || name.eq_ignore_ascii_case("div")
                || name.eq_ignore_ascii_case("li");
            if is_break && !out.ends_with('\n') && !out.is_empty() {
                out.push('\n');
            }
            rest = &tail[j + 1..];
        } else {
            const ENTITIES: [(&str, &str); 10] = [
                ("&nbsp;", "\u{a0}"),
                ("&quot;", "\""),
                ("&#39;", "'"),
                ("&laquo;", "«"),
                ("&raquo;", "»"),
                ("&mdash;", "—"),
                ("&ndash;", "–"),
                ("&lt;", "<"),
                ("&gt;", ">"),
                ("&amp;", "&"),
            ];
            if let Some((pat, rep)) = ENTITIES.iter().find(|(pat, _)| tail.starts_with(pat)) {
                out.push_str(rep);
                rest = &tail[pat.len()..];
            } else {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);

    let mut clean = String::with_capacity(out.len());
    for (idx, line) in out.lines().enumerate() {
        if idx > 0 {
            clean.push('\n');
        }
        clean.push_str(line.trim_end());
    }
    let trimmed = clean.trim();
    if trimmed.len() == clean.len() {
        clean
    } else {
        trimmed.to_string()
    }
}

pub(super) fn s(v: Option<Json>) -> Option<String> {
    v?.as_text()
}

pub(super) fn str_of(v: Json, key: &str) -> String {
    s(v.get(key)).unwrap_or_default()
}

pub(super) fn hex_color(v: Option<Json>) -> Option<[u8; 3]> {
    let h = v?.as_str()?.trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(h, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

fn named(x: Json) -> Option<Named> {
    // `decomposed` приходит парами «разделитель, исполнитель»: берётся исполнитель после строки.
    let decomposed = x.get("decomposed").and_then(|d| d.as_array()).map(|d| {
        d.iter().zip(d.iter().skip(1)).filter(|(before, _)| before.is_string()).filter_map(|(_, artist)| named(artist)).collect()
    });
    Some(Named {
        id: s(x.get("id")).unwrap_or_default(),
        name: x.get("name")?.as_str()?.to_string(),
        cover: x.pointer("/cover/uri").and_then(|u| u.as_str()).map(String::from),
        cutout: x.pointer("/cutoutCover/uri").and_then(|u| u.as_str()).map(String::from),
        various: x.get("various").and_then(|v| v.as_bool()).unwrap_or(false),
        decomposed: decomposed.unwrap_or_default(),
    })
}

fn join_names(a: &[Named]) -> String {
    let mut out = String::new();
    for (i, n) in a.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&n.name);
    }
    out
}

pub(super) fn playlist_entry_track(item: Json, mut track: Track, revision: Option<u64>, index: usize) -> Track {
    track.playlist_slot = revision.map(|revision| Box::new(PlaylistSlot { revision, index, album: s(item.get("albumId")) }));
    track
}

pub(super) fn playlist_remove_index(list: Json, track: &Track) -> Res<usize> {
    let items = list.get("tracks").and_then(Json::as_array).ok_or("нет списка треков")?;
    let Some(slot) = track.playlist_slot.as_ref() else {
        // Трек открыт не из этого плейлиста: убираем первое его вхождение.
        return items
            .iter()
            .position(|item| s(item.get("id")).or_else(|| s(item.pointer("/track/id"))).as_ref() == Some(&track.id))
            .ok_or_else(|| "трека нет в плейлисте".into());
    };
    if list.get("revision").and_then(Json::as_u64) != Some(slot.revision) {
        return Err(tr_later!("Плейлист изменился. Выберите трек ещё раз после обновления").into());
    }
    let item = items.get(slot.index).ok_or(tr_later!("трек уже отсутствует в плейлисте"))?;
    let id = s(item.get("id")).or_else(|| s(item.pointer("/track/id")));
    if id.as_ref() != Some(&track.id) || s(item.get("albumId")) != slot.album {
        return Err(tr_later!("Запись плейлиста изменилась. Обновите список").into());
    }
    Ok(slot.index)
}

/// Сравнить текстовое или числовое поле JSON с `id` без выделения `String`.
fn json_eq_id(x: Json, id: &str) -> bool {
    if let Some(text) = x.as_str() {
        return text == id;
    }
    if let Some(n) = x.as_u64() {
        return u64_eq_str(n, id);
    }
    if let Some(n) = x.as_i64() {
        return i64_eq_str(n, id);
    }
    x.as_text().as_deref() == Some(id)
}

#[inline]
fn u64_eq_str(mut n: u64, s: &str) -> bool {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    s.as_bytes() == &buf[i..]
}

#[inline]
fn i64_eq_str(n: i64, s: &str) -> bool {
    if n >= 0 {
        return u64_eq_str(n as u64, s);
    }
    let Some(rest) = s.strip_prefix('-') else { return false };
    u64_eq_str(n.unsigned_abs(), rest)
}

pub fn parse_track(v: Json) -> Option<Track> {
    let obj = v.as_object()?;
    let mut available = None;
    let mut id_node = None;
    let mut title_node = None;
    let mut version_node = None;
    let mut artists_node = None;
    let mut albums_node = None;
    let mut lyrics_info = None;
    let mut duration_ms = 0u64;
    let mut cover_node = None;
    let mut cutout_node = None;
    let mut content_warning = None;
    let mut explicit_flag = false;
    let mut derived_colors = None;
    let mut track_params = None;
    let mut kind_node = None;
    let mut pub_date_node = None;
    let mut remember_position = false;
    let mut stream_progress_node = None;

    for (key, val) in obj {
        match key {
            "available" => available = val.as_bool(),
            "id" => id_node = Some(val),
            "title" => title_node = Some(val),
            "version" => version_node = Some(val),
            "artists" => artists_node = Some(val),
            "albums" => albums_node = Some(val),
            "lyricsInfo" => lyrics_info = Some(val),
            "durationMs" => duration_ms = val.as_u64().unwrap_or(0),
            "coverUri" => cover_node = Some(val),
            "cutoutCover" => cutout_node = Some(val),
            "contentWarning" => content_warning = val.as_str(),
            "explicit" => explicit_flag = val.as_bool().unwrap_or(false),
            "derivedColors" => derived_colors = Some(val),
            "trackParameters" => track_params = Some(val),
            "type" => kind_node = Some(val),
            "pubDate" => pub_date_node = Some(val),
            "rememberPosition" => remember_position = val.as_bool().unwrap_or(false),
            "streamProgress" => stream_progress_node = Some(val),
            _ => {}
        }
    }

    if available == Some(false) {
        return None;
    }
    let id = s(id_node)?;
    let title = title_node?.as_str()?.to_string();
    let version = s(version_node).unwrap_or_default();
    let artists_node = artists_node.or_else(|| v.beside_get("artists"));
    let artist_list: Vec<Named> =
        artists_node.and_then(Json::as_array).map(|a| a.iter().filter_map(named).collect()).unwrap_or_default();

    let mut album_id = None;
    let mut album_title = String::new();
    let mut year = None;
    let mut position = None;
    let mut best = false;
    if let Some(aobj) = albums_node.and_then(Json::as_array).and_then(|a| a.first()).and_then(Json::as_object) {
        let mut a_id = None;
        let mut a_title = None;
        let mut a_year = None;
        let mut a_pos = None;
        let mut a_bests = None;
        for (k, val) in aobj {
            match k {
                "id" => a_id = Some(val),
                "title" => a_title = Some(val),
                "year" => a_year = val.as_u64(),
                "trackPosition" => a_pos = Some(val),
                "bests" => a_bests = Some(val),
                _ => {}
            }
        }
        album_id = s(a_id);
        album_title = s(a_title).unwrap_or_default();
        year = a_year.map(|y| y as u32);
        position = a_pos.and_then(|p| p.get("index")).and_then(Json::as_u64).map(|y| y as u32);
        best = a_bests.and_then(Json::as_array).is_some_and(|b| b.iter().any(|x| json_eq_id(x, &id)));
    }

    let mut lyrics = false;
    if let Some(lobj) = lyrics_info.and_then(Json::as_object) {
        let (mut sync, mut text) = (false, false);
        for (k, val) in lobj {
            match k {
                "hasAvailableSyncLyrics" => sync = val.as_bool().unwrap_or(false),
                "hasAvailableTextLyrics" => text = val.as_bool().unwrap_or(false),
                _ => {}
            }
        }
        lyrics = sync || text;
    }

    let track_params = track_params.or_else(|| v.beside_get("trackParameters"));
    let mood = track_params.and_then(|p| {
        let f = |k: &str| p.get(k).and_then(Json::as_f64).map(|x| x as f32);
        Some(Mood { hue: f("hue")?, energy: f("energy").unwrap_or(0.5) })
    });

    Some(Track {
        queue_index: usize::MAX,
        manual: false,
        playlist_slot: None,
        id,
        album_id,
        title,
        version,
        artists: join_names(&artist_list),
        artist_list,
        duration_ms,
        cover: picture_uri(cover_node),
        cutout: cutout_node.and_then(|c| c.get("uri")).and_then(Json::as_str).map(String::from),
        explicit: content_warning == Some("explicit") || explicit_flag,
        lyrics,
        best,
        color: hex_color(derived_colors.and_then(|c| c.get("average"))),
        album_title,
        year,
        position,
        batch_id: String::new(),
        mood,
        kind: s(kind_node).unwrap_or_default(),
        disk: None,
        pub_date: pub_date_node.and_then(Json::as_str).and_then(local_day),
        remember_position,
        stream_progress: stream_progress_node.and_then(|p| p.get("endPositionSec")).and_then(Json::as_f64).map(|s| s as f32),
    })
}

#[inline]
fn digit2(b: &[u8]) -> Option<u32> {
    let (a, c) = (b[0].wrapping_sub(b'0'), b[1].wrapping_sub(b'0'));
    (a < 10 && c < 10).then(|| u32::from(a) * 10 + u32::from(c))
}

#[inline]
fn parse_ymd(b: &[u8]) -> Option<chrono::NaiveDate> {
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y = (digit2(&b[0..2])? * 100 + digit2(&b[2..4])?) as i32;
    let m = digit2(&b[5..7])?;
    let d = digit2(&b[8..10])?;
    chrono::NaiveDate::from_ymd_opt(y, m, d)
}

fn parse_rfc3339_fast(b: &[u8]) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    use chrono::TimeZone;
    let date = parse_ymd(b)?;
    if b.len() < 20 || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let hour = digit2(&b[11..13])?;
    let min = digit2(&b[14..16])?;
    let sec = digit2(&b[17..19])?;
    let mut at = 19;
    let mut nanos = 0u32;
    if b.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        let mut scale = 100_000_000u32;
        while let Some(&ch) = b.get(at) {
            if !ch.is_ascii_digit() {
                break;
            }
            if scale > 0 {
                nanos += u32::from(ch - b'0') * scale;
                scale /= 10;
            }
            at += 1;
        }
        if at == start {
            return None;
        }
    }
    let offset_secs = match *b.get(at)? {
        b'Z' | b'z' if at + 1 == b.len() => 0,
        sign @ (b'+' | b'-') if at + 6 == b.len() && b[at + 3] == b':' => {
            let oh = digit2(&b[at + 1..at + 3])?;
            let om = digit2(&b[at + 4..at + 6])?;
            if oh > 23 || om > 59 {
                return None;
            }
            let secs = (oh * 3600 + om * 60) as i32;
            if sign == b'-' { -secs } else { secs }
        }
        // `chrono::DateTime::parse_from_rfc3339` принимает и юникодный минус U+2212 (`\u{2212}`).
        0xE2 if b[at..].starts_with("\u{2212}".as_bytes()) && at + 8 == b.len() && b[at + 5] == b':' => {
            let oh = digit2(&b[at + 3..at + 5])?;
            let om = digit2(&b[at + 6..at + 8])?;
            if oh > 23 || om > 59 {
                return None;
            }
            -((oh * 3600 + om * 60) as i32)
        }
        _ => return None,
    };
    let time = if sec == 60 {
        chrono::NaiveTime::from_hms_nano_opt(hour, min, 59, nanos + 1_000_000_000)?
    } else {
        chrono::NaiveTime::from_hms_nano_opt(hour, min, sec, nanos)?
    };
    let offset = chrono::FixedOffset::east_opt(offset_secs)?;
    offset.from_local_datetime(&date.and_time(time)).single()
}

/// День по местному времени из даты ISO 8601 с поясом; без времени как есть.
#[inline(never)]
fn local_day(iso: &str) -> Option<chrono::NaiveDate> {
    let bytes = iso.as_bytes();
    if bytes.len() >= 20 {
        if let Some(dt) = parse_rfc3339_fast(bytes) {
            return Some(dt.with_timezone(&chrono::Local).date_naive());
        }
    }
    if bytes.len() >= 10 && iso.is_char_boundary(10) {
        parse_ymd(&bytes[..10])
    } else {
        None
    }
}

/// Треки всех томов альбома одним списком с заголовками дисков при нескольких томах.
pub(super) fn album_tracks(v: Json) -> Vec<Track> {
    let vols: Vec<Array> =
        v.get("volumes").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_array).collect();
    let bests: Vec<String> =
        v.get("bests").and_then(Json::as_array).into_iter().flatten().filter_map(|x| s(Some(x))).collect();
    let mut tracks: Vec<Track> = Vec::new();
    for (k, vol) in vols.iter().enumerate() {
        let start = tracks.len();
        tracks.extend(vol.iter().filter_map(parse_track).map(|mut t| {
            t.best |= bests.contains(&t.id);
            t
        }));
        if vols.len() > 1 {
            if let Some(first) = tracks.get_mut(start) {
                let number = vol.first().and_then(|t| t.pointer("/albums/0/trackPosition/volume")).and_then(Json::as_u64);
                first.disk = Some(number.map_or(k as u32 + 1, |n| n as u32));
            }
        }
    }
    tracks
}

/// Адрес картинки. Пустая строка и `null` значат, что её нет, и дают дорогу запасной.
fn picture_uri(v: Option<Json>) -> Option<String> {
    v?.as_str().filter(|uri| !uri.is_empty()).map(String::from)
}

pub(crate) fn parse_artist(v: Json) -> Option<Artist> {
    Some(Artist {
        id: s(v.get("id"))?,
        name: v.get("name")?.as_str()?.to_string(),
        cover: picture_uri(v.pointer("/cover/uri")).or_else(|| picture_uri(v.get("ogImage"))),
        color: hex_color(v.pointer("/derivedColors/average")),
        tracks: v.pointer("/counts/tracks").and_then(|n| n.as_u64()).unwrap_or(0),
        genres: v.get("genres").and_then(Json::as_array).into_iter().flatten().filter_map(|g| g.as_str().map(String::from)).collect(),
    })
}

pub(super) fn radio_list(v: Json) -> Vec<RadioStation> {
    let id = |v: Json| Some(format!("{}:{}", v.get("type")?.as_str()?, v.get("tag")?.as_str()?));
    let station = |it: Json| {
        let st = it.get("station")?;
        Some(RadioStation {
            id: id(st.get("id")?)?,
            name: str_of(st, "name"),
            icon: st.pointer("/icon/imageUrl").and_then(|u| u.as_str()).map(String::from),
            color: hex_color(st.pointer("/icon/backgroundColor")),
            parent: st.get("parentId").and_then(id),
        })
    };
    v.as_array().into_iter().flatten().filter_map(station).collect()
}

pub(super) fn parse_album(v: Json) -> Option<Album> {
    let obj = v.as_object()?;
    let mut id_node = None;
    let mut title_node = None;
    let mut artists_node = None;
    let mut year_node = None;
    let mut release_date_node = None;
    let mut type_node = None;
    let mut album_type_node = None;
    let mut cover_uri_node = None;
    let mut cover_node = None;
    let mut likes_node = None;
    let mut labels_node = None;
    let mut description_node = None;
    let mut content_warning_node = None;
    let mut duration_sec_node = None;

    for (key, val) in obj {
        match key {
            "id" => id_node = Some(val),
            "title" => title_node = Some(val),
            "artists" => artists_node = Some(val),
            "year" => year_node = Some(val),
            "releaseDate" => release_date_node = Some(val),
            "type" => type_node = Some(val),
            "albumType" => album_type_node = Some(val),
            "coverUri" => cover_uri_node = Some(val),
            "cover" => cover_node = Some(val),
            "likesCount" => likes_node = Some(val),
            "labels" => labels_node = Some(val),
            "description" => description_node = Some(val),
            "contentWarning" => content_warning_node = Some(val),
            "durationSec" => duration_sec_node = Some(val),
            _ => {}
        }
    }

    let id = s(id_node)?;
    let title = title_node?.as_str()?.to_string();
    let artists_node = artists_node.or_else(|| v.beside_get("artists"));
    let artists_arr = artists_node.and_then(Json::as_array);
    let artist_list: Vec<Named> =
        artists_arr.map(|a| a.iter().filter_map(named).collect()).unwrap_or_default();
    let artist_cover = artists_arr
        .and_then(|a| a.first())
        .and_then(|a| a.get("cover"))
        .and_then(|c| c.get("uri"))
        .and_then(|u| u.as_str())
        .map(String::from);

    let year = year_node
        .and_then(Json::as_u64)
        .and_then(|y| u32::try_from(y).ok())
        .or_else(|| {
            release_date_node
                .or_else(|| v.beside_get("releaseDate"))
                .and_then(Json::as_str)
                .and_then(|d| d.get(..4))
                .and_then(|y| y.parse().ok())
        });
    let type_text = s(type_node);
    let kind = type_text.clone().or_else(|| s(album_type_node)).unwrap_or_default();
    let cover = picture_uri(cover_uri_node).or_else(|| picture_uri(cover_node?.get("uri")));
    let likes = likes_node
        .or_else(|| v.beside_get("likesCount"))
        .and_then(Json::as_u64)
        .unwrap_or(0);

    let labels_arr = labels_node.and_then(Json::as_array);
    let first_label = labels_arr.and_then(|a| a.first());
    let label = first_label.and_then(|l| l.get("name")).and_then(Json::as_str).unwrap_or("").to_string();
    let label_id_val = first_label.and_then(|l| l.get("id")).and_then(label_id);

    let about = matches!(type_text.as_deref(), Some("podcast" | "audiobook" | "fairy-tale")).then(|| {
        Box::new(AlbumAbout {
            description: plain_text(&s(description_node).unwrap_or_default()),
            explicit: s(content_warning_node).as_deref() == Some("explicit"),
            duration_sec: duration_sec_node.and_then(Json::as_u64).unwrap_or(0),
            labels: labels_arr
                .into_iter()
                .flatten()
                .filter_map(|l| match l.as_str() {
                    Some(name) => Some((None, name.to_string())),
                    None => Some((l.get("id").and_then(label_id), l.get("name")?.as_str()?.to_string())),
                })
                .collect(),
        })
    });

    Some(Album {
        id,
        title,
        artists: join_names(&artist_list),
        artist_list,
        year,
        kind,
        cover,
        likes,
        label,
        label_id: label_id_val,
        artist_cover,
        about,
    })
}

fn label_id(id: Json) -> Option<NonZeroU64> {
    match id.as_str() {
        Some(id) => id.parse().ok(),
        None => id.as_u64().and_then(NonZeroU64::new),
    }
}

pub(super) fn parse_playlist(v: Json) -> Option<Playlist> {
    let obj = v.as_object()?;
    let mut cover_node = None;
    let mut og_image_node = None;
    let mut owner_node = None;
    let mut uid_node = None;
    let mut kind_node = None;
    let mut title_node = None;
    let mut description_node = None;
    let mut modified_node = None;
    let mut derived_colors_node = None;
    let mut likes_node = None;
    let mut track_count_node = None;
    let mut generated_node = None;
    let mut visibility_node = None;

    for (key, val) in obj {
        match key {
            "cover" => cover_node = Some(val),
            "ogImage" => og_image_node = Some(val),
            "owner" => owner_node = Some(val),
            "uid" => uid_node = Some(val),
            "kind" => kind_node = Some(val),
            "title" => title_node = Some(val),
            "description" => description_node = Some(val),
            "modified" => modified_node = Some(val),
            "derivedColors" => derived_colors_node = Some(val),
            "likesCount" => likes_node = Some(val),
            "trackCount" => track_count_node = Some(val),
            "generatedPlaylistType" => generated_node = Some(val),
            "visibility" => visibility_node = Some(val),
            _ => {}
        }
    }

    let mut covers: Vec<String> = Vec::new();
    if let Some(c) = cover_node {
        if let Some(uri) = picture_uri(c.get("uri")) {
            covers.push(uri);
        } else if let Some(items) = c.get("itemsUri").and_then(Json::as_array) {
            covers.extend(items.iter().filter_map(|uri| picture_uri(Some(uri))).take(4));
        }
    }
    if covers.is_empty() {
        covers.extend(picture_uri(og_image_node));
    }

    let (mut owner_uid, mut owner_name, mut owner_login) = (None, None, None);
    if let Some(o_obj) = owner_node.and_then(Json::as_object) {
        for (key, val) in o_obj {
            match key {
                "uid" => owner_uid = Some(val),
                "name" => owner_name = Some(val),
                "login" => owner_login = Some(val),
                _ => {}
            }
        }
    }
    let uid = s(uid_node).or_else(|| s(owner_uid))?;
    let kind = s(kind_node)?;
    let login = s(owner_login).unwrap_or_default();
    let owner = s(owner_name).filter(|n| !n.is_empty()).unwrap_or_else(|| login.clone());
    let generated = generated_node.is_some_and(|t| !t.is_null()) || login.starts_with("yamusic-");

    Some(Playlist {
        uid,
        kind,
        title: s(title_node).unwrap_or_default(),
        owner,
        covers,
        description: s(description_node).unwrap_or_default(),
        modified: s(modified_node).unwrap_or_default(),
        color: hex_color(derived_colors_node.and_then(|c| c.get("average"))),
        likes: likes_node.or_else(|| v.beside_get("likesCount")).and_then(Json::as_u64).unwrap_or(0),
        login,
        track_count: track_count_node.or_else(|| v.beside_get("trackCount")).and_then(Json::as_u64).unwrap_or(0),
        generated,
        private: visibility_node.and_then(Json::as_str) == Some("private"),
    })
}

pub(super) fn parse_batch(v: Json, session: String) -> Res<Batch> {
    let batch_id = str_of(v, "batchId");
    let mut tracks = Vec::new();
    let mut liked = Vec::new();
    for it in v.get("sequence").and_then(|s| s.as_array()).into_iter().flatten() {
        if let Some(mut t) = it.or_beside("track").and_then(parse_track) {
            t.batch_id = batch_id.clone();
            if it.get("liked").and_then(|x| x.as_bool()) == Some(true) {
                liked.push(t.id.clone());
            }
            tracks.push(t);
        }
    }
    if tracks.is_empty() {
        return Err("волна вернула пустой список".into());
    }
    Ok(Batch { tracks, liked, batch_id, session, seeds: Vec::new() })
}

/// Карточка альбома в сетке: под названием исполнители и «2026 · Сингл».
pub fn album_card(a: &Album) -> Card {
    let year = a.year.map(|y| y.to_string()).unwrap_or_default();
    let kind = album_kind_word(&a.kind);
    Card {
        title: a.title.clone(),
        subtitle: a.artists.clone(),
        year: match (year.is_empty(), kind == album_kind_word("")) {
            (_, true) => year,
            (true, _) => kind.to_string(),
            (false, _) => format!("{year} · {kind}"),
        },
        likes: None,
        covers: a.cover.iter().cloned().collect(),
        round: false,
        explicit: false,
        target: target::album(&a.id),
        kind: a.kind.clone(),
        lines: Default::default(),
    }
}

fn track_count(n: u64) -> String {
    if n > 0 { crate::fmt::tracks_word(n) } else { String::new() }
}

pub fn playlist_card(p: &Playlist) -> Card {
    Card {
        title: p.title.clone(),
        subtitle: String::new(),
        year: String::new(),
        likes: None,
        covers: p.covers.clone(),
        round: false,
        explicit: false,
        target: target::playlist(&p.uid, &p.kind),
        kind: String::new(),
        lines: [p.description.clone(), track_count(p.track_count)],
    }
}

pub fn artist_card(a: &Artist) -> Card {
    Card {
        title: a.name.clone(),
        subtitle: String::new(),
        year: String::new(),
        likes: None,
        covers: a.cover.iter().cloned().collect(),
        round: true,
        explicit: false,
        target: target::artist(&a.id),
        kind: String::new(),
        lines: [track_count(a.tracks), super::catalog::genre_names(&a.genres)],
    }
}

/// Блок «Новый релиз» исполнителя: `{ release: { album, artists, releaseDate } }`.
pub(super) fn release_card(v: Json) -> Option<Card> {
    let rel = v.get("release")?;
    let al = rel.or_beside("album")?;
    let a = parse_album(al)?;
    let meta: Vec<String> = [crate::fmt::release_date(&str_of(rel, "releaseDate")), album_kind_word(&a.kind).to_string()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    Some(Card {
        title: a.title.clone(),
        subtitle: a.artists.clone(),
        year: meta.join(" · "),
        likes: None,
        covers: a.cover.iter().cloned().collect(),
        round: false,
        explicit: false,
        target: target::album(&a.id),
        kind: a.kind.clone(),
        lines: Default::default(),
    })
}

pub fn album_kind_word(kind: &str) -> &'static str {
    match kind {
        "single" => tr!("Сингл"),
        "compilation" => tr!("Сборник"),
        "podcast" => tr!("Подкаст"),
        "audiobook" => tr!("Аудиокнига"),
        _ => tr!("Альбом"),
    }
}

pub(super) fn parse_pin(v: Json) -> Option<Pin> {
    let d = v.get("data")?;
    let cover = |p: &str| d.pointer(p).and_then(|u| u.as_str()).map(String::from);
    Some(match v.get("type")?.as_str()? {
        "album_item" => Pin {
            title: str_of(d, "title"),
            subtitle: album_kind_word(&str_of(d, "albumType")).into(),
            cover: cover("/cover/uri"),
            round: false,
            target: target::album(s(d.get("id"))?),
        },
        "playlist_item" => Pin {
            title: str_of(d, "title"),
            subtitle: tr!("Плейлист").into(),
            cover: cover("/cover/uri"),
            round: false,
            target: target::playlist(s(d.get("uid"))?, s(d.get("kind"))?),
        },
        "artist_item" => Pin {
            title: str_of(d, "name"),
            subtitle: tr!("Артист").into(),
            cover: cover("/cover/uri"),
            round: true,
            target: target::artist(s(d.get("id"))?),
        },
        "wave_item" => Pin {
            title: str_of(d, "title"),
            subtitle: str_of(d, "header"),
            cover: cover("/agent/cover/uri").or_else(|| cover("/backgroundImageUrl")),
            round: true,
            target: format!("station:{}", str_of(d, "stationId")),
        },
        other => {
            crate::config::log(format!("закреп неизвестного типа {other}"));
            return None;
        }
    })
}

fn track_card(t: &Track) -> Card {
    Card {
        title: t.title.clone(),
        subtitle: t.artists.clone(),
        year: String::new(),
        likes: None,
        covers: t.cover.iter().cloned().collect(),
        round: false,
        explicit: t.explicit,
        target: match &t.album_id {
            Some(a) => format!("track:{}:{a}", t.id),
            None => format!("track:{}", t.id),
        },
        kind: String::new(),
        lines: Default::default(),
    }
}

pub fn parse_card(it: Json) -> Option<Card> {
    let (mut data_node, mut kind_node) = (None, None);
    for (k, v) in it.as_object()? {
        match k {
            "data" => data_node = Some(v),
            "type" => kind_node = Some(v),
            _ => {}
        }
    }
    let d = data_node?;
    let explicit = |v: Json| v.get("contentWarning").and_then(|c| c.as_str()) == Some("explicit");
    Some(match kind_node?.as_str()? {
        "album_item" | "non_music_album_item" => {
            let v = d.or_beside("album")?;
            let a = parse_album(v)?;
            Card {
                title: a.title.clone(),
                subtitle: a.artists.clone(),
                year: a.year.map(|y| y.to_string()).unwrap_or_default(),
                likes: None,
                covers: a.cover.iter().cloned().collect(),
                round: false,
                explicit: explicit(v),
                target: target::album(&a.id),
                kind: a.kind.clone(),
                lines: Default::default(),
            }
        }
        "liked_playlist_item" | "playlist_item" => {
            let v = d.or_beside("playlist")?;
            let p = parse_playlist(v)?;
            Card {
                title: p.title.clone(),
                subtitle: String::new(),
                year: String::new(),
                likes: d.get("likesCount").and_then(|x| x.as_u64()),
                covers: p.covers.clone(),
                round: false,
                explicit: false,
                target: target::playlist(&p.uid, &p.kind),
                kind: String::new(),
                lines: Default::default(),
            }
        }
        "artist_item" => {
            let a = parse_artist(d.get("artist")?)?;
            Card {
                title: a.name.clone(),
                subtitle: String::new(),
                year: String::new(),
                likes: None,
                covers: a.cover.iter().cloned().collect(),
                round: true,
                explicit: false,
                target: target::artist(&a.id),
                kind: String::new(),
                lines: Default::default(),
            }
        }
        "track_item" => track_card(&parse_track(d.get("track")?)?),
        "mix_card_item" => Card {
            title: str_of(d, "title"),
            subtitle: String::new(),
            year: String::new(),
            likes: None,
            covers: d
                .get("covers")
                .and_then(|c| c.as_array())
                .map(|a| a.iter().filter_map(|c| c.get("uri")?.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            round: false,
            explicit: false,
            target: d.pointer("/action/weblink").and_then(|w| w.as_str()).map(super::landing::web_target).unwrap_or_default(),
            kind: String::new(),
            lines: Default::default(),
        },
        _ => return None,
    })
}

pub(super) fn cards(v: Json) -> Vec<Card> {
    v.get("items").and_then(|i| i.as_array()).map(|a| a.iter().filter_map(parse_card).collect()).unwrap_or_default()
}

pub(super) fn search_history(v: Json) -> Vec<SearchHistoryEntry> {
    v.get("items")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|it| {
            if it.get("type").and_then(Json::as_str) == Some("track_item") {
                let track = it.get("data")?.or_beside("track")?;
                parse_track(track).map(SearchHistoryEntry::Track)
            } else {
                parse_card(it).map(SearchHistoryEntry::Card)
            }
        })
        .collect()
}

pub(super) fn tabs<T>(v: Json, key: &str, f: fn(Json) -> Option<T>) -> Vec<(String, Vec<T>)> {
    v.get("tabs")
        .and_then(|t| t.as_array())
        .map(|tabs| {
            tabs.iter()
                .map(|t| {
                    let items = t
                        .get("items")
                        .and_then(|i| i.as_array())
                        .map(|a| a.iter().filter_map(|i| f(i.get("data")?.or_beside(key)?)).collect())
                        .unwrap_or_default();
                    (str_of(t, "title"), items)
                })
                .filter(|(_, items): &(String, Vec<T>)| !items.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_top_artist(v: Json) -> Option<TopArtist> {
    Some(TopArtist {
        artist: parse_artist(v.get("artist")?)?,
        seconds: v.get("listenTimeSeconds").and_then(|x| x.as_u64()).unwrap_or(0),
        position: v.pointer("/top/position").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        progress: v.pointer("/top/progress").and_then(|x| x.as_str()).unwrap_or("same").to_string(),
    })
}

pub(super) fn results<T>(v: Json, key: &str, f: fn(Json) -> Option<T>) -> Vec<T> {
    v.pointer(&format!("/{key}/results"))
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(f).collect())
        .unwrap_or_default()
}

/// LRC как у оригинала: берётся первая метка строки, конец строки — метка следующей.
pub(super) fn parse_lrc(text: &str) -> Vec<SyncLine> {
    fn stamp(line: &str) -> Option<(f32, &str)> {
        let rest = line.trim_start().strip_prefix('[')?;
        let end = rest.find(']')?;
        let (m, sec) = rest[..end].split_once(':')?;
        let m: f32 = if m.is_empty() { 0.0 } else { m.parse().ok()? };
        let sec: f32 = if sec.is_empty() { 0.0 } else { sec.parse().ok()? };
        Some((m * 60.0 + sec, &rest[end + 1..]))
    }
    let tagged: Vec<(f32, &str)> = text.lines().filter_map(stamp).collect();
    let mut out = Vec::new();
    for (i, (from, rest)) in tagged.iter().enumerate() {
        if rest.is_empty() {
            continue;
        }
        out.push(SyncLine { from: *from, to: tagged.get(i + 1).map(|n| n.0), text: rest.trim().to_string() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use serde_json::json;

    #[test]
    fn removal_uses_unfiltered_server_order() {
        let track = parse_track(crate::api::json::tree(json!({"id": 7, "title": "A"}))).unwrap();
        let list = json!({"revision":12,"tracks":[{"id":1,"available":false},{"id":7,"albumId":3},{"id":7,"albumId":3}]});
        let selected = playlist_entry_track(crate::api::json::tree(list["tracks"][2].clone()), track.clone(), Some(12), 2);
        assert_eq!(playlist_remove_index(crate::api::json::tree(list.clone()), &selected), Ok(2));
        let mut changed = list.clone();
        changed["revision"] = json!(13);
        assert!(playlist_remove_index(crate::api::json::tree(changed.clone()), &selected).is_err());
        assert_eq!(playlist_remove_index(crate::api::json::tree(list.clone()), &track), Ok(1));
    }

    #[test]
    fn an_empty_cover_gives_way_to_the_spare_one() {
        let tree = |v: Value| crate::api::json::tree(v);
        let album = parse_album(tree(json!({"id": 1, "title": "A", "coverUri": null, "cover": {"uri": "a/%%"}}))).unwrap();
        assert_eq!(album.cover.as_deref(), Some("a/%%"));
        let artist = parse_artist(tree(json!({"id": 2, "name": "B", "cover": {"uri": ""}, "ogImage": "b/%%"}))).unwrap();
        assert_eq!(artist.cover.as_deref(), Some("b/%%"));
        let list = parse_playlist(tree(json!({"uid": 10, "kind": 3, "title": "P", "cover": {"uri": ""}, "ogImage": "c/%%"}))).unwrap();
        assert_eq!(list.covers, ["c/%%"]);
        assert_eq!(parse_track(tree(json!({"id": 1, "title": "T", "coverUri": ""}))).unwrap().cover, None);
    }

    #[test]
    fn album_label_link_requires_a_numeric_id() {
        let mut data = json!({
            "id": 1, "title": "Album", "labels": [{"id": 12, "name": "Label"}]
        });
        for (id, expected) in [
            (json!(12), Some(12)),
            (json!("12"), Some(12)),
            (Value::Null, None),
            (json!(0), None),
            (json!("12/other"), None),
        ] {
            data["labels"][0]["id"] = id;
            let album = parse_album(crate::api::json::tree(data.clone())).unwrap();
            assert_eq!(album.label, "Label");
            assert_eq!(album.label_id.map(NonZeroU64::get), expected);
        }
    }

    #[test]
    fn lrc() {
        let l = parse_lrc("[00:04.64] Uh, check\n[00:05.99] \n[01:15.26] Are you listening?\n[01:20.00]");
        assert_eq!(l.len(), 3);
        assert!((l[2].from - 75.26).abs() < 0.01);
        assert_eq!(l[2].to, Some(80.0));
        assert_eq!(l[0].to, Some(5.99));
        assert_eq!(l[1].text, "");
    }

    #[test]
    fn decomposed_artist() {
        let t = parse_track(crate::api::json::tree(json!({"id": 1, "title": "A", "artists": [
            {"id": 3, "name": "A & B", "decomposed": [{"id": 9, "name": "без разделителя"}, " & ", {"id": 4, "name": "B"}, ", "]},
            {"id": 5, "name": "C"}
        ]})))
        .unwrap();
        assert_eq!(t.artists, "A & B, C");
        let parts: Vec<&str> = t.artist_list[0].decomposed.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(parts, ["B"]);
        assert!(t.artist_list[1].decomposed.is_empty());
    }

    #[test]
    fn pic_size() {
        assert_eq!(pic("avatars.yandex.net/a/%%", 200), "https://avatars.yandex.net/a/200x200");
        let concert = |size| pic("https://avatars.mds.yandex.net/get-afishanew/1/a/%%", size);
        assert!(concert(200).ends_with("/400x400") && concert(650).ends_with("/700x700") && concert(1000).ends_with("/800x800"));
        let promo = "avatars.yandex.net/get-music-feed-promotion/1/a-landing.image/%%";
        assert_eq!(pic(promo, 356), "https://avatars.yandex.net/get-music-feed-promotion/1/a-landing.image/400x400");
        assert_eq!(pic(promo, 445), "https://avatars.yandex.net/get-music-feed-promotion/1/a-landing.image/800x800");
        assert_eq!(pic_wide(promo), "https://avatars.yandex.net/get-music-feed-promotion/1/a-landing.image/m1000x1000");
    }

    #[test]
    fn credits_and_html() {
        let v = json!({"credits": [
            {"title": "Исполнитель", "value": "почтисчастье"},
            {"title": "Автор музыки", "value": ""},
            {"title": "Лейбл", "value": "Свет и Тени"}]});
        assert_eq!(
            parse_credits(crate::api::json::tree(v.clone())),
            vec![("Исполнитель".to_string(), "почтисчастье".to_string()), ("Лейбл".to_string(), "Свет и Тени".to_string())]
        );
        assert!(parse_credits(crate::api::json::tree(json!({}))).is_empty());
        assert_eq!(
            plain_text("<p>Гость &laquo;А&raquo;</p><p>Ведущие: <b>Б</b> &amp; В<br/>Слушайте</p>"),
            "Гость «А»\nВедущие: Б & В\nСлушайте"
        );
        assert_eq!(plain_text("просто текст"), "просто текст");
        assert_eq!(plain_text("Привет <3<br>пока"), "Привет <3\nпока");
        assert_eq!(plain_text("2 < 3, а 5 > 4"), "2 < 3, а 5 > 4");
        assert_eq!(plain_text("a < b > c <!-- note -->ok"), "a < b > c ok");
    }

    #[test]
    fn album_disks() {
        let disks = |v: Value| album_tracks(crate::api::json::tree(v.clone())).iter().map(|t| t.disk).collect::<Vec<_>>();
        let t = |id: u32, vol: u32| json!({"id": id, "title": "t", "albums": [{"id": 1, "trackPosition": {"volume": vol, "index": 1}}]});
        // Один том — без заголовков.
        assert_eq!(disks(json!({"volumes": [[t(1, 1), t(2, 1)]]})), vec![None, None]);
        assert_eq!(disks(json!({"volumes": [[t(1, 1), t(2, 1)], [t(3, 2)], [t(4, 3), t(5, 3)]]})), vec![Some(1), None, Some(2), Some(3), None]);
        // Сезоны подкаста идут с последнего: номер берётся из `trackPosition.volume`.
        assert_eq!(disks(json!({"volumes": [[t(1, 3)], [t(2, 2), t(3, 2)], [t(4, 1)]]})), vec![Some(3), Some(2), None, Some(1)]);
        // Без `trackPosition` — номер тома по порядку; пустой том заголовка не получает.
        let bare = |id: u32| json!({"id": id, "title": "t"});
        assert_eq!(disks(json!({"volumes": [[bare(1)], [], [bare(2)]]})), vec![Some(1), Some(3)]);
    }

    #[test]
    fn track_kind() {
        let t = |kind: &str| parse_track(crate::api::json::tree(json!({"id": 1, "title": "A", "type": kind}))).unwrap();
        assert!(t("podcast-episode").is_episode());
        assert!(t("audiobook").is_chapter() && !t("audiobook").is_episode());
        // Сказка у оригинала — «О треке», не «О главе».
        assert!(!t("fairy-tale").is_chapter() && !t("fairy-tale").is_episode());
        assert!(!t("music").is_episode() && !t("music").is_chapter());
        let plain = parse_track(crate::api::json::tree(json!({"id": 1, "title": "A"}))).unwrap();
        assert!(!plain.is_episode() && !plain.is_chapter());
        assert!(t("podcast-episode").is_nonmusic() && t("fairy-tale").is_nonmusic() && !plain.is_nonmusic());
        let ep = parse_track(crate::api::json::tree(json!({"id": 1, "title": "A", "rememberPosition": true, "streamProgress": {"endPositionSec": 754, "everFinished": false}})))
            .unwrap();
        assert_eq!((ep.remember_position, ep.stream_progress, plain.remember_position, plain.stream_progress), (true, Some(754.0), false, None));
    }

    #[test]
    fn podcast_about_and_dates() {
        let a = parse_album(crate::api::json::tree(json!({"id": 1, "title": "P", "type": "podcast", "description": "Раз&laquo;два&raquo;<br>три",
            "contentWarning": "explicit", "labels": [{"id": 7, "name": "L"}, "Без id"]})))
        .unwrap();
        let about = a.about.unwrap();
        assert_eq!(about.description, "Раз«два»\nтри");
        assert!(about.explicit);
        assert_eq!(about.labels, vec![(NonZeroU64::new(7), "L".to_string()), (None, "Без id".to_string())]);
        assert!(parse_album(crate::api::json::tree(json!({"id": 1, "title": "A", "type": "album"}))).unwrap().about.is_none());
        let day = |d: &str| parse_track(crate::api::json::tree(json!({"id": 1, "title": "A", "pubDate": d}))).unwrap().pub_date;
        assert_eq!(day("2026-11-24"), chrono::NaiveDate::from_ymd_opt(2026, 11, 24));
        // С поясом — день по местному времени, как `new Date(pubDate)` у оригинала.
        let local = chrono::DateTime::parse_from_rfc3339("2026-11-24T12:00:00+00:00").unwrap().with_timezone(&chrono::Local).date_naive();
        assert_eq!(day("2026-11-24T12:00:00+00:00"), Some(local));
        assert_eq!(day("вчера"), None);
    }

    #[test]
    fn cutout_like_vibe_page() {
        let artist = json!({"id": 2, "name": "B", "cutoutCover": {"uri": "avatars.yandex.net/artist/%%"}});
        // Сначала фото релиза, иначе фото главного исполнителя; размер orig.
        let release = parse_track(crate::api::json::tree(json!({"id": 1, "title": "A", "artists": [artist], "cutoutCover": {"uri": "avatars.yandex.net/release/%%"}}))).unwrap();
        assert_eq!(release.cutout_url().as_deref(), Some("https://avatars.yandex.net/release/orig"));
        let own = parse_track(crate::api::json::tree(json!({"id": 1, "title": "A", "artists": [artist]}))).unwrap();
        assert_eq!(own.cutout_url().as_deref(), Some("https://avatars.yandex.net/artist/orig"));
        // Без главного исполнителя фото нет.
        let none = parse_track(crate::api::json::tree(json!({"id": 1, "title": "A", "cutoutCover": {"uri": "avatars.yandex.net/release/%%"}}))).unwrap();
        assert_eq!(none.cutout_url(), None);
    }

    #[test]
    fn vibe_room_plays_both_seeds() {
        let draft = json!({"id": "r1", "members": [{"cover": {"uri": "a/%%"}}], "status": "DRAFT"});
        assert_eq!(parse_vibe_room(crate::api::json::tree(draft.clone())), None);
        let room = parse_vibe_room(crate::api::json::tree(json!({
            "id": "r2",
            "members": [{"cover": {"uri": "a/%%"}}, {"name": "B"}],
            "wave": {"name": "A x B", "seeds": ["multivibe:x", "multivibe:y"]},
        })))
        .unwrap();
        assert_eq!(room.name, "A x B");
        assert_eq!(room.avatars, vec![Some("a/%%".to_string()), None]);
        assert_eq!(room.station(), "multivibe:x,multivibe:y");
    }

    #[test]
    fn parse_playlist_reads_visibility() {
        let priv_pl = parse_playlist(crate::api::json::tree(json!({"uid": 10, "kind": 3, "title": "Мне нравится", "visibility": "private"}))).unwrap();
        assert!(priv_pl.private);
        let pub_pl = parse_playlist(crate::api::json::tree(json!({"uid": 10, "kind": 5, "title": "Рок", "visibility": "public"}))).unwrap();
        assert!(!pub_pl.private);
        let def_pl = parse_playlist(crate::api::json::tree(json!({"uid": 10, "kind": 6, "title": "По умолчанию"}))).unwrap();
        assert!(!def_pl.private);
    }

    #[test]
    fn search_history_keeps_tracks_and_entities() {
        let v = json!({
            "items": [
                {"type": "track_item", "data": {"track": {"id": 42, "title": "Pray For Me", "version": "Remix", "durationMs": 211000, "contentWarning": "explicit", "artists": [{"id": 7, "name": "The Weeknd"}], "albums": [{"id": 9}]}}},
                {"type": "artist_item", "data": {"artist": {"id": 7, "name": "The Weeknd"}}},
                {"type": "non_music_album_item", "data": {"album": {"id": 15, "title": "Подкаст", "type": "podcast"}}}
            ]
        });
        let items = search_history(crate::api::json::tree(v.clone()));
        assert_eq!(items.len(), 3);
        let t = items[0].track().expect("track");
        assert_eq!((t.id.as_str(), t.version.as_str(), t.duration_ms, t.explicit), ("42", "Remix", 211000, true));
        assert_eq!(items[0].to_card().target, "track:42:9");
        assert_eq!(items[1].to_card().target, "artist:7");
        assert!(items[1].to_card().round);
        assert_eq!(items[2].to_card().target, "album:15");
        assert_eq!(items[2].to_card().kind, "podcast");
    }

    #[test]
    fn fast_plain_text_and_local_day_match_reference() {
        let ref_plain = |html: &str| {
            let mut out = String::with_capacity(html.len());
            let mut rest = html;
            while let Some(i) = rest.find('<') {
                out.push_str(&rest[..i]);
                let Some(j) = rest[i..].find('>') else {
                    out.push_str(&rest[i..]);
                    rest = "";
                    break;
                };
                let tag = rest[i + 1..i + j].trim_start_matches('/').to_ascii_lowercase();
                let name = tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
                if matches!(name, "br" | "p" | "div" | "li") && !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
                rest = &rest[i + j + 1..];
            }
            out.push_str(rest);
            let out = out
                .replace("&nbsp;", "\u{a0}")
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&laquo;", "«")
                .replace("&raquo;", "»")
                .replace("&mdash;", "—")
                .replace("&ndash;", "–")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&");
            out.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim().to_string()
        };
        for sample in [
            "",
            "  <p>Привет &amp;lt;мир&amp;gt; &mdash; &ndash; &quot;тест&quot; &#39;x&#39;</p>  ",
            "A &nbsp; <BR class='x'>B  \r\n<div>C &unknown; &</div><li>D</li>",
            "&lt;br&gt; не перенос <unclosed",
            "1 < 2 &amp; 3 &mdash; ok",
            "a < b < c &laquo;x&raquo;",
        ] {
            assert_eq!(plain_text(sample), ref_plain(sample), "{sample:?}");
        }

        let ref_day = |iso: &str| match chrono::DateTime::parse_from_rfc3339(iso) {
            Ok(t) => Some(t.with_timezone(&chrono::Local).date_naive()),
            Err(_) => chrono::NaiveDate::parse_from_str(iso.get(..10)?, "%Y-%m-%d").ok(),
        };
        for iso in [
            "2026-11-24",
            "2026-11-24T00:00:00Z",
            "2026-11-24t23:59:59.123456789+03:00",
            "2026-01-01T00:30:00-05:00",
            "2026-11-24T23:30:00\u{2212}03:00",
            "2026-12-31 23:30:00z",
            "2026-11-24 extra",
            "2026-02-30",
            "2026-11-24T25:00:00Z",
            "вчера",
            "",
        ] {
            assert_eq!(local_day(iso), ref_day(iso), "{iso:?}");
        }

        // Single-pass parse_track keeps `or_beside` artists and zero-alloc `bests` matching.
        let reply = crate::api::json::Reply::parse(
            json!({
                "artists": [{"id": 9, "name": "Beside Artist"}],
                "track": {"id": 42, "title": "Song", "albums": [{"id": 7, "title": "Alb", "bests": [10, 42, "99"]}]}
            })
            .to_string(),
        )
        .unwrap();
        let t = parse_track(reply.root().or_beside("track").unwrap()).unwrap();
        assert_eq!(t.artists, "Beside Artist");
        assert!(t.best);
    }

    #[test]
    fn parse_batch_reads_sibling_track_parameters() {
        let v = crate::api::json::tree(json!({
            "batchId": "b1",
            "sequence": [{
                "liked": true,
                "trackParameters": { "hue": 142.5, "energy": 0.8 },
                "track": { "id": "42", "title": "Wave Track" }
            }]
        }));
        let batch = parse_batch(v, "s1".into()).unwrap();
        assert_eq!(batch.tracks.len(), 1);
        assert_eq!(batch.liked, ["42"]);
        let mood = batch.tracks[0].mood.expect("sibling trackParameters");
        assert_eq!(mood.hue, 142.5);
        assert_eq!(mood.energy, 0.8);
    }
}
