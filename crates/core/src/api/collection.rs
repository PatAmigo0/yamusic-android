//! Коллекция пользователя: лайки, дизлайки, плейлисты и закреплённые элементы.

use reqwest::Method;
use super::json::{Json, Reply};
use serde_json::{json, Value};
use std::sync::Arc;

use super::target;
use super::client::{joined, now, Optional, Replies, short, Api};
use super::types::{
    album_card, parse_album, parse_artist, parse_pin, parse_playlist, parse_top_artist, parse_track, playlist_card, playlist_entry_track,
    playlist_remove_index, parse_vibe_room, s, str_of, tabs, Artist, Card, Collection, CollectionOverview, Pin, Playlist, Res, Track, VibeRoom,
};

/// Предел оригинала на размер своего трека: 400 МБ.
pub const UPLOAD_LIMIT: u64 = 400 << 20;

/// Итог загрузки своего трека.
#[derive(Debug, PartialEq, Eq)]
pub enum Upload {
    Sent,
    /// Превышен лимит загруженных треков на аккаунт.
    TooManyFiles,
}

/// «Добавлять треки в конец плейлиста».
pub static ADD_TO_END: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Api {
    /// Обложка «Мне нравится» — это плейлист kind 3.
    pub fn likes_cover(&self, uid: &str) -> Option<String> {
        // Без треков: сам плейлист весит мегабайты.
        let v = self.get(&format!("/users/{uid}/playlists"), &[("kinds", "3"), ("rich-tracks", "false")]).ok()?;
        v.pointer("/0/cover/uri").and_then(|u| u.as_str()).map(String::from)
    }

    fn collection_likes_reply(&self) -> Res<Reply> {
        let reply = self.get_raw("/landing-blocks/collection/playlist-with-likes?count=15");
        if reply.is_err() && matches!(self.replies, Replies::Replay(_)) {
            return self.get_raw("/landing-blocks/collection/playlist-with-likes?count=8").or(reply);
        }
        reply
    }

    pub fn collection_likes(&self) -> Res<(u64, Vec<Track>)> {
        Ok(parse_collection_likes(&self.collection_likes_reply()?))
    }

    /// Вся «Коллекция». `count` — сколько плейлистов и альбомов на вкладке.
    pub fn collection(&self, uid: &str, count: u32) -> Res<Collection> {
        std::thread::scope(|sc| {
            let overview = sc.spawn(|| self.collection_overview(count));
            let likes_cover = sc.spawn(|| self.likes_cover(uid));
            let stash = sc.spawn(|| self.stash());
            let vibe_rooms = self.vibe_rooms().unwrap_or_default().into();
            let overview = joined(overview)?;
            Ok(Collection {
                likes_count: overview.likes_count,
                likes_cover: joined(likes_cover),
                likes_preview: overview.likes_preview,
                top_artists: overview.top_artists.into(),
                playlist_tabs: overview.playlist_tabs.into(),
                album_tabs: overview.album_tabs.into(),
                stash: joined(stash),
                vibe_rooms,
            })
        })
    }

    /// Блоки, из которых состоит экран телефона. Друг от друга они не зависят и едут вместе.
    pub fn collection_overview(&self, count: u32) -> Res<CollectionOverview> {
        let page = Optional::default();
        std::thread::scope(|sc| {
            let top = sc.spawn(|| self.get_raw("/personal/top/artists/month?count=5"));
            let playlists = sc.spawn(|| self.collection_block("playlists-liked-and-playlists-created", count));
            let albums = sc.spawn(|| self.collection_block("albums-liked-and-albums-presaved", count));
            let likes_res = self.collection_likes_reply();
            let (top_res, playlists_res, albums_res) = (joined(top), joined(playlists), joined(albums));
            let fallback_err = if likes_res.is_err() && top_res.is_err() && playlists_res.is_err() && albums_res.is_err() {
                likes_res.as_ref().err().cloned()
            } else {
                None
            };
            let (likes, top, playlists, albums) = (
                page.part(likes_res)?,
                page.part(top_res)?,
                page.part(playlists_res)?,
                page.part(albums_res)?,
            );
            if let Some(err) = fallback_err {
                return Err(err);
            }
            let (likes_count, likes_preview) = parse_collection_likes(&likes);
            let top_artists = top.get("artists").and_then(Json::as_array).into_iter().flatten().filter_map(parse_top_artist).collect();
            Ok(CollectionOverview {
                likes_count,
                likes_preview,
                top_artists,
                playlist_tabs: tabs(playlists.root(), "playlist", parse_playlist),
                album_tabs: tabs(albums.root(), "album", parse_album),
                unsure: page.is_unsure(),
            })
        })
    }

    fn collection_block(&self, block: &str, count: u32) -> Res<Reply> {
        self.get_raw(&format!("/landing-blocks/collection/{block}?count={count}"))
    }

    /// «Тайник»: забытые лайки.
    fn stash(&self) -> Option<Arc<super::landing::LBlock>> {
        let v = self.get_raw("/landing/block/STASH/smart-open-playlist/MISSED_LIKES").ok()?;
        let block = super::landing::parse_block("SMART_OPEN_PLAYLIST", v.root());
        (!block.tracks.is_empty()).then(|| Arc::new(block))
    }

    /// Комнаты «Моей волны на двоих», где приглашение уже приняли.
    pub fn vibe_rooms(&self) -> Res<Vec<VibeRoom>> {
        let v = self.get_raw("/wave/rooms")?;
        Ok(v.as_array().into_iter().flatten().filter_map(parse_vibe_room).collect())
    }

    /// Создать комнату и вернуть её id: ссылка-приглашение — `music.yandex.ru/multivibe/<id>`.
    pub fn create_vibe_room(&self) -> Res<String> {
        let v = self.send_raw(self.desktop_req(Method::POST, "/wave/rooms"))?;
        s(v.get("id")).ok_or_else(|| "сервер не вернул комнату".into())
    }

    /// Покинуть комнату «Моей волны на двоих».
    pub fn exit_vibe_room(&self, id: &str) -> Res<()> {
        let (status, text) = self.send_text(self.desktop_req(Method::PUT, &format!("/wave/rooms/{id}/exit")))?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {status}: {}", short(&text)))
        }
    }

    /// Вкладки «Смотреть всё» коллекции: playlists-liked-and-playlists-created или albums-liked-and-albums-presaved.
    pub fn collection_tabs(&self, block: &str) -> Res<Vec<(String, Vec<Card>)>> {
        let v = self.collection_block(block, 500)?;
        Ok(if block.starts_with("albums") {
            tabs(v.root(), "album", parse_album).into_iter().map(|(t, a)| (t, a.iter().map(album_card).collect())).collect()
        } else {
            tabs(v.root(), "playlist", parse_playlist).into_iter().map(|(t, p)| (t, p.iter().map(playlist_card).collect())).collect()
        })
    }

    /// Вкладки «Мои плейлисты» самими плейлистами: на телефоне их сортируют по дате и названию.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn collection_playlists(&self) -> Res<Vec<(String, Vec<Playlist>)>> {
        let v = self.collection_block("playlists-liked-and-playlists-created", 500)?;
        Ok(tabs(v.root(), "playlist", parse_playlist))
    }

    /// Закрепить в боковой панели или открепить: album:ID, artist:ID, playlist:UID:KIND, station:ID.
    pub fn pin(&self, target: &str, pin: bool) -> Res<()> {
        let method = if pin { Method::PUT } else { Method::DELETE };
        let (path, query, body): (&str, Vec<(&str, String)>, Value) = if let Some(st) = target.strip_prefix("station:") {
            ("/pin/wave", vec![("seeds", st.to_string())], json!({ "seeds": [st] }))
        } else {
            match target.split(':').collect::<Vec<_>>().as_slice() {
                ["album", id] => ("/pin/album", vec![("id", id.to_string())], json!({ "id": id })),
                ["artist", id] => ("/pin/artist", vec![("id", id.to_string())], json!({ "id": id })),
                ["playlist", uid, kind] => {
                    ("/pin/playlist", vec![("uid", uid.to_string()), ("kind", kind.to_string())], json!({ "uid": uid, "kind": kind }))
                }
                _ => return Err(format!("нельзя закрепить {target}")),
            }
        };
        let (status, text) = self.send_text(self.desktop_req(method, path).query(&query).json(&body))?;
        if status.is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {status}: {}", short(&text)))
        }
    }

    pub fn pins(&self) -> Res<Vec<Pin>> {
        let v = self.get("/pins", &[])?;
        Ok(v.get("pins").and_then(|p| p.as_array()).map(|a| a.iter().filter_map(parse_pin).collect()).unwrap_or_default())
    }

    /// Лайк альбома, плейлиста или исполнителя: `kind` — albums, playlists или artists.
    pub fn like_entity(&self, uid: &str, kind: &str, id: &str, remove: bool) -> Res<()> {
        let action = if remove { "remove" } else { "add-multiple" };
        let field = match kind {
            "albums" => "album-ids",
            "playlists" => "playlist-ids",
            _ => "artist-ids",
        };
        self.send(self.req(Method::POST, &format!("/users/{uid}/likes/{kind}/{action}")).form(&[(field, id)]))
            .map(|_| ())
    }

    /// Понравившиеся исполнители, как на странице «Исполнители» коллекции.
    pub fn liked_artists(&self, uid: &str) -> Res<Vec<Artist>> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut received = 0;
        for page in 0.. {
            let v = self.get_raw(&format!("/users/{uid}/likes/artists/page?page={page}&pageSize=100"))?;
            let Some(rows) = v.get("artists").and_then(Json::as_array) else { break };
            let before = out.len();
            out.extend(rows.iter().filter_map(parse_artist).filter(|artist| seen.insert(artist.id.clone())));
            received += rows.len() as u64;
            let total = v.pointer("/pager/total").and_then(Json::as_u64);
            // С известным total промежуточная страница может целиком повторять предыдущую.
            // Без total останавливаемся и на повторе последней страницы.
            if rows.is_empty() || total.map_or(rows.len() < 100 || out.len() == before, |n| received >= n) {
                break;
            }
        }
        Ok(out)
    }

    /// Добавленные подкасты и книги (`likes/albums/page` с `metaType=podcast`), как у страницы оригинала.
    pub fn liked_nonmusic(&self, uid: &str) -> Res<Vec<Card>> {
        /// Больше сотни страниц бывает только у сервера, который повторяет одну и ту же.
        const PAGES: usize = 100;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for page in 0..PAGES {
            let v = self.get_raw(&format!("/users/{uid}/likes/albums/page?rich=true&page={page}&pageSize=100&metaType=podcast"))?;
            let Some(rows) = v.get("albums").and_then(Json::as_array) else { break };
            let before = out.len();
            out.extend(
                rows.iter()
                    .filter_map(|x| parse_album(x.get("album")?))
                    .map(|a| album_card(&a))
                    .filter(|card| seen.insert(card.target.clone())),
            );
            if rows.len() < 100 || out.len() == before {
                break;
            }
        }
        Ok(out)
    }

    /// Понравившиеся плейлисты как цели: playlist:UID:KIND.
    pub fn liked_playlist_keys(&self, uid: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/likes/playlists"), &[])?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        let p = x.get("playlist")?;
                        Some(target::playlist(s(p.get("uid")).or_else(|| s(p.pointer("/owner/uid")))?, s(p.get("kind"))?))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    pub fn liked_album_ids(&self, uid: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/likes/albums"), &[])?;
        Ok(v.as_array().map(|a| a.iter().filter_map(|x| s(x.get("id"))).collect()).unwrap_or_default())
    }

    pub fn liked_ids(&self, uid: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/likes/tracks"), &[])?;
        Ok(v.pointer("/library/tracks")
            .and_then(|t| t.as_array())
            .map(|a| a.iter().filter_map(|x| s(x.get("id"))).collect())
            .unwrap_or_default())
    }

    pub fn liked_tracks(&self, uid: &str) -> Res<Vec<Track>> {
        self.tracks(&self.liked_ids(uid)?)
    }

    pub fn like(&self, uid: &str, track_full_id: &str, remove: bool) -> Res<()> {
        let action = if remove { "remove" } else { "add-multiple" };
        self.send(self.req(Method::POST, &format!("/users/{uid}/likes/tracks/{action}")).form(&[("track-ids", track_full_id)]))
            .map(|_| ())
    }

    pub fn dislike(&self, uid: &str, track_full_id: &str, remove: bool) -> Res<()> {
        let action = if remove { "remove" } else { "add-multiple" };
        self.send(
            self.req(Method::POST, &format!("/users/{uid}/dislikes/tracks/{action}"))
                .form(&[("track-ids", track_full_id)]),
        )
        .map(|v| crate::config::log(format!("dislike {action} {track_full_id}: {}", v.text())))
    }

    pub fn dislike_artist(&self, uid: &str, id: &str, remove: bool) -> Res<()> {
        let action = if remove { "remove" } else { "add-multiple" };
        self.send(self.req(Method::POST, &format!("/users/{uid}/dislikes/artists/{action}")).form(&[("artist-ids", id)]))
            .map(|_| ())
    }

    /// Исполнители с дизлайком, новые сверху.
    pub fn disliked_artists(&self, uid: &str) -> Res<Vec<Artist>> {
        let v = self.get(&format!("/users/{uid}/dislikes/artists"), &[("with-timestamps", "false")])?;
        Ok(v.as_array()
            .map(|a| a.iter().filter_map(|x| parse_artist(x.get("artist").unwrap_or(x))).collect())
            .unwrap_or_default())
    }

    pub fn disliked_ids(&self, uid: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/dislikes/tracks"), &[])?;
        Ok(v.pointer("/library/tracks")
            .and_then(|t| t.as_array())
            .map(|a| a.iter().filter_map(|x| s(x.get("id"))).collect())
            .unwrap_or_default())
    }

    pub fn playlist(&self, uid: &str, kind: &str) -> Res<(Playlist, Vec<Track>)> {
        let v = self.get(&format!("/users/{uid}/playlists/{kind}"), &[])?;
        let pl = parse_playlist(v.root()).ok_or("нет данных о плейлисте")?;
        let items = v.get("tracks").and_then(|t| t.as_array()).unwrap_or_default();
        let revision = v.get("revision").and_then(Json::as_u64);
        let mut tracks: Vec<Track> = items
            .iter()
            .enumerate()
            .filter_map(|(index, i)| Some(playlist_entry_track(i, parse_track(i.get("track")?)?, revision, index)))
            .collect();
        if tracks.is_empty() && !items.is_empty() {
            let ids: Vec<String> = items.iter().filter_map(|i| s(i.get("id"))).collect();
            let found: std::collections::HashMap<_, _> = self.tracks(&ids)?.into_iter().map(|t| (t.id.clone(), t)).collect();
            tracks = items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    let track = found.get(&s(item.get("id"))?)?;
                    Some(playlist_entry_track(item, track.clone(), revision, index))
                })
                .collect();
        }
        Ok((pl, tracks))
    }

    pub fn playlists(&self, uid: &str) -> Res<Vec<Playlist>> {
        let v = self.get(&format!("/users/{uid}/playlists/list"), &[])?;
        Ok(v.as_array().map(|a| a.iter().filter_map(parse_playlist).collect()).unwrap_or_default())
    }

    /// Название плейлиста без загрузки всех треков.
    pub fn playlist_title(&self, uid: &str, kind: &str) -> Option<String> {
        let title = self
            .get(&format!("/users/{uid}/playlists"), &[("kinds", kind), ("rich-tracks", "false")])
            .ok()
            .and_then(|v| v.as_array()?.first().map(|p| str_of(p, "title")))
            .filter(|t| !t.is_empty());
        title.or_else(|| (kind == "3").then(|| tr!("Мне нравится").into()))
    }

    /// Какие из плейлистов `kinds` уже содержат трек: так оригинал ставит галочки в меню.
    pub fn playlists_with_track(&self, uid: &str, kinds: &[String], track_id: &str) -> Res<Vec<String>> {
        let v = self.get(&format!("/users/{uid}/playlists"), &[("kinds", kinds.join(",").as_str()), ("rich-tracks", "false")])?;
        let has = |p: &Json| {
            p.get("tracks").and_then(Json::as_array).is_some_and(|ts| ts.iter().any(|t| s(t.get("id")).as_deref() == Some(track_id)))
        };
        Ok(v.as_array().map(|a| a.iter().filter(has).filter_map(|p| s(p.get("kind"))).collect()).unwrap_or_default())
    }

    pub fn create_playlist(&self, uid: &str, title: &str) -> Res<Playlist> {
        let v = self.send(
            self.req(Method::POST, &format!("/users/{uid}/playlists/create"))
                .form(&[("title", title), ("visibility", "private")]),
        )?;
        parse_playlist(v.root()).ok_or_else(|| "Яндекс не вернул новый плейлист".into())
    }

    /// Добавляет треки в начало плейлиста или в конец (`ADD_TO_END`) одним запросом.
    pub fn add_to_playlist(&self, uid: &str, kind: &str, tracks: &[Track]) -> Res<()> {
        let v = self.get(&format!("/users/{uid}/playlists/{kind}"), &[])?;
        let revision = v.get("revision").and_then(|r| r.as_u64()).unwrap_or(1).to_string();
        let items: Vec<_> = tracks
            .iter()
            .map(|t| {
                let mut item = json!({ "id": t.id });
                if let Some(a) = &t.album_id {
                    item["albumId"] = json!(a);
                }
                item
            })
            .collect();
        let at = if ADD_TO_END.load(std::sync::atomic::Ordering::Relaxed) {
            v.get("trackCount").and_then(|n| n.as_u64()).unwrap_or(0)
        } else {
            0
        };
        let diff = json!([{ "op": "insert", "at": at, "tracks": items }]).to_string();
        self.send(
            self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/change-relative"))
                .form(&[("kind", kind), ("revision", revision.as_str()), ("diff", diff.as_str())]),
        )
        .map(|_| ())
    }

    /// Индекс и ревизия должны относиться к одному снимку плейлиста.
    pub fn remove_from_playlist(&self, uid: &str, kind: &str, t: &Track) -> Res<()> {
        let v = self.get(&format!("/users/{uid}/playlists/{kind}"), &[])?;
        let revision = v.get("revision").and_then(Json::as_u64).ok_or("нет ревизии плейлиста")?.to_string();
        let at = playlist_remove_index(v.root(), t)?;
        let mut item = json!({ "id": t.id });
        if let Some(a) = s(v.pointer(&format!("/tracks/{at}/albumId"))).or_else(|| t.album_id.clone()) {
            item["albumId"] = json!(a);
        }
        let diff = json!([{ "op": "delete", "from": at, "to": at + 1, "tracks": [item] }]).to_string();
        self.send(
            self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/change-relative"))
                .form(&[("kind", kind), ("revision", revision.as_str()), ("diff", diff.as_str())]),
        )
        .map(|_| ())
    }

    /// Название (`name`) или описание (`description`) плейлиста.
    pub fn set_playlist_field(&self, uid: &str, kind: &str, field: &str, value: &str) -> Res<()> {
        // В строке запроса описание длиннее ~800 букв сервер отбивает с 431, в форме длина не ограничена.
        self.send(self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/{field}")).form(&[("value", value)]))
            .map(|_| ())
    }

    /// Переключить видимость плейлиста (`private`/`public`); для «Мне нравится» меняется настройка аккаунта.
    pub fn set_playlist_visibility(&self, uid: &str, kind: &str, private: bool) -> Res<()> {
        let value = if private { "private" } else { "public" };
        if kind == "3" {
            return self.set_account_setting("userMusicVisibility", value);
        }
        self.send(self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/visibility")).form(&[("value", value)]))
            .map(|_| ())
    }

    pub fn delete_playlist(&self, uid: &str, kind: &str) -> Res<()> {
        self.send(self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/delete"))).map(|_| ())
    }

    /// Загружает обложку (поле формы `image`), возвращает адрес новой.
    pub fn upload_playlist_cover(&self, uid: &str, kind: &str, file: &str, bytes: Vec<u8>) -> Res<String> {
        let boundary = format!("----yml{:x}", now().as_nanos());
        let mime = if file.to_lowercase().ends_with(".png") { "image/png" } else { "image/jpeg" };
        let name = file.rsplit(['\\', '/']).next().unwrap_or("cover.jpg").replace('"', "");
        let mut body =
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n")
                .into_bytes();
        body.extend(bytes);
        body.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
        let v = self.send(
            self.req(Method::POST, &format!("/users/{uid}/playlists/{kind}/cover/upload"))
                .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
                .body(body),
        )?;
        Ok(v.pointer("/cover/uri").and_then(|u| u.as_str()).unwrap_or("").to_string())
    }

    /// Загружает свой трек в плейлист: адрес выдаёт `loader/upload-url`, файл уходит туда формой `file`.
    pub fn upload_track(&self, uid: &str, kind: &str, path: &std::path::Path) -> Res<Upload> {
        use std::io::{Cursor, Read};
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("track").replace('"', "");
        let playlist = format!("{uid}:{kind}");
        let v = self.send_raw(self.desktop_req(Method::POST, "/loader/upload-url").query(&[("uid", uid), ("playlist-id", &playlist), ("path", &name)]))?;
        if v.root().as_str() == Some("TOO_MANY_FILES") || v.get("result").and_then(Json::as_str) == Some("TOO_MANY_FILES") {
            return Ok(Upload::TooManyFiles);
        }
        let target = v.get("post-target").and_then(Json::as_str).ok_or_else(|| format!("нет адреса загрузки: {}", short(v.text())))?;
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        let boundary = format!("----yml{:x}", now().as_nanos());
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: {}\r\n\r\n",
            audio_mime(&name)
        );
        let tail = format!("\r\n--{boundary}--\r\n");
        let size = head.len() as u64 + len + tail.len() as u64;
        let body = Cursor::new(head.into_bytes()).chain(file).chain(Cursor::new(tail.into_bytes()));
        // Заголовки API адресу загрузки не нужны, как и у оригинала.
        let rb = self
            .http
            .post(target)
            .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
            .timeout(std::time::Duration::from_secs(3600))
            .body(reqwest::blocking::Body::sized(body, size));
        let (status, text) = self.send_text(rb)?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: {}", short(&text)));
        }
        Ok(Upload::Sent)
    }
}

