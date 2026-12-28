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
                let ids = |list: api::Res<Vec<api::Artist>>, what: &str| {
                    list.inspect_err(|e| log(format!("{what}: {e}"))).ok().map(|list| list.into_iter().map(|a| a.id).collect())
                };
                let (liked, disliked) = (ids(liked, "исполнители в коллекции"), ids(disliked, "дизлайки исполнителей"));
                with(|s| s.load_marks(liked, disliked));
                crate::pages::marks_changed();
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
    with(|s| s.uid()).unwrap_or_default()
}

impl State {
    pub(super) fn uid(&self) -> String {
        if self.uid.is_empty() { self.last_uid.clone() } else { self.uid.clone() }
    }
}
