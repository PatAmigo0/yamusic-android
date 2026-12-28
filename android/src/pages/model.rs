//! Содержимое страницы: блоки, вкладки и то, что выбрал слушатель.

use super::*;

#[derive(Clone, Default, PartialEq)]
pub(super) struct Block {
    pub(super) kind: i32,
    pub(super) title: String,
    pub(super) subtitle: String,
    pub(super) more: Option<Key>,
    pub(super) artists: Vec<api::Named>,
    pub(super) cards: Vec<LCard>,
    pub(super) tabs: Vec<(String, Vec<LCard>)>,
    pub(super) chip: usize,
    pub(super) tracks: Vec<Track>,
    pub(super) pos: Vec<String>,
    pub(super) image: Option<String>,
    pub(super) text: String,
    pub(super) bg: Option<[u8; 3]>,
    pub(super) liked: bool,
    pub(super) disliked: bool,
    /// Отмечать популярные треки молнией: в альбомах и плейлистах.
    pub(super) best: bool,
    /// Выпуски подкаста: под названием дата.
    pub(super) dates: bool,
}

impl Block {
    pub(super) fn new(kind: i32, title: &str) -> Self {
        Block { kind, title: title.to_string(), ..Default::default() }
    }

    pub(super) fn cards(kind: i32, title: &str, cards: Vec<LCard>) -> Self {
        Block { cards, ..Block::new(kind, title) }
    }

    pub(super) fn tracks(title: &str, tracks: Vec<Track>) -> Self {
        Block { tracks, ..Block::new(TRACKS, title) }
    }

    pub(super) fn more(mut self, key: Key) -> Self {
        self.more = Some(key);
        self
    }

    pub(super) fn is_empty(&self) -> bool {
        matches!(self.kind, CARDS | ARTISTS | MIXES | PROMO | BANNERS | GRID | CONCERTS | PAIR | TILES | ROWS | SUGGEST | VIBES | RELEASES)
            && self.cards.is_empty()
            && self.tabs.iter().all(|t| t.1.is_empty())
            || matches!(self.kind, TRACKS | NUMBERED) && self.tracks.is_empty()
    }

    /// Карточки выбранной вкладки блока, если вкладки есть.
    pub(super) fn shown_cards(&self) -> &[LCard] {
        match self.tabs.get(self.chip) {
            Some((_, c)) => c,
            None => &self.cards,
        }
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct PageData {
    pub(super) title: String,
    pub(super) overlay: bool,
    pub(super) has_search: bool,
    /// «Мои плейлисты» как есть, чтобы пересортировать вкладки без запроса.
    pub(super) playlists: Vec<(String, Vec<api::Playlist>)>,
    pub(super) head: Vec<Block>,
    /// Вкладки страницы («Популярное / История»): полоса вкладок встаёт после head.
    pub(super) tabs: Vec<(String, Vec<Block>)>,
    pub(super) tab: usize,
    pub(super) entity: Entity,
}

impl PageData {
    pub(super) fn new(title: &str, head: Vec<Block>) -> Self {
        PageData { title: title.to_string(), head: head.into_iter().filter(|b| !b.is_empty()).collect(), ..Default::default() }
    }

    /// Лайк исполнителя знает только UI-поток.
    pub(super) fn mark_artist(&mut self) {
        if let (Entity::Artist(id), Some(h)) = (&self.entity, self.head.first_mut()) {
            if h.kind == ARTIST_HEAD {
                h.liked = now::artist_liked(id);
                h.disliked = now::artist_disliked(id);
            }
        }
    }

    /// Перенести на свежую страницу то, что на прежней выбрали руками: вкладки, сортировку, лайк.
    pub(super) fn keep_choices(&mut self, old: &PageData, liked: Option<bool>) {
        if old.tab < self.tabs.len() {
            self.tab = old.tab;
        }
        if !self.playlists.is_empty() {
            self.tabs = sorted_playlists(&self.playlists, PLAYLIST_SORT.load(Ordering::Relaxed));
        }
        for (new, old) in self.head.iter_mut().zip(&old.head) {
            if new.kind == old.kind && new.tabs.len() == old.tabs.len() {
                new.chip = old.chip;
            }
        }
        if let (Some(liked), Some(head)) = (liked, self.head.first_mut()) {
            head.liked = liked;
        }
    }

    pub(super) fn visible(&self) -> Vec<&Block> {
        let mut out: Vec<&Block> = self.head.iter().collect();
        if let Some((_, blocks)) = self.tabs.get(self.tab) {
            out.extend(blocks.iter());
        }
        out
    }

    /// Треки, которые играет кнопка «Слушать».
    pub(super) fn tracks(&self) -> &[Track] {
        let blocks = self.head.iter().chain(self.tabs.iter().flat_map(|t| &t.1));
        blocks.filter(|b| matches!(b.kind, TRACKS | NUMBERED)).map(|b| b.tracks.as_slice()).next().unwrap_or_default()
    }

    /// Играет трек с этой страницы, у исполнителя — его волна.
    pub(super) fn is_playing(&self, now: &Shared) -> bool {
        if now.track.is_none() { return false; }
        match &self.entity {
            Entity::Artist(id) => matches!(&now.source, Source::Seed { station, .. } if station.strip_prefix("artist:") == Some(id)),
            Entity::Playlist(owner, playlist) => matches!(&now.source, Source::List { kind: ListKind::Playlist, id, .. }
                if id.split_once(':') == Some((owner.as_str(), playlist.as_str()))),
            Entity::Album(album) => matches!(&now.source, Source::List { kind: ListKind::Album, id, .. } if id == album),
            Entity::None => now.track.as_ref().is_some_and(|now| self.tracks().iter().any(|t| t.id == now.id)),
        }
    }

    pub(super) fn visible_mut(&mut self, i: usize) -> Option<&mut Block> {
        let n = self.head.len();
        if i < n {
            return self.head.get_mut(i);
        }
        let tab = self.tab;
        self.tabs.get_mut(tab).and_then(|(_, b)| b.get_mut(i - n))
    }
}

#[cfg(test)]
#[test]
pub(super) fn playlist_header_toggles_only_its_own_queue() {
    let track = api::parse_track(&serde_json::json!({"id": 7, "title": "track"})).unwrap();
    let mut page = PageData::new("Плейлист", vec![Block::tracks("", vec![track.clone()])]);
    page.entity = Entity::Playlist("10".into(), "2".into());
    let mut now = Shared { track: Some(track), ..Default::default() };
    for (kind, id, expected) in [
        (ListKind::Playlist, "10:2", true),
        (ListKind::Playlist, "11:2", false),
        (ListKind::Album, "10:2", false),
    ] {
        now.source = Source::List { kind, id: id.into(), title: page.title.clone() };
        assert_eq!(page.is_playing(&now), expected);
    }
}
