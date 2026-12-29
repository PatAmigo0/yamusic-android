//! Каталог: альбомы, исполнители, чарт, поиск, лирика, сведения о треках и подкасты.

use reqwest::Method;
use super::json::{Json, Reply};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use super::client::{is_auth_error, is_network_error, joined, now, Optional, sign, Api, Replies};
use super::types::{
    album_card, album_tracks, artist_card, cards, parse_album, parse_artist, parse_credits, parse_lrc, parse_playlist, parse_track,
    plain_text, playlist_card, release_card, results, s, search_history, str_of, Album, Artist, ArtistFull, Card, ChartTrack, Lyrics, Res,
    Search, SearchLanding, Track, TrackInfo,
};
use crate::data::shelf::TrackShelf;

/// Сколько треков сервер отдаёт за запрос.
const TRACKS_IN_BATCH: usize = 250;
/// Сколько таких запросов идёт сразу. Больше не нужно: дальше упираемся в канал.
const BATCHES_AT_ONCE: usize = 4;

/// Названия жанров по id, для классического интерфейса.
static GENRES: OnceLock<HashMap<String, String>> = OnceLock::new();

/// «Альтернатива, Русский рэп»; незнакомые жанры пропускаются.
pub fn genre_names(ids: &[String]) -> String {
    let Some(all) = GENRES.get() else { return String::new() };
    ids.iter().filter_map(|id| all.get(id).map(String::as_str)).collect::<Vec<_>>().join(", ")
}

fn collect_genres(list: Json, out: &mut HashMap<String, String>) {
    for g in list.as_array().into_iter().flatten() {
        let title = [str_of(g, "fullTitle"), str_of(g, "title")].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
        out.insert(str_of(g, "id"), title);
        collect_genres(g.get("subGenres").unwrap_or(Json::NULL), out);
    }
}

fn collect_artist_tracks(mut fetch: impl FnMut(usize) -> Res<Reply>) -> Res<Vec<Track>> {
    let mut tracks: Vec<Track> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut received = 0;
    for page in 0.. {
        let data = fetch(page)?;
        let Some(items) = data.get("tracks").and_then(Json::as_array) else { break };
        let before = tracks.len();
        tracks.extend(items.iter().filter_map(parse_track).filter(|t| seen.insert(t.id.clone())));
        received += items.len() as u64;
        let total = data.pointer("/pager/total").and_then(Json::as_u64);
        // Промежуточная страница может повторить прошлую: верим общему числу, если оно есть.
        if items.is_empty() || total.map_or(items.len() < 100 || tracks.len() == before, |total| received >= total) {
            break;
        }
    }
    Ok(tracks)
}