fn parse_collection_likes(likes: &Reply) -> (u64, Vec<Track>) {
    let count = likes.pointer("/summary/count").and_then(|c| c.as_u64()).unwrap_or(0);
    let tracks = likes.get("tracks").and_then(|t| t.as_array()).map(|a| a.iter().filter_map(parse_track).collect()).unwrap_or_default();
    (count, tracks)
}

/// MIME по расширению: браузер оригинала шлёт тип файла.
fn audio_mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "m4a" | "mp4" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "opus" => "audio/ogg",
        "wma" => "audio/x-ms-wma",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
fn check_liked_artist_pages(pages: Vec<std::ops::Range<usize>>, total: Option<usize>, expected: Vec<usize>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let api = Api::local_server(format!("http://{}", listener.local_addr().unwrap()));
    let page_count = pages.len();
    let (sent, received) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        for (page, ids) in pages.into_iter().enumerate() {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains(&format!("page={page}&pageSize=100")));
            while line != "\r\n" {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            }
            sent.send(page).unwrap();
            let rows = ids.map(|id| json!({"id":id,"name":"artist"})).collect::<Vec<_>>();
            let body = json!({"artists":rows,"pager":{"total":total,"perPage":100,"page":page}}).to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let artists = api.liked_artists("user").unwrap();
    let ids: Vec<_> = artists.iter().map(|artist| artist.id.parse::<usize>().unwrap()).collect();
    assert_eq!(ids.len(), expected.len());
    assert_eq!(ids, expected);
    // Если клиент пропустил страницу с повтором, join ждал бы accept бесконечно.
    assert_eq!(received.try_iter().count(), page_count);
    server.join().unwrap();
}

