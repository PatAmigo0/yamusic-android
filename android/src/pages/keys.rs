//! Какие бывают страницы и блоки.

// Виды блоков, те же в pages.slint (global K).
pub(super) const CARDS: i32 = 1;
pub(super) const ARTISTS: i32 = 2;
pub(super) const TRACKS: i32 = 3;
pub(super) const PAIR: i32 = 4;
pub(super) const PROMO: i32 = 5;
pub(super) const VIBES: i32 = 6;
pub(super) const WAVE: i32 = 7;
pub(super) const CONCERTS: i32 = 8;
pub(super) const SHORTCUTS: i32 = 9;
pub(super) const LINK: i32 = 10;
pub(super) const ABOUT: i32 = 11;
pub(super) const TILES: i32 = 12;
pub(super) const MIXES: i32 = 13;
pub(super) const CHIPS: i32 = 14;
pub(super) const SUGGEST: i32 = 15;
pub(super) const ARTIST_HEAD: i32 = 16;
pub(super) const LIST_HEAD: i32 = 17;
pub(super) const PLAY: i32 = 18;
pub(super) const BANNERS: i32 = 19;
pub(super) const GRID: i32 = 20;
pub(super) const TEXT: i32 = 21;
pub(super) const LIKES_HEAD: i32 = 22;
pub(super) const ROWS: i32 = 23;
pub(super) const EMPTY: i32 = 24;
pub(super) const HEADING: i32 = 25;
pub(super) const ALBUM_HEAD: i32 = 26;
pub(super) const NUMBERED: i32 = 27;
pub(super) const RELEASES: i32 = 28;
pub(super) const TRACK_COLUMNS: i32 = 29;

pub(super) const FEED: &str = "/concerts/feed";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Key {
    Home,
    Concerts,
    Collection,
    Search,
    Results(String),
    Landing(String, usize, String),
    Tag(String),
    Artist(String),
    ArtistTracks(String),
    ArtistAlbums(String),
    ArtistPlaylists(String),
    Similar(String),
    About(String),
    Album(String),
    Playlist(String, String),
    Likes,
    LikedArtists,
    Dislikes,
    Playlists,
    Albums,
    Shelf,
    NewEpisodes,
    History,
    Block(String, String, String),
}

impl Key {
    /// Хранить ли страницу на диске. Поиск каждый раз новый.
    pub(super) fn is_kept(&self) -> bool {
        !matches!(self, Key::Search | Key::Results(_))
    }

    /// Содержимое меняет сам слушатель: лайком, добавлением в плейлист. Такую страницу обновляем всегда.
    pub(super) fn is_edited_here(&self) -> bool {
        use Key::*;
        matches!(self, Collection | Likes | LikedArtists | Dislikes | Playlists | Playlist(..) | Albums | Shelf | NewEpisodes | History)
    }

    /// Странице нужен id аккаунта: лайки спрашивают по нему.
    pub(super) fn needs_uid(&self) -> bool {
        matches!(self, Key::Likes | Key::LikedArtists | Key::Dislikes | Key::Album(_) | Key::Playlist(..))
    }
}

/// Что делают кнопки шапки: лайк, трейлер, слушать, поделиться.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Entity {
    #[default]
    None,
    Artist(String),
    Album(String),
    Playlist(String, String),
}

pub(super) fn title_of(key: &Key) -> String {
    match key {
        Key::Home => tr!("Что послушать").into(),
        Key::Concerts => tr!("Концерты рядом").into(),
        Key::Collection => tr!("Коллекция").into(),
        Key::ArtistTracks(_) => tr!("Все треки").into(),
        Key::Likes => tr!("Мне нравится").into(),
        Key::LikedArtists => tr!("Любимые исполнители").into(),
        Key::Dislikes => tr!("Ваши дизлайки").into(),
        Key::Playlists => tr!("Плейлисты").into(),
        Key::Albums => tr!("Альбомы").into(),
        Key::Shelf => tr!("Моя полка").into(),
        Key::NewEpisodes => tr!("Новые выпуски").into(),
        Key::History => tr!("История").into(),
        Key::Landing(_, _, t) | Key::Block(_, _, t) => t.clone(),
        _ => String::new(),
    }
}