impl Api {
    /// Трейлер исполнителя, альбома или плейлиста: заголовок и несколько треков.
    pub fn trailer(&self, path: &str) -> Res<(String, Vec<Track>)> {
        let v = self.get_raw(&format!("/{path}/trailer"))?;
        let t = v.get("trailer").unwrap_or(v.root());
        let title = t.get("title").and_then(|x| x.as_str()).unwrap_or("Трейлер").to_string();
        let tracks: Vec<Track> = t
            .get("tracks")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().filter_map(parse_track).collect())
            .or_else(|| v.get("track").and_then(parse_track).map(|t| vec![t]))
            .unwrap_or_default();
        if tracks.is_empty() {
            return Err("трейлер недоступен".into());
        }
        Ok((title, tracks))
    }

    pub fn search_landing(&self) -> Res<SearchLanding> {
        let page = Optional::default();
        let part = |path: &'static str| page.part(self.get_raw(path));
        let (sug, chart, mixes, missed, new_playlists, history) = std::thread::scope(|sc| {
            let [sug, chart, missed, new_playlists, history] = [
                "/search/suggestions/q2v",
                "/landing/block/chart",
                "/landing/block/editorial/compilation/foreign",
                "/landing-blocks/new-playlists",
                "/landing-blocks/history",
            ]
            .map(|path| sc.spawn(move || part(path)));
            let mixes = part("/landing/block/mixes/mixes_music");
            (joined(sug), joined(chart), mixes, joined(missed), joined(new_playlists), joined(history))
        });
        let (sug, chart) = (sug?, chart?);
        Ok(SearchLanding {
            suggestions: sug
                .get("items")
                .and_then(|i| i.as_array())
                .map(|a| a.iter().filter_map(|x| x.get("query")?.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            mixes: cards(mixes?.root()),
            missed: cards(missed?.root()),
            new_playlists: cards(new_playlists?.root()),
            chart: chart
                .pointer("/chart/tracks")
                .and_then(|t| t.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            Some(ChartTrack {
                                track: parse_track(x.get("track")?)?,
                                position: x.pointer("/chart/position").and_then(|p| p.as_u64()).unwrap_or(0) as u32,
                                progress: x.pointer("/chart/progress").and_then(|p| p.as_str()).unwrap_or("same").to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            history: search_history(history?.root()),
        })
    }

    /// Очистить историю поиска пользователя.
    pub fn clear_search_history(&self, uid: &str) -> Res<()> {
        let (status, text) = self.send_text(self.desktop_req(Method::GET, &format!("/users/{uid}/search-history/clear")))?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {status}: {}", text.chars().take(120).collect::<String>()))
        }
    }

    pub fn artist_full(&self, id: &str) -> Res<ArtistFull> {
        let page = Optional::default();
        let part = |path: &str| self.get_raw(&format!("/artists/{id}/{path}"));
        let block = |name: &str| page.part(part(&format!("blocks/{name}"))).map(|v| cards(v.root()));
        // Блоки друг от друга не зависят: страница ждёт самый долгий из них, а не все по очереди.
        let (info, tracks, fam, [studio, albums, playlists, compilations, similar], release) = std::thread::scope(|sc| {
            let tracks = sc.spawn(|| page.part(part("tracks")));
            let fam = sc.spawn(|| page.part(part("familiar-you/info?withWaveInfo=true&withCollectionInfo=true")));
            let blocks = ["artist-studio-albums", "artist-albums", "artist-playlists", "artist-compilations", "similar-artists"]
                .map(|name| sc.spawn(move || block(name)));
            let release = sc.spawn(|| page.part(part("blocks/artist-release")).map(|v| release_card(v.root())));
            (part("info"), joined(tracks), joined(fam), blocks.map(joined), joined(release))
        });
        let (info, tracks, fam, release) = (info?, tracks?, fam?, release?);
        let (studio, albums, playlists, compilations, similar) = (studio?, albums?, playlists?, compilations?, similar?);
        let a = info.get("artist").and_then(parse_artist).ok_or("нет данных об исполнителе")?;
        // Сервер отдаёт альбомы вперемешку, у оригинала новые идут первыми (#52).
        let by_year = |mut v: Vec<Card>| {
            v.sort_by_key(|c| std::cmp::Reverse(c.year.get(..4).and_then(|y| y.parse::<u32>().ok()).unwrap_or(0)));
            v
        };
        Ok(ArtistFull {
            id: a.id.clone(),
            name: a.name.clone(),
            cover: a.cover.clone(),
            color: a.color,
            listeners: info.pointer("/stats/lastMonthListeners").and_then(|x| x.as_u64()),
            popular: tracks.get("tracks").and_then(|t| t.as_array()).map(|a| a.iter().filter_map(parse_track).take(5).collect()).unwrap_or_default(),
            familiar_tracks: fam.pointer("/collection/trackCount").and_then(|x| x.as_u64()).unwrap_or(0)
                + fam.pointer("/wave/trackCount").and_then(|x| x.as_u64()).unwrap_or(0),
            familiar_albums: fam.pointer("/collection/albumCount").and_then(|x| x.as_u64()).unwrap_or(0),
            studio: by_year(studio),
            albums: by_year(albums),
            playlists,
            compilations,
            similar,
            release,
            unsure: page.is_unsure(),
        })
    }

    /// Всё содержимое блока лендинга: первая страница, 100 карточек.
    pub fn block_entities(&self, id: &str) -> Res<Vec<Card>> {
        Ok(cards(self.get_raw(&format!("/landing/block/{id}/entities?page=0&pageSize=100"))?.root()))
    }

    /// Подкатегория подкастов (`/non-music/category/<id>/albums`): название и подкасты.
    pub fn nonmusic_category(&self, id: &str) -> Res<(String, Vec<Card>)> {
        let v = self.get_raw(&format!("/non-music/category/{id}/albums"))?;
        let ids: Vec<String> = v.get("albums").and_then(|a| a.as_array()).into_iter().flatten().filter_map(|x| s(Some(x))).collect();
        let mut cards = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(100) {
            let v = self.get("/albums", &[("album-ids", &chunk.join(","))])?;
            cards.extend(v.as_array().into_iter().flatten().filter_map(parse_album).map(|a| album_card(&a)));
        }
        Ok((str_of(v.root(), "title"), cards))
    }

    /// «Моя полка» (`/collection/shelf` оригинала): недавно прослушанное и отложенное.
    pub fn bookshelf(&self) -> Res<Vec<(String, Vec<Card>)>> {
        ["recently-played", "liked"]
            .iter()
            .map(|part| {
                let v = self.get_raw(&format!("/non-music/bookshelf/{part}"))?;
                let cards = v
                    .get("entities")
                    .and_then(|e| e.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|e| parse_album(e.get("album")?))
                    .map(|a| album_card(&a))
                    .collect();
                Ok((str_of(v.root(), "title"), cards))
            })
            .collect()
    }

    /// «Новые выпуски» с полки: выпуски из блоков `non-music/new-episodes`.
    pub fn new_episodes(&self) -> Res<(String, Vec<Track>)> {
        let v = self.get_raw("/non-music/new-episodes")?;
        let tracks = v
            .get("blocks")
            .and_then(|b| b.as_array())
            .into_iter()
            .flatten()
            .filter_map(|b| b.get("entities")?.as_array())
            .flatten()
            .filter_map(|e| parse_track(e.get("track")?))
            .collect();
        Ok((str_of(v.root(), "title"), tracks))
    }

    /// Подборка (`/tag/autumn`): название тега и его плейлисты.
    pub fn tag_playlists(&self, id: &str) -> Res<(String, Vec<Card>)> {
        let v = self.get_raw(&format!("/tags/{id}/playlist-ids"))?;
        let title = v.pointer("/tag/name").and_then(|t| t.as_str()).unwrap_or("").to_string();
        let ids: Vec<String> = v
            .get("ids")
            .and_then(|i| i.as_array())
            .into_iter()
            .flatten()
            .filter_map(|x| Some(format!("{}:{}", s(x.get("uid"))?, s(x.get("kind"))?)))
            .collect();
        if ids.is_empty() {
            return Ok((title, Vec::new()));
        }
        let v = self.get_raw(&format!("/playlists?resumeStream=false&playlistIds={}", ids.join(",")))?;
        let cards = v
            .get("playlists")
            .and_then(|p| p.as_array())
            .into_iter()
            .flatten()
            .filter_map(|x| Some(Card { likes: x.get("likesCount").and_then(|l| l.as_u64()), ..playlist_card(&parse_playlist(x)?) }))
            .collect();
        Ok((title, cards))
    }

    /// Пост (`/post/ID`, FeedPromoPage оригинала): заголовок, описание и его плейлисты, альбомы или исполнители.
    pub fn promotion(&self, id: &str) -> Res<(String, String, Vec<Card>)> {
        let v = self.get_raw(&format!("/feed/promotions/{id}"))?;
        let kind = str_of(v.root(), "promotionType");
        let items = v.get(&kind).and_then(Json::as_array);
        let cards = items.into_iter().flatten().filter_map(|item| promotion_card(&kind, item)).collect();
        Ok((str_of(v.root(), "title"), str_of(v.root(), "description"), cards))
    }

    /// Все альбомы исполнителя: discography-albums, direct-albums или also-albums.
    pub fn artist_albums(&self, id: &str, path: &str) -> Res<Vec<Card>> {
        let v = self.get_raw(&format!("/artists/{id}/{path}?page=0&page-size=200&sort-by=year"))?;
        Ok(v.get("albums").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(parse_album).map(|a| album_card(&a)).collect()).unwrap_or_default())
    }

    pub fn label_albums(&self, id: &str, limit: usize, by_popularity: bool) -> Res<Vec<Card>> {
        let page_size = limit.to_string();
        let sort = if by_popularity { "rating" } else { "year" };
        let v = self.get(&format!("/labels/{id}/albums"), &[("page", "0"), ("pageSize", &page_size), ("sortBy", sort), ("sortOrder", "desc")])?;
        Ok(v.get("albums").and_then(Json::as_array).into_iter().flatten().filter_map(parse_album).map(|a| album_card(&a)).collect())
    }

    pub fn label_artists(&self, id: &str, limit: usize) -> Res<Vec<Card>> {
        let page_size = limit.to_string();
        let v = self.get(&format!("/labels/{id}/artists"), &[("page", "0"), ("pageSize", &page_size)])?;
        Ok(v.get("artists").and_then(Json::as_array).into_iter().flatten().filter_map(parse_artist).map(|a| artist_card(&a)).collect())
    }

    pub fn similar_artists(&self, id: &str) -> Res<Vec<Card>> {
        let v = self.get_raw(&format!("/artists/{id}/similar"))?;
        Ok(v.get("similarArtists")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().filter_map(parse_artist).map(|a| artist_card(&a)).collect())
            .unwrap_or_default())
    }

    /// Похожие треки, как в блоке под плеером телефона.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn similar_tracks(&self, track_id: &str) -> Res<Vec<Track>> {
        let v = self.get(&format!("/tracks/{track_id}/similar"), &[])?;
        Ok(v.get("similarTracks").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(parse_track).collect()).unwrap_or_default())
    }

    /// Исполнитель и сколько человек слушали его за месяц.
    pub fn artist_brief(&self, id: &str) -> Res<(Artist, Option<u64>)> {
        let info = self.get_raw(&format!("/artists/{id}/brief-info"))?;
        let a = info.get("artist").and_then(parse_artist).ok_or("нет данных об исполнителе")?;
        Ok((a, info.pointer("/stats/lastMonthListeners").and_then(|x| x.as_u64())))
    }

    /// Имя исполнителя по id для восстановления источника.
    pub fn artist_title(&self, id: &str) -> Option<String> {
        self.artist_brief(id).ok().map(|(a, _)| a.name).filter(|n| !n.is_empty())
    }

    /// Треки в порядке `ids`. Описания, которые уже есть на диске, из сети не едут.
    pub fn tracks(&self, ids: &[String]) -> Res<Vec<Track>> {
        let mut tracks = match &self.replies {
            Replies::Network => self.ask_tracks(ids, |_| {})?,
            Replies::Record(store) => {
                let shelf = TrackShelf::new(store, self.token());
                let mut tracks = shelf.fresh(ids);
                let have: HashSet<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
                let missing: Vec<String> = ids.iter().filter(|id| !have.contains(id.as_str())).cloned().collect();
                // Что успело прийти до обрыва, второй раз не понадобится.
                tracks.extend(self.forgetting().ask_tracks(&missing, |arrived| shelf.add(arrived))?);
                tracks
            }
            Replies::Replay(store) => {
                let tracks = TrackShelf::new(store, self.token()).known(ids);
                if tracks.is_empty() && !ids.is_empty() {
                    return Err("треков нет на диске".into());
                }
                tracks
            }
        };
        let place: HashMap<&str, usize> = ids.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
        tracks.sort_by_cached_key(|t| place.get(t.id.as_str()).copied().unwrap_or(usize::MAX));
        Ok(tracks)
    }

    /// `on_arrived` получает треки по мере прихода.
    fn ask_tracks(&self, ids: &[String], on_arrived: impl Fn(&[Track])) -> Res<Vec<Track>> {
        let batches: Vec<&[String]> = ids.chunks(TRACKS_IN_BATCH).collect();
        let mut out = Vec::with_capacity(ids.len());
        for together in batches.chunks(BATCHES_AT_ONCE) {
            let [first, rest @ ..] = together else { break };
            let loaded: Vec<Res<Vec<Track>>> = std::thread::scope(|sc| {
                let rest: Vec<_> = rest.iter().map(|ids| sc.spawn(|| self.track_batch(ids))).collect();
                std::iter::once(self.track_batch(first)).chain(rest.into_iter().map(joined)).collect()
            });
            let (arrived, failed): (Vec<_>, Vec<_>) = loaded.into_iter().partition(Result::is_ok);
            let before = out.len();
            out.extend(arrived.into_iter().flatten().flatten());
            on_arrived(&out[before..]);
            if let Some(Err(e)) = failed.into_iter().next() {
                return Err(e);
            }
        }
        Ok(out)
    }

    fn track_batch(&self, ids: &[String]) -> Res<Vec<Track>> {
        let v = self.send(self.req(Method::POST, "/tracks").form(&[("track-ids", ids.join(","))]))?;
        Ok(v.as_array().into_iter().flatten().filter_map(parse_track).collect())
    }

    pub fn search(&self, text: &str, kind: &str) -> Res<Search> {
        let v = self.get("/search", &[("text", text), ("type", kind), ("page", "0"), ("nocorrect", "false")])?;
        Ok(parse_search(v.root()))
    }

    /// Подсказки поиска: лучший результат и варианты запроса.
    pub fn search_suggest(&self, part: &str) -> Res<(Option<Card>, Vec<String>)> {
        let v = self.get("/search/suggest", &[("part", part)])?;
        let best = v.get("best").and_then(|b| {
            let item = b.get("result")?;
            Some(match b.get("type")?.as_str()? {
                "artist" => Card { subtitle: "исполнитель".into(), ..artist_card(&parse_artist(item)?) },
                "album" | "podcast" => Card { subtitle: "альбом".into(), ..album_card(&parse_album(item)?) },
                "playlist" => Card { subtitle: "плейлист".into(), ..playlist_card(&parse_playlist(item)?) },
                "track" => {
                    let t = parse_track(item)?;
                    Card {
                        title: t.title,
                        subtitle: "трек".into(),
                        covers: t.cover.into_iter().collect(),
                        target: super::target::album(&t.album_id?),
                        ..Default::default()
                    }
                }
                _ => return None,
            })
        });
        let texts = v.get("suggestions").and_then(|s| s.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect());
        Ok((best, texts.unwrap_or_default()))
    }

    /// Страница классического интерфейса: десктопному клиенту блоки приходят урезанными.
    pub fn classic_landing(&self, path: &str) -> Res<Reply> {
        self.get(path, &[])
    }

    /// Названия жанров; загружаются один раз за запуск.
    pub fn load_genres(&self) -> Res<()> {
        if GENRES.get().is_none() {
            let mut out = HashMap::new();
            collect_genres(self.get("/genres", &[])?.root(), &mut out);
            let _ = GENRES.set(out);
        }
        Ok(())
    }

    /// «Знакомое вам» у исполнителя: сначала треки из коллекции, потом слышанные в Моей волне.
    pub fn artist_familiar(&self, id: &str) -> Res<Vec<Track>> {
        let v = self.get_raw(&format!("/artists/{id}/familiar-you?waveTracksLimit=100&collectionTracksLimit=100&collectionAlbumsLimit=20"))?;
        let mut seen = std::collections::HashSet::new();
        let tracks = ["/collection/tracks", "/wave/tracks"]
            .iter()
            .filter_map(|p| v.pointer(p).and_then(|t| t.as_array()))
            .flatten()
            .filter_map(|x| parse_track(x.get("track").unwrap_or(x)))
            .filter(|t| seen.insert(t.id.clone()))
            .collect();
        Ok(tracks)
    }

    pub fn artist_tracks(&self, id: &str) -> Res<Vec<Track>> {
        collect_artist_tracks(|page| self.get_raw(&format!("/artists/{id}/tracks?page={page}&page-size=100")))
    }

    pub fn album(&self, id: &str) -> Res<(Album, Vec<Track>)> {
        let v = self.get(&format!("/albums/{id}/with-tracks"), &[])?;
        let album = parse_album(v.root()).ok_or("нет данных об альбоме")?;
        Ok((album, album_tracks(v.root())))
    }

    /// Название альбома по id без загрузки списка треков.
    pub fn album_title(&self, id: &str) -> Option<String> {
        let v = self.get(&format!("/albums/{id}"), &[]).ok()?;
        let title = str_of(v.root(), "title");
        (!title.is_empty()).then_some(title)
    }

    pub fn lyrics(&self, track_id: &str) -> Res<Lyrics> {
        let mut out = Lyrics::default();
        for format in ["LRC", "TEXT"] {
            let ts = now().as_secs().to_string();
            let sg = sign(&format!("{track_id}{ts}"))?;
            let v = match self.get(&format!("/tracks/{track_id}/lyrics"), &[("format", format), ("timeStamp", &ts), ("sign", &sg)]) {
                Ok(v) => v,
                // Синхронного текста нет у многих треков — тогда берётся обычный.
                Err(e) if format == "LRC" && !is_network_error(&e) && !is_auth_error(&e) => continue,
                // 404 — у трека нет текста вообще: это не ошибка, показываем пустой.
                Err(e) if e.starts_with("HTTP 404") => return Ok(out),
                Err(e) => return Err(e),
            };
            let url = v.get("downloadUrl").and_then(|u| u.as_str());
            if url.is_none() && format == "LRC" {
                continue;
            }
            let (status, text) = self.send_text(self.http.get(url.ok_or("нет ссылки на текст")?))?;
            if !status.is_success() && format == "LRC" {
                continue;
            }
            if !status.is_success() {
                return Err(format!("текст: HTTP {status}"));
            }
            out.writers = v
                .get("writers")
                .and_then(|w| w.as_array())
                .map(|w| w.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            out.source = v.pointer("/major/prettyName").and_then(|m| m.as_str()).unwrap_or("").to_string();
            if format == "LRC" {
                out.synced = parse_lrc(&text);
                if !out.synced.is_empty() {
                    return Ok(out);
                }
            } else {
                out.text = text.lines().map(|l| l.trim_end().to_string()).collect();
            }
        }
        Ok(out)
    }

    /// Участники записи для окна «О треке».
    pub fn track_credits(&self, id: &str) -> Res<Vec<(String, String)>> {
        Ok(parse_credits(self.get(&format!("/tracks/{id}/credits"), &[])?.root()))
    }

    /// `tracks/{id}:{albumId}/full-info`: описание и альбом выпуска или главы.
    pub fn track_full_info(&self, id: &str, album: Option<&str>) -> Res<TrackInfo> {
        let path = match album {
            Some(a) => format!("/tracks/{id}:{a}/full-info"),
            None => format!("/tracks/{id}/full-info"),
        };
        let v = self.get(&path, &[])?;
        let t = v.get("track").unwrap_or(v.root());
        let album = t.pointer("/albums/0");
        Ok(TrackInfo {
            short_description: str_of(t, "shortDescription"),
            album_id: album.and_then(|a| s(a.get("id"))),
            album_title: album.map(|a| str_of(a, "title")).unwrap_or_default(),
        })
    }

    /// Описание выпуска (`tracks/{id}/supplement`), текстом.
    pub fn track_supplement(&self, id: &str) -> Res<String> {
        let v = self.get(&format!("/tracks/{id}/supplement"), &[])?;
        Ok(plain_text(&str_of(v.root(), "description")))
    }
}


