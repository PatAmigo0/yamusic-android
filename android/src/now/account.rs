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
            let uid = uid.to_string();
            let session = Session::now();
            crate::profile::save_config_async(move |c| {
                if session.is_current() {
                    c.uid = uid;
                }
            });
        }
        load_playlists(s);
        load_marks(s.api.clone(), uid.to_string());
    });
}

/// Лайки и дизлайки исполнителей. Идут в одной очереди с правками: ответ не старше уже принятых.
fn load_marks(api: Arc<Api>, uid: String) {
    let session = Session::now();
    std::thread::spawn(move || {
        crate::online::retry(|_| {
            if !session.is_current() {
                return true;
            }
            let (api, uid, (tx, rx)) = (api.clone(), uid.clone(), std::sync::mpsc::channel());
            crate::session::in_order(move || {
                let refused = Cell::new(false);
                let ids = |list: api::Res<Vec<api::Artist>>, what: &str| {
                    let list = list.inspect_err(|e| {
                        log(format!("{what}: {e}"));
                        refused.set(refused.get() || api::is_auth_error(e));
                    });
                    list.ok().map(|list| list.into_iter().map(|a| a.id).collect())
                };
                let liked: Option<HashSet<String>> = ids(api.liked_artists(&uid), "исполнители в коллекции");
                let disliked = ids(api.disliked_artists(&uid), "дизлайки исполнителей");
                // Токен отозван: просить снова незачем.
                let _ = tx.send(refused.get() || liked.is_some() && disliked.is_some());
                session.post(move || {
                    with(|s| s.load_marks(liked, disliked));
                    crate::pages::marks_changed();
                });
            });
            rx.recv().unwrap_or(true)
        })
    });
}

pub(super) fn load_playlists(s: &mut State) {
    s.playlists_seq += 1;
    s.playlists_failed = false;
    let seq = s.playlists_seq;
    let (api, uid, session) = (s.api.clone(), s.uid.clone(), Session::now());
    std::thread::spawn(move || {
        let res = api.playlists(&uid);
        session.post(move || {
            with(|s| match res {
                // После добавления в плейлист список просят снова: старый ответ мог опоздать.
                _ if s.playlists_seq != seq => {}
                Ok(list) => s.set_playlists(list),
                Err(e) => {
                    log(format!("плейлисты: {e}"));
                    s.playlists_failed = true;
                }
            });
        });
    });
}

pub fn playlist(i: usize) -> Option<(String, Playlist)> {
    with(|s| s.playlists.get(i).cloned().map(|p| (s.uid.clone(), p))).flatten()
}

/// Добавить трек в плейлист с номером `i` в списке.
pub fn add_to_playlist(i: usize, t: Track) {
    let Some((uid, list, api)) = with(|s| s.playlists.get(i).cloned().map(|p| (s.uid.clone(), p, s.api.clone()))).flatten() else { return };
    let session = Session::now();
    std::thread::spawn(move || {
        let res = api.add_to_playlist(&uid, &list.kind, &[t]);
        session.post(move || match res {
            Ok(()) => {
                crate::toast(tr!("Добавлено в «{playlist}»", playlist = list.title));
                // Число треков в строке поменялось.
                reload_playlists();
            }
            Err(e) => {
                log(format!("добавить в плейлист: {e}"));
                crate::toast(tr!("Не удалось добавить в «{playlist}»", playlist = list.title));
            }
        });
    });
}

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