#[test]
fn liked_artists_includes_page_eleven() {
    let pages = (0..11).map(|page| page * 100..((page + 1) * 100).min(1001)).collect();
    check_liked_artist_pages(pages, Some(1001), (0..1001).collect());
}

#[test]
fn liked_artists_continues_after_a_duplicate_page() {
    check_liked_artist_pages(vec![0..100, 0..100, 200..300], Some(300), (0..100).chain(200..300).collect());
}

#[test]
fn liked_artists_stops_on_repeated_page_without_total() {
    check_liked_artist_pages(vec![0..100, 0..100], None, (0..100).collect());
}

/// Сервер, который отвечает на каждый запрос через `delay` и помнит, сколько их было и сколько шло сразу.
#[cfg(test)]
pub(crate) struct SlowServer {
    pub(crate) api: Api,
    state: Arc<std::sync::Mutex<SlowState>>,
}

#[cfg(test)]
#[derive(Default)]
struct SlowState {
    paths: Vec<String>,
    active: usize,
    most_active: usize,
}

#[cfg(test)]
impl SlowServer {
    pub(crate) fn start(delay: std::time::Duration, reply: fn(&str, &str) -> Value) -> Self {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let api = Api::local_server(format!("http://{}", listener.local_addr().unwrap()));
        let state = Arc::new(std::sync::Mutex::new(SlowState::default()));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, state) = (stream.unwrap(), shared.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let (mut first, mut line, mut length) = (String::new(), String::new(), 0);
                    reader.read_line(&mut first).unwrap();
                    while line != "\r\n" {
                        line.clear();
                        reader.read_line(&mut line).unwrap();
                        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = n.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let path = first.split(' ').nth(1).unwrap().to_string();
                    {
                        let mut st = state.lock().unwrap();
                        st.paths.push(path.clone());
                        st.active += 1;
                        st.most_active = st.most_active.max(st.active);
                    }
                    std::thread::sleep(delay);
                    state.lock().unwrap().active -= 1;
                    let text = reply(&path, &String::from_utf8(body).unwrap()).to_string();
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
                });
            }
        });
        Self { api, state }
    }

    pub(crate) fn paths(&self) -> Vec<String> {
        self.state.lock().unwrap().paths.clone()
    }

    pub(crate) fn most_active(&self) -> usize {
        self.state.lock().unwrap().most_active
    }
}

