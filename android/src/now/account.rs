//! Аккаунт и его плейлисты.

use super::*;

/// Плеер узнал аккаунт: подтянуть плейлисты и понравившихся исполнителей.
pub fn set_uid(uid: &str) {
    with(|s| {
        if s.uid == uid || uid.is_empty() {
            return;
        }
        s.uid = uid.to_string();
        if s.last_uid != uid {
            s.last_uid = uid.to_string();
            Config::update(|c| c.uid = uid.to_string());
        }
        load_playlists(s);
        let (api, uid, session) = (s.api.clone(), uid.to_string(), Session::now());
        std::thread::spawn(move || {
            let liked = api.liked_artists(&uid);
            let disliked = api.disliked_artists(&uid);
            session.post(move || {
                with(|s| {
                    match liked {
                        Ok(a) => {
                            s.liked_artists = a.into_iter().map(|a| a.id).collect();
                            refresh_liked(s);
                        }
                        Err(e) => log(format!("исполнители в коллекции: {e}")),
                    }
                    match disliked {
                        Ok(a) => s.disliked_artists = a.into_iter().map(|a| a.id).collect(),
                        Err(e) => log(format!("дизлайки исполнителей: {e}")),
                    }
                });
            });
        });
    });
}

pub(super) fn load_playlists(s: &mut State) {
    s.playlists_seq += 1;
    let seq = s.playlists_seq;
    let (api, uid, session) = (s.api.clone(), s.uid.clone(), Session::now());
    std::thread::spawn(move || {
        let res = api.playlists(&uid);
        session.post(move || {
            with(|s| match res {
                // После добавления в плейлист список просят снова: старый ответ мог опоздать.
                Ok(_) if s.playlists_seq != seq => {}
                Ok(list) => s.set_playlists(list),
                Err(e) => log(format!("плейлисты: {e}")),
            });
        });
    });
}

pub fn playlist(i: usize) -> Option<(String, Playlist)> {
    with(|s| s.playlists.get(i).cloned().map(|p| (s.uid.clone(), p))).flatten()
}

/// Добавили трек в плейлист: число треков в строке поменялось.
pub fn reload_playlists() {
    with(load_playlists);
}

/// Id аккаунта, а пока сервер не ответил, тот, что был в прошлый раз.
pub fn uid() -> String {
    with(|s| if s.uid.is_empty() { s.last_uid.clone() } else { s.uid.clone() }).unwrap_or_default()
}
