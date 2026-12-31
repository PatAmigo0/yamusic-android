//! Запросы к серверу для каждой страницы.

use super::*;

pub(super) fn str_at<'a>(v: Json<'a>, p: &str) -> &'a str {
    v.pointer(p).and_then(|x| x.as_str()).unwrap_or("")
}

pub(super) fn lcard_from(c: &api::Card) -> LCard {
    LCard {
        title: c.title.clone(),
        subtitle: if c.year.is_empty() { c.subtitle.clone() } else { c.year.clone() },
        covers: c.covers.clone(),
        round: c.round,
        explicit: c.explicit,
        target: c.target.clone(),
        ..Default::default()
    }
}

/// Блок лендинга мобильного клиента → блок страницы.
pub(super) fn landing_block(kind: &str, title: &str, more: bool, uri: &str, b: LBlock) -> Block {
    // В блоке только начало чарта подкастов, весь он — на `/chart/podcasts`.
    let uri = if kind == "PODCASTS_CHART_ALBUMS" { "/chart/podcasts" } else { uri };
    let more_key = more.then(|| Key::Block(kind.to_string(), uri.to_string(), title.to_string()));
    let mut out = match kind {
        "LIKES_AND_HISTORY" => Block::cards(PAIR, "", b.cards),
        "ALBUM_PROMO" | "SIMPLE_ALBUM_PROMO" => Block::cards(PROMO, title, b.cards),
        "SETS_BY_WAVES" | "WAVES" => {
            // Над названием волны её подпись: «Сет Моей волны под занятие».
            let header_on_top = |mut c: LCard| {
                c.subtitle = std::mem::take(&mut c.extra);
                c
            };
            let tabs = b.tabs.into_iter().map(|(t, _, c)| (t, c.into_iter().map(header_on_top).collect())).collect();
            Block { tabs, ..Block::new(VIBES, title) }
        }
        "IN_STYLE" => Block { tabs: b.tabs.into_iter().map(|(t, _, c)| (t, c)).collect(), ..Block::new(CARDS, title) },
        "NEW_RELEASES" | "EDITORIAL_NEW_RELEASES" => Block::cards(
            RELEASES,
            title,
            b.cards
                .into_iter()
                .map(|mut c| {
                    c.covers.reverse();
                    c
                })
                .collect(),
        ),
        "CONCERTS_PERSONAL" | "CONCERTS_TOP" | "VIEWED_CONCERTS" => Block::cards(CONCERTS, title, b.cards.into_iter().take(4).collect()),
        "SMART_OPEN_PLAYLIST" | "OPEN_PLAYLIST" | "NON_MUSIC_OPEN_PLAYLIST" => {
            let mut x = Block::tracks(title, b.tracks.into_iter().take(5).collect());
            if let Some(t) = b.target.as_ref().and_then(|t| t.strip_prefix("playlist:")).and_then(|t| t.split_once(':')) {
                x.more = Some(Key::Playlist(t.0.into(), t.1.into()));
            }
            return x;
        }
        "CHART_TRACKS" => {
            let pos = b.chart.iter().map(|(p, _)| p.to_string()).collect();
            // Блок лендинга отдаёт только топ-10, весь чарт — /landing3/chart, как на ПК.
            let more = Some(Key::Block(kind.to_string(), "/landing3/chart".into(), title.to_string()));
            return Block { pos, more, ..Block::tracks(title, b.tracks.into_iter().take(5).collect()) };
        }
        "NON_MUSIC_CATEGORY" => Block::cards(CARDS, title, b.cards.into_iter().take(20).collect()),
        "DONATIONS" | "EDITORIAL_ARTISTS" => Block::cards(ARTISTS, title, b.cards),
        "EDITORIAL_PROMOTIONS" => Block::cards(BANNERS, title, b.cards),
        "SPECIAL" => match b.banner {
            // Платное промо с пометкой «Реклама» не показываем.
            Some(bn) if !bn.ad => Block::cards(
                BANNERS,
                title,
                vec![LCard { title: bn.title, subtitle: bn.subtitle, covers: bn.image.into_iter().collect(), target: format!("url:{}", bn.url), ..Default::default() }],
            ),
            _ => Block::default(),
        },
        "MIXES" | "MIXES_MUSIC" | "MIXES_GRID" => Block::cards(MIXES, if title.is_empty() { tr!("Подборки музыки") } else { title }, b.cards),
        "CLIPS" | "EDITORIAL_CLIPS" | "DYNAMIC_BANNER" | "STATIC_DIV" | "NON_MUSIC_BANNER" | "KIDS_EASY_LOGIN_PROMO" => Block::default(),
        "HISTORY" => Block::cards(ROWS, title, b.cards),
        _ => {
            if !b.tracks.is_empty() {
                Block::tracks(title, b.tracks)
            } else {
                let all_round = !b.cards.is_empty() && b.cards.iter().all(|c| c.round);
                Block::cards(if all_round { ARTISTS } else { CARDS }, title, b.cards)
            }
        }
    };
    if out.more.is_none() {
        out.more = more_key;
    }
    out
}