#[cfg(test)]
#[test]
fn collection_overview_asks_for_its_blocks_together() {
    let server = SlowServer::start(std::time::Duration::from_millis(200), |path, _| match path {
        p if p.contains("playlist-with-likes") => json!({"summary": {"count": 5}, "tracks": [{"id": 1, "title": "t"}]}),
        _ => json!({}),
    });
    let overview = server.api.collection_overview(8).unwrap();
    assert_eq!((overview.likes_count, overview.likes_preview.len()), (5, 1));
    assert_eq!(server.paths().len(), 4, "{:?}", server.paths());
    assert_eq!(server.most_active(), 4);
    // Плейлист «Мне нравится» целиком телефону не нужен: он весит мегабайты.
    assert!(!server.paths().iter().any(|p| p.contains("/playlists/3")));
}

#[cfg(test)]
#[test]
fn liked_tracks_come_in_parallel_batches_and_keep_their_order() {
    let server = SlowServer::start(std::time::Duration::from_millis(100), |path, body| {
        if path.contains("/likes/tracks") {
            return json!({"result": {"library": {"tracks": (0..1100).map(|id| json!({"id": id.to_string()})).collect::<Vec<_>>()}}});
        }
        // Сервер вправе вернуть пачку в любом порядке.
        let ids: Vec<&str> = body.trim_start_matches("track-ids=").split("%2C").collect();
        json!({"result": ids.iter().rev().map(|id| json!({"id": id, "title": "t"})).collect::<Vec<_>>()})
    });
    let tracks = server.api.liked_tracks("7").unwrap();
    let ids: Vec<usize> = tracks.iter().map(|t| t.id.parse().unwrap()).collect();
    assert_eq!(ids, (0..1100).collect::<Vec<_>>());
    assert_eq!(server.paths().len(), 6);
    assert_eq!(server.most_active(), 4);
}

