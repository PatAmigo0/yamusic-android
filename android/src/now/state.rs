//! Что известно об играющем треке. Живёт в UI-потоке.

use super::account::load_playlists;
use yamusic_core::data::edits::Edits;
use super::*;

/// Сколько плейлистов показывает сам плеер.
pub(super) const PLAYER_PLAYLISTS: usize = 3;

pub(super) struct State {
    pub(super) ui: slint::Weak<App>,
    pub(super) api: Arc<Api>,
    pub(super) images: Images,
    pub(super) uid: String,
    pub(super) last_uid: String,
    /// Сколько первых плейлистов уже с обложками.
    pub(super) covers_for: usize,
    /// Шторку со всеми плейлистами уже открывали.
    pub(super) all_covers: bool,
    pub(super) track: Option<Track>,
    pub(super) synced: Vec<SyncLine>,
    pub(super) artists: Vec<String>,
    /// Карточки исполнителей и их фото, пока плеер закрыт.
    pub(super) photos_wait: Option<(Rc<VecModel<ArtistCard>>, Vec<Option<String>>)>,
    pub(super) liked_artists: HashSet<String>,
    pub(super) disliked_artists: HashSet<String>,
    /// Отметки исполнителей, на которые сервер ещё не ответил.
    pub(super) artist_edits: Edits<String, artists::Marks>,
    pub(super) similar: Vec<Track>,
    pub(super) playlists: Vec<Playlist>,
    pub(super) playlist_rows: Rc<VecModel<Row>>,
    pub(super) devices: Vec<api::ynison::Device>,
    pub(super) devices_seq: u64,
    pub(super) playlists_seq: u64,
    pub(super) playlists_failed: bool,
    pub(super) changed_at: Option<Instant>,
    /// Подробности о треке, пока его, может быть, пролистывают.
    pub(super) details: slint::Timer,
    /// Что-то из подробностей не загрузилось.
    pub(super) details_failed: bool,
}

thread_local! {
    pub(super) static NOW: RefCell<Option<State>> = const { RefCell::new(None) };
    // id трека отдельно от NOW: картинка из кэша приходит прямо внутри with().
    pub(super) static PLAYING: RefCell<String> = const { RefCell::new(String::new()) };
}

#[derive(Clone, Copy)]
pub(super) enum Pic {
    Cover,
    CoverBig,
    Avatar,
    Cutout,
}

pub(super) fn set_pic(now: &Now, pic: Pic, img: Image) {
    match pic {
        Pic::Cover => now.set_cover(img),
        Pic::CoverBig => now.set_cover_big(img),
        Pic::Avatar => now.set_avatar(img),
        Pic::Cutout => now.set_cutout(img),
    }
}

pub(super) fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    NOW.with(|n| n.borrow_mut().as_mut().map(f))
}

/// Так в журнале и в `deliver` зовётся текст песни.
pub(super) const LYRICS: &str = "текст песни";

/// Ответ из фонового потока: применить, только если трек всё ещё тот же.
pub(super) fn deliver<T: Send + 'static>(session: Session, id: String, res: api::Res<T>, what: &'static str, f: impl FnOnce(&mut State, &App, T) + Send + 'static) {
    session.post(move || {
        with(|s| match res {
            Ok(v) if s.track.as_ref().is_some_and(|t| t.id == id) => {
                if let Some(ui) = s.ui.upgrade() {
                    f(s, &ui, v);
                }
            }
            Ok(_) => {}
            Err(e) => {
                log(format!("{what}: {e}"));
                s.details_missing(&id, what);
            }
        });
    });
}

/// Вышли из аккаунта: на экране ничего от прежнего трека.
pub fn clear(ui: &App) {
    track_changed(None);
    NOW.with(|n| *n.borrow_mut() = None);
    let now = ui.global::<Now>();
    now.set_playlists(ModelRc::default());
    now.set_devices(ModelRc::default());
    now.set_devices_loading(false);
    now.set_remote_device_active(false);
    now.set_queue(ModelRc::default());
}

pub fn start(ui: &App, api: Arc<Api>, images: Images) {
    ui.global::<Now>().on_playlists_shown(|| {
        with(|s| {
            s.all_covers = true;
            if s.playlists.is_empty() && !s.uid.is_empty() {
                load_playlists(s);
            }
            if let Some(ui) = s.ui.upgrade() {
                s.load_playlist_covers(&ui, usize::MAX);
            }
        });
    });
    NOW.with(|n| {
        *n.borrow_mut() = Some(State {
            ui: ui.as_weak(),
            api,
            images,
            uid: String::new(),
            last_uid: Config::load().uid,
            covers_for: 0,
            all_covers: false,
            track: None,
            synced: Vec::new(),
            artists: Vec::new(),
            photos_wait: None,
            liked_artists: HashSet::new(),
            disliked_artists: HashSet::new(),
            artist_edits: Edits::default(),
            similar: Vec::new(),
            playlists: Vec::new(),
            playlist_rows: Rc::default(),
            devices: Vec::new(),
            devices_seq: 0,
            playlists_seq: 0,
            playlists_failed: false,
            changed_at: None,
            details: slint::Timer::default(),
            details_failed: false,
        })
    });
}