fn parse_search(v: Json) -> Search {
    Search {
        tracks: results(v, "tracks", parse_track),
        artists: results(v, "artists", parse_artist),
        albums: results(v, "albums", parse_album),
        playlists: results(v, "playlists", parse_playlist),
        podcasts: results(v, "podcasts", parse_album),
        podcast_episodes: results(v, "podcast_episodes", parse_track),
    }
}

/// Карточка из списка поста: `{"playlist": …}`, `{"album": …}` или `{"artist": …}`.
// Десктопному клиенту элементы приходят без обёртки `{"album": …}`, мобильному — с ней.
fn promotion_card(kind: &str, item: Json) -> Option<Card> {
    match kind {
        "playlists" => Some(playlist_card(&parse_playlist(item.get("playlist").unwrap_or(item))?)),
        "albums" => Some(album_card(&parse_album(item.get("album").unwrap_or(item))?)),
        _ => Some(artist_card(&parse_artist(item.get("artist").unwrap_or(item))?)),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artist_catalog_keeps_server_order_beyond_ten_pages() {
        let tracks = collect_artist_tracks(|page| {
            let first = page * 100;
            let tracks: Vec<_> = (first..(first + 100).min(1002))
                .map(|i| serde_json::json!({"id": 2000 - i, "title": "Track"}))
                .collect();
            Ok(serde_json::json!({"tracks": tracks, "pager": {"total": 1002}}).into())
        })
        .unwrap();
        assert_eq!(tracks.len(), 1002);
        assert!(tracks.iter().enumerate().all(|(i, t)| t.id == (2000 - i).to_string()));
    }

    #[test]
    fn promotion_items_with_and_without_wrapper() {
        let album = serde_json::json!({"id": 45032928, "title": "HYPNOTIZE", "artists": [{"id": 8735506, "name": "Fobos Hailey"}]});
        let flat = promotion_card("albums", crate::api::json::tree(album.clone())).unwrap();
        let wrapped = promotion_card("albums", crate::api::json::tree(serde_json::json!({"album": album}))).unwrap();
        assert_eq!((flat.title.as_str(), wrapped.title.as_str()), ("HYPNOTIZE", "HYPNOTIZE"));
    }

    #[test]
    fn search_parses_podcasts_and_episodes() {
        let v = serde_json::json!({
            "podcasts": {"results": [{"id": 10, "title": "Подкаст", "type": "podcast"}]},
            "podcast_episodes": {"results": [{"id": 20, "title": "Выпуск", "type": "podcast-episode", "albums": [{"id": 10, "title": "Подкаст"}]}]},
        });
        let r = parse_search(crate::api::json::tree(v.clone()));
        assert_eq!(r.podcasts.len(), 1);
        assert_eq!((r.podcasts[0].id.as_str(), r.podcasts[0].kind.as_str()), ("10", "podcast"));
        assert_eq!(r.podcast_episodes.len(), 1);
        assert_eq!((r.podcast_episodes[0].id.as_str(), r.podcast_episodes[0].album_title.as_str()), ("20", "Подкаст"));
    }
}