#[cfg(test)]
#[test]
fn a_new_like_brings_one_track_and_the_rest_stay_on_the_disk() {
    use crate::data::{disk, replies::ReplyStore};
    use std::sync::atomic::{AtomicUsize, Ordering};
    static LIKED: AtomicUsize = AtomicUsize::new(600);
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let dir = disk::TempDir::new("shelf-likes");
    let store = ReplyStore::of(disk::DiskCache::new(dir.0.clone(), 4 << 20));
    let server = SlowServer::start(std::time::Duration::ZERO, |path, body| {
        if path.contains("/likes/tracks") {
            // Новые лайки встают в начало списка.
            let ids = (0..LIKED.load(Ordering::Relaxed)).rev();
            return json!({"result": {"library": {"tracks": ids.map(|id| json!({"id": id.to_string()})).collect::<Vec<_>>()}}});
        }
        let ids: Vec<&str> = body.trim_start_matches("track-ids=").split("%2C").collect();
        ASKED.fetch_add(ids.len(), Ordering::Relaxed);
        json!({"result": ids.iter().map(|id| json!({"id": id, "title": "t"})).collect::<Vec<_>>()})
    });
    let recording = server.api.recording_to(store.clone());
    assert_eq!(recording.liked_tracks("7").unwrap().len(), 600);
    assert_eq!(ASKED.swap(0, Ordering::Relaxed), 600);

    LIKED.store(601, Ordering::Relaxed);
    let tracks = recording.liked_tracks("7").unwrap();
    assert_eq!((tracks.len(), tracks[0].id.as_str(), tracks[600].id.as_str()), (601, "600", "0"));
    assert_eq!(ASKED.swap(0, Ordering::Relaxed), 1);

    assert_eq!(server.api.replaying_from(store).liked_tracks("7").unwrap(), tracks);
    assert_eq!(ASKED.load(Ordering::Relaxed), 0);
}