pub(super) type SkeletonTabs = Vec<(String, Vec<landing::BlockDef>)>;

/// Скелет мобильного клиента: блоки над вкладками и блоки каждой вкладки.
pub(super) fn skeleton(api: &Api, id: &str) -> Result<(Vec<landing::BlockDef>, SkeletonTabs), String> {
    let v = api.get_raw(&format!("/landing/skeleton/{id}?showWizard=false"))?;
    let sk = landing::parse_skeleton(v.root(), None);
    Ok((sk.head, sk.tabs.into_iter().map(|t| (t.title, t.blocks)).collect()))
}

/// Части страницы, без которых она обойдётся. Вместо отказа там пусто, а временный отказ запомнится.
#[derive(Default)]
struct Gaps(AtomicBool);

impl Gaps {
    fn fill<T: Default>(&self, what: &str, reply: Result<T, String>) -> T {
        reply.unwrap_or_else(|e| {
            log(format!("{what}: {e}"));
            self.0.fetch_or(api::is_temporary(&e), Ordering::Relaxed);
            T::default()
        })
    }

    /// Часть страницы собирает ядро, и чего-то в ней нет.
    fn note(&self, unsure: bool) {
        self.0.fetch_or(unsure, Ordering::Relaxed);
    }

    /// Лайки спрашивают по id аккаунта, а при первом входе его может ещё не быть.
    fn likes<T: Default>(&self, uid: &str, ask: impl FnOnce() -> Result<T, String>) -> T {
        self.fill("лайки", if uid.is_empty() { Err("сеть: аккаунт ещё не ответил".into()) } else { ask() })
    }
}

/// Блоки, у которых пришли все соседи сверху: страница растёт вниз и не прыгает под пальцем.
#[derive(Default)]
struct Arrived {
    blocks: Vec<Option<Option<Block>>>,
    shown: usize,
}

impl Arrived {
    /// Начало страницы, если с этим блоком оно стало длиннее. Всю страницу отдаст `load_blocks`.
    fn add(&mut self, at: usize, block: Option<Block>) -> Option<Vec<Block>> {
        self.blocks[at] = Some(block.filter(is_shown_block));
        let ready = self.blocks.iter().take_while(|b| b.is_some()).count();
        let start: Vec<_> = self.blocks[..ready].iter().flatten().flatten().cloned().collect();
        let is_longer = start.len() > self.shown && ready < self.blocks.len();
        self.shown = self.shown.max(start.len());
        is_longer.then_some(start)
    }
}

fn is_shown_block(b: &Block) -> bool {
    !b.is_empty() && b.kind != 0
}

/// Все блоки грузятся параллельно с ограничением потоков, порядок как в скелете.
/// `on_part` получает начало страницы, пока остальное едет.
fn load_blocks(api: &Api, defs: &[landing::BlockDef], gaps: &Gaps, on_part: &(dyn Fn(Vec<Block>) + Sync)) -> Vec<Block> {
    const WORKERS: usize = 4;
    let arrived = std::sync::Mutex::new(Arrived { blocks: vec![None; defs.len()], shown: 0 });
    let next = std::sync::atomic::AtomicUsize::new(0);
    let load = |at: usize, d: &landing::BlockDef| {
        let block = load_block(api, d, gaps);
        // Под замком: иначе более короткое начало могло бы уйти на экран последним.
        let mut arrived = arrived.lock().unwrap();
        if let Some(start) = arrived.add(at, block) {
            on_part(start);
        }
    };
    std::thread::scope(|sc| {
        for _ in 0..defs.len().min(WORKERS) {
            let (next, load) = (&next, &load);
            sc.spawn(move || loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some(d) = defs.get(at) else { break };
                load(at, d);
            });
        }
    });
    arrived.into_inner().unwrap().blocks.into_iter().flatten().flatten().collect()
}

