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

    /// Надпись там, где показать нечего.
    pub(super) fn nothing() -> Self {
        Block { text: tr!("Здесь пока пусто").into(), ..Block::new(EMPTY, "") }
    }

    pub(super) fn or_nothing(self) -> Self {
        if self.is_empty() { Block::nothing() } else { self }
    }

    pub(super) fn more(mut self, key: Key) -> Self {
        self.more = Some(key);
        self
    }

    pub(super) fn is_empty(&self) -> bool {
        matches!(self.kind, CARDS | ARTISTS | MIXES | PROMO | BANNERS | GRID | CONCERTS | PAIR | TILES | ROWS | SUGGEST | VIBES | RELEASES)
            && self.cards.is_empty()
            && self.tabs.iter().all(|t| t.1.is_empty())
            || matches!(self.kind, TRACKS | NUMBERED | TRACK_COLUMNS) && self.tracks.is_empty()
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
    /// Часть ответов не пришла: такая страница годится, только пока нет полной, и свежей не считается.
    pub(super) unsure: bool,
}

impl PageData {
    pub(super) fn new(title: &str, head: Vec<Block>) -> Self {
        PageData { title: title.to_string(), head: head.into_iter().filter(|b| !b.is_empty()).collect(), ..Default::default() }
    }

    /// Вместо пустых мест, от которых остались бы кнопка «Слушать» или полоса вкладок, надпись.
    pub(super) fn settled(mut self) -> Self {
        if self.tracks().is_empty() {
            self.head.iter_mut().filter(|b| b.kind == PLAY).for_each(|b| *b = Block::nothing());
        }
        for (_, blocks) in &mut self.tabs {
            blocks.retain(|b| !b.is_empty());
            if blocks.is_empty() {
                blocks.push(Block::nothing());
            }
        }
        if self.tabs.is_empty() {
            self.head.retain(|b| b.kind != CHIPS);
        }
        if self.head.is_empty() && self.tabs.is_empty() {
            self.head.push(Block::nothing());
        }
        self
    }

    /// Лайк исполнителя знает только UI-поток.
    pub(super) fn mark_artist(self: &mut Rc<Self>) {
        let Entity::Artist(id) = &self.entity else { return };
        let marks = (now::artist_liked(id), now::artist_disliked(id));
        if self.head.first().is_some_and(|h| h.kind == ARTIST_HEAD && (h.liked, h.disliked) != marks) {
            let head = &mut Rc::make_mut(self).head[0];
            (head.liked, head.disliked) = marks;
        }
    }

    /// Лайк, который поставили здесь, новее того, что знает страница.
    pub(super) fn mark_liked(self: &mut Rc<Self>, liked: Option<bool>) {
        let Some(liked) = liked else { return };
        if self.head.first().is_some_and(|h| h.liked != liked) {
            Rc::make_mut(self).head[0].liked = liked;
        }
    }