#[cfg(test)]
#[test]
fn recorded_page_opens_again_without_the_network() {
    use crate::data::{disk, replies::ReplyStore};
    let dir = disk::TempDir::new("replay");
    let store = ReplyStore::of(disk::DiskCache::new(dir.0.clone(), 1 << 20));
    let server = SlowServer::start(std::time::Duration::ZERO, |_, _| json!({"summary": {"count": 5}, "tracks": []}));
    assert!(server.api.replaying_from(store.clone()).collection_overview(8).is_err());
    server.api.recording_to(store.clone()).collection_overview(8).unwrap();
    let asked = server.paths().len();
    let again = server.api.replaying_from(store).collection_overview(8).unwrap();
    assert_eq!(again.likes_count, 5);
    assert_eq!(server.paths().len(), asked);
}

#[cfg(test)]
#[test]
fn collection_likes_replay_falls_back_to_legacy_count_eight() {
    use crate::data::{disk, replies::ReplyStore};
    let dir = disk::TempDir::new("replay-legacy-likes");
    let store = ReplyStore::of(disk::DiskCache::new(dir.0.clone(), 1 << 20));
    let server = SlowServer::start(std::time::Duration::ZERO, |_, _| {
        json!({"summary": {"count": 12}, "tracks": [{"id": 7, "title": "Old"}]})
    });
    server
        .api
        .recording_to(store.clone())
        .get_raw("/landing-blocks/collection/playlist-with-likes?count=8")
        .unwrap();
    let (count, tracks) = server.api.replaying_from(store).collection_likes().unwrap();
    assert_eq!(count, 12);
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].id, "7");
}