fn load_block(api: &Api, d: &landing::BlockDef, gaps: &Gaps) -> Option<Block> {
    let uri = d.uri.as_deref()?;
    let v = gaps.fill(&d.kind, api.get_raw(uri).map(Some))?;
    let b = landing_block(&d.kind, &d.title, d.more, uri, landing::parse_block(&d.kind, v.root()));
    if b.is_empty() {
        log(format!("пустой блок {} {uri}: {}", d.kind, v.text().chars().take(1500).collect::<String>()));
    }
    Some(b)
}

pub(super) fn shortcut(title: &str, icon: &str, target: &str, bg: [u8; 3], fg: [u8; 3]) -> LCard {
    LCard { title: title.into(), extra: format!("icon:{icon}"), target: target.into(), bg: Some(bg), fg: Some(fg), ..Default::default() }
}

/// `on_part` получает начало страницы, если она собирается из многих ответов.
pub(super) fn fetch(api: &Api, uid: &str, key: &Key, on_part: &(dyn Fn(PageData) + Sync)) -> Result<PageData, String> {
    let gaps = Gaps::default();
    let d = match key {
        Key::Home => {
            let (_, tabs) = skeleton(api, "main")?;
            let defs = tabs.into_iter().next().map(|t| t.1).unwrap_or_default();
            let mut head = vec![Block::cards(
                SHORTCUTS,
                "",
                vec![
                    shortcut(tr!("Тренды"), "chart", "landing:main:1", [0xff, 0x2d, 0x7a], [0xff, 0x8a, 0x3d]),
                    shortcut(tr!("Книги"), "book", "landing:non_music:0", [0x2b, 0x8c, 0xff], [0x7a, 0xd3, 0xff]),
                    shortcut(tr!("Детям"), "kids", "landing:kids:0", [0xff, 0x8a, 0x00], [0xff, 0xd0, 0x3d]),
                    shortcut(tr!("Подкасты"), "podcast", "landing:non_music:1", [0x1f, 0xb5, 0x4a], [0x9b, 0xe8, 0x5a]),
                    shortcut(tr!("Концерты"), "concerts", "concerts", [0x8c, 0x3b, 0xff], [0xd4, 0x6b, 0xff]),
                ],
            )];
            let page = |head| PageData { has_search: true, unsure: true, ..PageData::new(tr!("Что послушать"), head) };
            let blocks = load_blocks(api, &defs, &gaps, &|start| on_part(page(head.iter().cloned().chain(start).collect())));
            head.extend(blocks);
            page(head)
        }
        Key::Landing(skel, tab, title) => {
            let (mut defs, tabs) = skeleton(api, skel)?;
            defs.extend(tabs.get(*tab).or(tabs.first()).map(|t| t.1.clone()).unwrap_or_default());
            let page = |head| PageData { has_search: true, unsure: true, ..PageData::new(title, head) };
            page(load_blocks(api, &defs, &gaps, &|start| on_part(page(start))))
        }
        Key::Tag(id) => {
            let (title, cards) = api.tag_playlists(id)?;
            PageData::new(&title, vec![Block::cards(GRID, "", cards.iter().map(lcard_from).collect())])
        }
        Key::Concerts => {
            let v = api.get_raw(FEED)?;
            let b = landing::parse_block("CONCERTS_PERSONAL", v.root());
            PageData { has_search: true, ..PageData::new(tr!("Концерты рядом"), vec![Block::cards(CONCERTS, tr!("Концерты для вас"), b.cards)]) }
        }
        Key::Collection => collection(api, &gaps)?,
        Key::Search => {
            let (search_tabs, sug) = std::thread::scope(|sc| {
                let sug = sc.spawn(|| gaps.fill("подсказки", api.get_raw("/search/suggestions/q2v")));
                (skeleton(api, "Search"), sug.join().unwrap_or_default())
            });
            let suggest: Vec<LCard> = sug
                .get("items")
                .and_then(|i| i.as_array())
                .into_iter()
                .flatten()
                .filter_map(|x| x.get("query")?.as_str())
                .map(|q| LCard { title: q.into(), target: format!("query:{q}"), ..Default::default() })
                .collect();
            let (_, tabs) = search_tabs?;
            let mut d = PageData::new("", vec![Block::cards(SUGGEST, "", suggest)]);
            let titles: Vec<(String, Vec<LCard>)> = tabs.iter().map(|t| (t.0.clone(), Vec::new())).collect();
            d.head.push(Block { tabs: titles, ..Block::new(CHIPS, "") });
            // Сначала грузим первую вкладку без конкуренции с остальными, затем остальные тем же пулом.
            let mut ready: Vec<(String, Vec<Block>)> = Vec::with_capacity(tabs.len());
            for (at, (title, defs)) in tabs.iter().enumerate() {
                ready.push((title.clone(), load_blocks(api, defs, &gaps, &|_| {})));
                if at == 0 && tabs.len() > 1 {
                    let rest = tabs.iter().skip(1).map(|(t, _)| (t.clone(), Vec::new()));
                    on_part(PageData { tabs: ready.iter().cloned().chain(rest).collect(), unsure: true, ..d.clone() });
                }
            }
            d.tabs = ready;
            d
        }
        Key::Results(q) => search(api, q)?,
        Key::Artist(id) => artist(api, id, &gaps)?,
        Key::ArtistTracks(id) => PageData::new(tr!("Все треки"), vec![Block::new(PLAY, ""), Block::tracks("", api.artist_tracks(id)?)]),
        Key::ArtistAlbums(id) => {
            let cards = api.artist_albums(id, "direct-albums")?.iter().map(lcard_from).collect();
            PageData::new(tr!("Альбомы"), vec![Block::cards(GRID, "", cards)])
        }
        Key::ArtistPlaylists(id) => {
            let v = api.get_raw(&format!("/artists/{id}/blocks/artist-playlists"))?;
            PageData::new(tr!("Плейлисты"), vec![Block::cards(GRID, "", landing::parse_block("", v.root()).cards)])
        }
        Key::Similar(id) => {
            let cards = api.similar_artists(id)?.iter().map(lcard_from).collect();
            PageData::new(tr!("Похожие исполнители"), vec![Block::cards(GRID, "", cards)])
        }
        Key::About(id) => {
            let v = api.get_raw(&format!("/artists/{id}/brief-info"))?;
            let text = str_at(v.root(), "/artist/description/text").to_string();
            let text = if text.is_empty() { tr!("Описания пока нет.").to_string() } else { text };
            PageData::new(tr!("Об исполнителе"), vec![Block { text, ..Block::new(TEXT, "") }])
        }
        Key::Album(id) => {
            let (album, liked) = std::thread::scope(|sc| {
                let liked = sc.spawn(|| gaps.likes(uid, || api.liked_album_ids(uid)));
                (api.album(id), liked.join().unwrap_or_default())
            });
            let (a, tracks) = album?;
            let year = a.year.map(|y| y.to_string()).unwrap_or_default();
            let sub = [a.artists.clone(), year.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            let bg = tracks.iter().find_map(|t| t.color);
            // Карточка шапки несёт аватар исполнителя, а для просмотра обложки — исполнителей и год.
            let avatar = LCard { title: a.artists.clone(), subtitle: year, covers: a.artist_cover.iter().cloned().collect(), ..Default::default() };
            let liked = liked.contains(&a.id);
            let head = Block {
                subtitle: sub,
                image: a.cover.clone(),
                text: likes_text(a.likes),
                liked,
                bg,
                cards: vec![avatar],
                more: a.artist_list.iter().find(|ar| !ar.id.is_empty()).map(|ar| Key::Artist(ar.id.clone())),
                artists: a.artist_list.clone(),
                ..Block::new(ALBUM_HEAD, &a.title)
            };
            let pos = (1..=tracks.len()).map(|n| n.to_string()).collect();
            let podcast = a.kind == "podcast";
            let episodes = if podcast { format!("{} {}", tracks.len(), plural!(tracks.len() as u64, "выпуск", "выпуска", "выпусков")) } else { tr!("Оглавление").into() };
            let list = Block { kind: NUMBERED, pos, subtitle: a.artists.clone(), best: true, dates: podcast, ..Block::tracks("", tracks) };
            let cover = LCard { covers: a.cover.iter().cloned().collect(), ..Default::default() };
            let wave = Block { subtitle: a.title.clone(), bg, cards: vec![cover], ..Block::new(WAVE, tr!("Моя волна по альбому")) };
            let mut d = PageData { overlay: true, has_search: true, entity: Entity::Album(a.id.clone()), ..PageData::new(&a.title, vec![head]) };
            match &a.about {
                Some(about) => {
                    let title = match a.kind.as_str() {
                        "podcast" => tr!("О подкасте"),
                        "audiobook" => tr!("О книге"),
                        _ => tr!("О сказке"),
                    };
                    let text = Block { text: about_text(&a, about), ..Block::new(TEXT, "") };
                    let tabs = vec![(episodes, vec![list, wave]), (title.to_string(), vec![text])];
                    d.head.push(Block { tabs: tabs.iter().map(|t| (t.0.clone(), Vec::new())).collect(), ..Block::new(CHIPS, "") });
                    d.tabs = tabs;
                }
                None => d.head.extend([list, wave].into_iter().filter(|b| !b.is_empty())),
            }
            d
        }
        Key::Playlist(u, k) => {
            let (playlist, liked) = std::thread::scope(|sc| {
                let liked = sc.spawn(|| gaps.likes(uid, || api.liked_playlist_keys(uid)));
                (api.playlist(u, k), liked.join().unwrap_or_default())
            });
            let (p, tracks) = playlist?;
            let sub = [p.owner.clone(), fmt::tracks_word(tracks.len() as u64)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            let liked = liked.contains(&format!("playlist:{u}:{k}"));
            let head = Block { subtitle: sub, image: p.covers.first().cloned(), text: likes_text(p.likes), liked, ..Block::new(LIST_HEAD, &p.title) };
            PageData { entity: Entity::Playlist(p.uid.clone(), p.kind.clone()), ..PageData::new(&p.title, vec![head, Block { best: true, ..Block::tracks("", tracks) }]) }
        }
        Key::Likes => {
            let tracks = api.liked_tracks(uid)?;
            PageData::new(tr!("Мне нравится"), vec![Block::new(PLAY, ""), Block::tracks("", tracks)])
        }
        Key::LikedArtists => {
            let cards = api
                .liked_artists(uid)?
                .into_iter()
                .map(|a| LCard { title: a.name, covers: a.cover.into_iter().collect(), round: true, target: format!("artist:{}", a.id), ..Default::default() })
                .collect();
            PageData::new(tr!("Любимые исполнители"), vec![Block::cards(GRID, "", cards)])
        }
        Key::Dislikes => {
            let (tracks, artists) = std::thread::scope(|sc| {
                let artists = sc.spawn(|| api.disliked_artists(uid));
                (disliked_tracks(api, uid), artists.join().unwrap_or_else(|_| Err("загрузка прервалась".into())))
            });
            let (tracks, artists) = (tracks?, artists?);
            let artists = artists
                .into_iter()
                .map(|a| LCard { title: a.name, covers: a.cover.into_iter().collect(), round: true, target: format!("artist:{}", a.id), ..Default::default() })
                .collect();
            let tabs = vec![
                (tr!("Треки").to_string(), vec![Block::tracks("", tracks)]),
                (tr!("Исполнители").to_string(), vec![Block::cards(GRID, "", artists)]),
            ];
            let mut d = PageData::new(tr!("Ваши дизлайки"), vec![]);
            d.head.push(Block { tabs: tabs.iter().map(|t| (t.0.clone(), Vec::new())).collect(), ..Block::new(CHIPS, "") });
            d.tabs = tabs;
            d
        }
        Key::Playlists => {
            let playlists = api.collection_playlists()?;
            let mut d = PageData::new(tr!("Плейлисты"), vec![]);
            d.head.push(Block { tabs: playlists.iter().map(|t| (t.0.clone(), Vec::new())).collect(), ..Block::new(CHIPS, "") });
            d.tabs = sorted_playlists(&playlists, PLAYLIST_SORT.load(Ordering::Relaxed));
            d.playlists = playlists;
            d
        }
        Key::Albums => {
            let tabs: Vec<(String, Vec<LCard>)> = api.collection_tabs("albums-liked-and-albums-presaved")?.into_iter().map(|(t, c)| (t, c.iter().map(lcard_from).collect())).collect();
            let mut d = PageData::new(tr!("Альбомы"), vec![]);
            d.head.push(Block { tabs: tabs.iter().map(|t| (t.0.clone(), Vec::new())).collect(), ..Block::new(CHIPS, "") });
            d.tabs = tabs.into_iter().map(|(t, c)| (t, vec![Block::cards(GRID, "", c)])).collect();
            d
        }
        Key::Shelf => {
            let tabs: Vec<(String, Vec<LCard>)> = api.bookshelf()?.into_iter().map(|(t, c)| (t, c.iter().map(lcard_from).collect())).collect();
            let mut d = PageData::new(tr!("Моя полка"), vec![]);
            d.head.push(Block { tabs: tabs.iter().map(|t| (t.0.clone(), Vec::new())).collect(), ..Block::new(CHIPS, "") });
            d.tabs = tabs.into_iter().map(|(t, c)| (t, vec![Block::cards(GRID, "", c)])).collect();
            d
        }
        Key::NewEpisodes => {
            let (title, tracks) = api.new_episodes()?;
            let title = if title.is_empty() { tr!("Новые выпуски") } else { &title };
            let head = if tracks.is_empty() { vec![] } else { vec![Block::new(PLAY, ""), Block::tracks("", tracks)] };
            PageData::new(title, head)
        }
        Key::History => {
            let days = api::history::load(api)?;
            let blocks = days
                .iter()
                .map(|day| {
                    let cards = day
                        .groups
                        .iter()
                        .map(|g| LCard { title: g.title.clone(), subtitle: g.subtitle.clone(), covers: g.cover.iter().cloned().collect(), target: g.target.clone(), ..Default::default() })
                        .collect();
                    Block::cards(ROWS, &day.date, cards)
                })
                .collect();
            PageData::new(tr!("История"), blocks)
        }
        Key::Block(kind, uri, title) => {
            // В блоке лендинга первые восемь карточек, весь список — в его `entities`.
            let full = uri
                .strip_prefix("/landing/block/")
                .and_then(|rest| rest.rsplit('/').next())
                .and_then(|id| landing::block_entities(api, kind, id).ok())
                .filter(|b| !b.cards.is_empty());
            let b = match full {
                Some(b) => b,
                None => landing::parse_block(kind, api.get_raw(uri)?.root()),
            };
            let block = if !b.tracks.is_empty() {
                Block { pos: b.chart.iter().map(|(p, _)| p.to_string()).collect(), ..Block::tracks("", b.tracks) }
            } else if kind.contains("CONCERT") {
                Block::cards(CONCERTS, "", b.cards)
            } else {
                let mut cards = b.cards;
                if kind.contains("NEW_RELEASES") {
                    cards.iter_mut().for_each(|c| c.covers.reverse());
                }
                Block::cards(GRID, "", cards)
            };
            PageData::new(title, vec![block])
        }
    };
    let d = PageData { unsure: gaps.0.into_inner(), ..d.settled() };
    let shown = d.visible();
    if d.unsure && (shown.iter().any(|b| b.kind == EMPTY) || shown.iter().all(|b| b.kind == SHORTCUTS)) {
        return Err("сеть: страница пришла пустой".into());
    }
    Ok(d)
}

pub(super) fn disliked_tracks(api: &Api, uid: &str) -> Result<Vec<Track>, String> {
    let v = api.get_raw(&format!("/users/{uid}/dislikes/tracks"))?;
    let ids: Vec<String> = v
        .pointer("/library/tracks")
        .and_then(|t| t.as_array())
        .into_iter()
        .flatten()
        .filter_map(|t| t.get("id").map(|id| id.as_text().unwrap_or_default()))
        .take(300)
        .collect();
    if ids.is_empty() { Ok(Vec::new()) } else { api.tracks(&ids) }
}

fn collection(api: &Api, gaps: &Gaps) -> Result<PageData, String> {
    let (overview, sk) = std::thread::scope(|sc| {
        let sk = sc.spawn(|| gaps.fill("скелет коллекции", api.get_raw("/landing/skeleton/collection?showWizard=false")));
        (api.collection_overview(8), sk.join().unwrap_or_default())
    });
    let c = overview?;
    gaps.note(c.unsure);
    let heart = sk
        .pointer("/blocks/0/data/tabs/0/blocks")
        .and_then(|b| b.as_array())
        .and_then(|a| a.iter().find(|b| b.get("type").and_then(|t| t.as_str()) == Some("COLLECTION_FAVOURITE_PLAYLIST")))
        .and_then(|b| b.pointer("/data/cover/uri"))
        .and_then(|u| u.as_str())
        .map(String::from);
    let likes = Block { subtitle: fmt::tracks_word(c.likes_count), image: heart, more: Some(Key::Likes), ..Block::new(LIKES_HEAD, tr!("Мне нравится")) };
    let preview = Block { kind: TRACK_COLUMNS, ..Block::tracks("", c.likes_preview.into_iter().take(15).collect()) };
    let first_names = |names: Vec<String>| names.into_iter().take(3).collect::<Vec<_>>().join(", ");
    let pls: Vec<_> = c.playlist_tabs.first().map(|t| t.1.clone()).unwrap_or_default();
    let als: Vec<_> = c.album_tabs.first().map(|t| t.1.clone()).unwrap_or_default();
    let tiles = vec![
        LCard {
            title: tr!("Плейлисты").into(),
            subtitle: first_names(pls.iter().map(|p| p.title.clone()).collect()),
            covers: pls.first().and_then(|p| p.covers.first().cloned()).into_iter().collect(),
            target: "playlists".into(),
            ..Default::default()
        },
        LCard {
            title: tr!("Альбомы").into(),
            subtitle: first_names(als.iter().map(|a| a.title.clone()).collect()),
            covers: als.first().and_then(|a| a.cover.clone()).into_iter().collect(),
            target: "albums".into(),
            ..Default::default()
        },
        LCard { title: tr!("Клипы").into(), extra: "icon:clip".into(), ..Default::default() },
        LCard { title: tr!("Книги").into(), extra: "icon:book".into(), target: "landing:non_music:0".into(), ..Default::default() },
        LCard { title: tr!("Подкасты").into(), extra: "icon:podcast".into(), target: "landing:non_music:1".into(), ..Default::default() },
        LCard { title: tr!("Детям").into(), extra: "icon:kids".into(), target: "landing:kids:0".into(), ..Default::default() },
    ];
    let mut head = vec![likes, preview];
    if !c.top_artists.is_empty() {
        let cards = c
            .top_artists
            .iter()
            .map(|t| LCard {
                title: t.artist.name.clone(),
                subtitle: format!("{} · {}", t.position, listened(t.seconds)),
                covers: t.artist.cover.iter().cloned().collect(),
                round: true,
                target: format!("artist:{}", t.artist.id),
                ..Default::default()
            })
            .collect();
        head.push(Block::cards(ARTISTS, tr!("Любимые исполнители"), cards).more(Key::LikedArtists));
    }
    head.push(Block::cards(TILES, tr!("Ещё у вас в Коллекции"), tiles));
    head.push(Block::new(HEADING, tr!("Ваши дизлайки")).more(Key::Dislikes));
    Ok(PageData { has_search: true, ..PageData::new(tr!("Коллекция"), head) })
}

pub(super) fn search(api: &Api, q: &str) -> Result<PageData, String> {
    let r = api.search(q, "all")?;
    let artists = r.artists.iter().map(|a| LCard { title: a.name.clone(), covers: a.cover.iter().cloned().collect(), round: true, target: format!("artist:{}", a.id), ..Default::default() }).collect();
    let albums = r.albums.iter().map(|a| lcard_from(&api::album_card(a))).collect();
    let playlists = r.playlists.iter().map(|p| lcard_from(&api::playlist_card(p))).collect();
    let podcasts = r.podcasts.iter().map(|a| lcard_from(&api::album_card(a))).collect();
    let mut head = vec![
        Block::tracks(tr!("Треки"), r.tracks.into_iter().take(10).collect()),
        Block::cards(ARTISTS, tr!("Исполнители"), artists),
        Block::cards(CARDS, tr!("Альбомы"), albums),
        Block::cards(CARDS, tr!("Плейлисты"), playlists),
        Block::cards(CARDS, tr!("Подкасты и книги"), podcasts),
        Block::tracks(tr!("Выпуски"), r.podcast_episodes.into_iter().take(10).collect()),
    ];
    head.retain(|b| !b.is_empty());
    if head.is_empty() {
        head.push(Block { text: tr!("По запросу «{query}» ничего не нашлось", query = q), ..Block::new(EMPTY, "") });
    }
    Ok(PageData { head, ..Default::default() })
}

fn artist(api: &Api, id: &str, gaps: &Gaps) -> Result<PageData, String> {
    let (full, brief) = std::thread::scope(|sc| {
        let brief = sc.spawn(|| gaps.fill("описание исполнителя", api.get_raw(&format!("/artists/{id}/brief-info"))));
        (api.artist_full(id), brief.join().unwrap_or_default())
    });
    let a = full?;
    gaps.note(a.unsure);
    let likes = brief.pointer("/artist/likesCount").and_then(|x| x.as_u64()).unwrap_or(0);
    let about = str_at(brief.root(), "/artist/description/text").to_string();
    let photo = a.cover.clone();
    let head = Block {
        subtitle: a.listeners.map(|n| tr!("{count} за месяц", count = fmt::group_digits(n))).unwrap_or_default(),
        image: photo.clone(),
        bg: a.color,
        text: likes_text(likes),
        liked: false,
        ..Block::new(ARTIST_HEAD, &a.name)
    };
    let mut blocks = vec![
        head,
        Block::tracks(tr!("Популярные треки"), a.popular.clone()).more(Key::ArtistTracks(id.into())),
        Block { subtitle: a.name.clone(), ..Block::new(WAVE, tr!("Моя волна по артисту")) },
    ];
    let albums: Vec<LCard> = if a.albums.is_empty() { &a.studio } else { &a.albums }.iter().map(lcard_from).collect();
    blocks.push(Block::cards(CARDS, tr!("Популярные альбомы"), albums).more(Key::ArtistAlbums(id.into())));
    if let Some(r) = &a.release {
        blocks.push(Block::cards(CARDS, tr!("Новый релиз"), vec![lcard_from(r)]));
    }
    if !a.playlists.is_empty() {
        blocks.push(Block { subtitle: a.name.clone(), ..Block::new(LINK, tr!("Плейлисты, где встречается")) }.more(Key::ArtistPlaylists(id.into())));
    }
    if !about.is_empty() {
        blocks.push(Block { image: photo, ..Block::new(ABOUT, tr!("Об исполнителе")) }.more(Key::About(id.into())));
    }
    if !a.compilations.is_empty() {
        blocks.push(Block::cards(CARDS, tr!("Сборники"), a.compilations.iter().map(lcard_from).collect()));
    }
    blocks.push(Block::cards(ARTISTS, tr!("Похожие исполнители"), a.similar.iter().map(lcard_from).collect()).more(Key::Similar(id.into())));
    Ok(PageData { overlay: true, has_search: true, entity: Entity::Artist(id.into()), ..PageData::new(&a.name, blocks) })
}

#[cfg(test)]
#[test]
fn a_page_grows_downwards_and_never_shrinks() {
    let block = |n: &str| Some(Block { text: n.into(), ..Block::new(TEXT, n) });
    let names = |part: Option<Vec<Block>>| part.map(|p| p.into_iter().map(|b| b.title).collect::<Vec<_>>());
    let mut page = Arrived { blocks: vec![None; 4], shown: 0 };
    assert_eq!(names(page.add(1, block("1"))), None, "верхний ещё едет");
    assert_eq!(names(page.add(0, None)).unwrap(), ["1"], "сорвавшийся блок остальных не держит");
    assert_eq!(names(page.add(3, block("3"))), None);
    assert_eq!(names(page.add(2, block("2"))), None, "дальше страница целая, её покажут и так");
}