    /// Перенести на свежую страницу то, что на прежней выбрали руками: вкладки, сортировку.
    pub(super) fn keep_choices(&mut self, old: &PageData) {
        if old.tab < self.tabs.len() {
            self.tab = old.tab;
        }
        if !self.playlists.is_empty() {
            self.tabs = sorted_playlists(&self.playlists, PLAYLIST_SORT.load(Ordering::Relaxed));
        }
        let in_tabs = self.tabs.iter_mut().zip(&old.tabs).flat_map(|((_, new), (_, old))| new.iter_mut().zip(old));
        for (new, old) in self.head.iter_mut().zip(&old.head).chain(in_tabs) {
            if new.kind == old.kind && new.tabs.len() == old.tabs.len() {
                new.chip = old.chip;
            }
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
        blocks.filter(|b| matches!(b.kind, TRACKS | NUMBERED | TRACK_COLUMNS)).map(|b| b.tracks.as_slice()).next().unwrap_or_default()
    }

    /// Играет ли сама страница, у исполнителя — его волна. `list`: чем назовётся очередь, начатая с неё.
    pub(super) fn is_playing(&self, now: &Shared, list: &(ListKind, String, String)) -> bool {
        if now.track.is_none() { return false; }
        match &self.entity {
            Entity::Artist(id) => matches!(&now.source, Source::Seed { station, .. } if station.strip_prefix("artist:") == Some(id)),
            Entity::Playlist(owner, playlist) => matches!(&now.source, Source::List { kind: ListKind::Playlist, id, .. }
                if id.split_once(':') == Some((owner.as_str(), playlist.as_str()))),
            Entity::Album(album) => matches!(&now.source, Source::List { kind: ListKind::Album, id, .. } if id == album),
            // Тот же трек мог прийти и из волны: сравниваем очередь, а не его.
            Entity::None => match (&now.source, list) {
                // Восстановленная с сервера очередь лайков зовётся плейлистом номер 3.
                (Source::List { kind: ListKind::Playlist, id, .. }, (ListKind::Likes, ..)) => *id == format!("{}:3", now::uid()),
                (Source::List { kind, id, title }, own) => (kind, id) == (&own.0, &own.1) && (*kind != ListKind::Tracks || *title == own.2),
                _ => false,
            },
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

/// Шапка страницы из карточки, по которой её открывают: остальное ещё едет.
pub(super) fn preview(key: &Key, card: &LCard) -> Option<PageData> {
    let (kind, overlay, entity) = match key {
        Key::Album(id) => (ALBUM_HEAD, true, Entity::Album(id.clone())),
        Key::Artist(id) => (ARTIST_HEAD, true, Entity::Artist(id.clone())),
        Key::Playlist(owner, playlist) => (LIST_HEAD, false, Entity::Playlist(owner.clone(), playlist.clone())),
        _ => return None,
    };
    // Под названием плейлиста и исполнителя страница пишет не то, что карточка.
    let subtitle = if kind == ALBUM_HEAD { card.subtitle.clone() } else { String::new() };
    let head = Block { subtitle, image: card.covers.first().cloned(), bg: card.bg, ..Block::new(kind, &card.title) };
    (!card.title.is_empty()).then(|| PageData { overlay, entity, unsure: true, ..PageData::new(&card.title, vec![head]) })
}

#[cfg(test)]
#[test]
fn a_tapped_card_becomes_the_head_of_its_page() {
    let card = LCard { title: "Альбом".into(), subtitle: "Группа".into(), covers: vec!["u/%%".into()], ..Default::default() };
    let page = preview(&Key::Album("5".into()), &card).unwrap();
    assert_eq!((page.head[0].kind, page.head[0].image.as_deref(), page.overlay), (ALBUM_HEAD, Some("u/%%"), true));
    assert!(page.unsure, "шапка не сойдёт за целую страницу");
    assert!(preview(&Key::Likes, &card).is_none() && preview(&Key::Album("5".into()), &LCard::default()).is_none());
}

#[cfg(test)]
#[test]
fn a_like_still_on_its_way_shows_on_the_card_head() {
    let card = LCard { title: "Альбом".into(), ..Default::default() };
    let mut page = Rc::new(preview(&Key::Album("5".into()), &card).unwrap());
    let same = page.clone();
    page.mark_liked(None);
    page.mark_liked(Some(false));
    assert!(Rc::ptr_eq(&page, &same), "без перемены страницу не копируем");
    page.mark_liked(Some(true));
    assert!(page.head[0].liked && !same.head[0].liked);
}

#[cfg(test)]
#[test]
pub(super) fn playlist_header_toggles_only_its_own_queue() {
    let reply = api::json::Reply::parse(r#"{"id": 7, "title": "track"}"#.into()).ok().unwrap();
    let track = api::parse_track(reply.root()).unwrap();
    let mut page = PageData::new("Плейлист", vec![Block::tracks("", vec![track.clone()])]);
    page.entity = Entity::Playlist("10".into(), "2".into());
    let mut now = Shared::default();
    now.track = Some(track);
    for (kind, id, expected) in [
        (ListKind::Playlist, "10:2", true),
        (ListKind::Playlist, "11:2", false),
        (ListKind::Album, "10:2", false),
    ] {
        now.source = Source::List { kind, id: id.into(), title: page.title.clone() };
        assert_eq!(page.is_playing(&now, &(ListKind::Tracks, String::new(), String::new())), expected);
    }
}

#[cfg(test)]
#[test]
fn liked_tracks_do_not_answer_for_the_wave() {
    let reply = api::json::Reply::parse(r#"{"id": 7, "title": "track"}"#.into()).ok().unwrap();
    let track = api::parse_track(reply.root()).unwrap();
    let page = PageData::new("Мне нравится", vec![Block::tracks("", vec![track.clone()])]);
    let list = (ListKind::Likes, "likes".to_string(), page.title.clone());
    let mut now = Shared::default();
    now.track = Some(track);
    assert!(!page.is_playing(&now, &list));
    now.source = Source::List { kind: ListKind::Likes, id: "likes".into(), title: page.title.clone() };
    assert!(page.is_playing(&now, &list));
}

#[cfg(test)]
#[test]
fn empty_places_say_so() {
    let empty_list = PageData::new("Мне нравится", vec![Block::new(LIKES_HEAD, ""), Block::new(PLAY, ""), Block::tracks("", vec![])]).settled();
    assert_eq!(empty_list.head.iter().map(|b| b.kind).collect::<Vec<_>>(), [LIKES_HEAD, EMPTY]);
    let mut tabs = PageData::new("Альбомы", vec![Block::new(CHIPS, "")]);
    tabs.tabs = vec![("Мои".into(), vec![Block::cards(GRID, "", vec![])])];
    assert_eq!(tabs.settled().tabs[0].1[0].kind, EMPTY);
    assert_eq!(PageData::new("Полка", vec![Block::new(CHIPS, "")]).settled().head[0].kind, EMPTY);
}

#[cfg(test)]
#[test]
fn a_choice_inside_a_tab_outlives_the_fresh_page() {
    let styles = |chip| Block { chip, tabs: vec![("Рок".into(), vec![]), ("Джаз".into(), vec![])], ..Block::new(CARDS, "В стиле") };
    let page = |chip| PageData { tabs: vec![("Обзор".into(), vec![styles(chip)])], ..Default::default() };
    let mut fresh = page(0);
    fresh.keep_choices(&page(1));
    assert_eq!(fresh.tabs[0].1[0].chip, 1);
}