#[cfg(test)]
#[test]
fn collection_overview_survives_temporary_likes_block_error() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let api = Api::local_server(format!("http://{}", listener.local_addr().unwrap()));
    std::thread::spawn(move || {
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut line) = (String::new(), String::new());
                reader.read_line(&mut first).unwrap();
                while line != "\r\n" {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        break;
                    }
                }
                let path = first.split(' ').nth(1).unwrap_or("");
                if path.contains("playlist-with-likes") {
                    let _ = write!(stream, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 3\r\nConnection: close\r\n\r\nbad");
                } else if path.contains("top/artists") {
                    let body = json!({"artists": [{"artist": {"id": 9, "name": "Art"}}]}).to_string();
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                } else {
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
                }
            });
        }
    });
    let overview = api.collection_overview(8).unwrap();
    assert!(overview.unsure);
    assert_eq!(overview.likes_count, 0);
    assert_eq!(overview.top_artists.len(), 1);
}

#[cfg(test)]
#[test]
fn liked_nonmusic_continues_when_one_row_fails_to_parse() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let api = Api::local_server(format!("http://{}", listener.local_addr().unwrap()));
    let server = std::thread::spawn(move || {
        for page in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains(&format!("page={page}&pageSize=100")));
            while line != "\r\n" {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            }
            let rows: Vec<Value> = if page == 0 {
                (0..100)
                    .map(|i| {
                        if i == 50 {
                            json!({"broken": true})
                        } else {
                            json!({"album": {"id": i + 1, "title": format!("P{i}"), "type": "podcast"}})
                        }
                    })
                    .collect()
            } else {
                vec![json!({"album": {"id": 201, "title": "Page2", "type": "podcast"}})]
            };
            let body = json!({"albums": rows}).to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let cards = api.liked_nonmusic("user").unwrap();
    assert_eq!(cards.len(), 100);
    assert_eq!(cards.last().unwrap().target, "album:201");
    server.join().unwrap();
}
