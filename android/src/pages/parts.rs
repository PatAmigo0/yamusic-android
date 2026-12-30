//! Блоки страницы в моделях Slint: части длинных списков, карточки, строки и их картинки.

use super::*;

/// Сколько треков в одной части списка: ListView создаёт только видимые части.
pub(super) const PART_ROWS: usize = 12;
/// Сколько карточек в одной части сетки. Делится на любое число столбцов из pages.slint.
pub(super) const PART_CARDS: usize = 12;

/// Блок на экране: блок страницы `block` и его треки или карточки сетки `rows`. Длинный список
/// режется на части, иначе «Мне нравится» на тысячи треков создаёт все строки сразу.
pub(super) struct Part {
    pub(super) block: usize,
    pub(super) rows: Range<usize>,
    pub(super) loaded: bool,
}

pub(super) fn parts_of(block: usize, b: &Block) -> Vec<Part> {
    let (n, step) = match b.kind {
        TRACKS | NUMBERED => (b.tracks.len(), PART_ROWS),
        GRID | CONCERTS => (b.shown_cards().len(), PART_CARDS),
        ROWS => (b.shown_cards().len(), PART_ROWS),
        _ => (b.tracks.len(), usize::MAX),
    };
    if n <= step {
        return vec![Part { block, rows: 0..n, loaded: false }];
    }
    (0..n).step_by(step).map(|s| Part { block, rows: s..(s + step).min(n), loaded: false }).collect()
}

/// На сколько частей от показанной остаются картинки. Часть сетки занимает почти весь экран.
pub(super) fn keep_parts(kind: i32) -> usize {
    match kind {
        // Обложка концерта весит полтора мегабайта.
        CONCERTS => 1,
        GRID => 4,
        _ => 6,
    }
}

/// Режется ли блок на части по карточкам: тогда `rows` части считает их, а не треки.
fn is_split_by_cards(kind: i32) -> bool {
    matches!(kind, GRID | ROWS | CONCERTS)
}

/// Карточки и треки, которые показывает часть.
fn shown_in<'a>(b: &'a Block, rows: &Range<usize>) -> (&'a [LCard], &'a [Track]) {
    if is_split_by_cards(b.kind) { (&b.shown_cards()[rows.clone()], &[]) } else { (b.shown_cards(), &b.tracks[rows.clone()]) }
}

/// Нарисует ли часть `rows` свежего блока ровно то же, что прежнего.
pub(super) fn is_same_part(old: &Block, new: &Block, rows: &Range<usize>) -> bool {
    let Block {
        kind,
        title,
        subtitle,
        more,
        artists,
        cards: _,
        tabs,
        chip,
        tracks: _,
        pos,
        image,
        text,
        bg,
        liked,
        disliked,
        best,
        dates,
    } = old;
    if *kind != new.kind
        || *title != new.title
        || *subtitle != new.subtitle
        || *more != new.more
        || *artists != new.artists
        || *tabs != new.tabs
        || *chip != new.chip
        || *image != new.image
        || *text != new.text
        || *bg != new.bg
        || *liked != new.liked
        || *disliked != new.disliked
        || *best != new.best
        || *dates != new.dates
    {
        return false;
    }
    let list = if is_split_by_cards(new.kind) { new.shown_cards().len() } else { new.tracks.len() };
    let was = if is_split_by_cards(old.kind) { old.shown_cards().len() } else { old.tracks.len() };
    if rows.end > list || rows.end > was {
        return false;
    }
    pos.get(rows.clone()).unwrap_or_default() == new.pos.get(rows.clone()).unwrap_or_default()
        && shown_in(old, rows) == shown_in(new, rows)
}

pub(super) fn color(c: Option<[u8; 3]>, fallback: Color) -> Color {
    c.map_or(fallback, |[r, g, b]| Color::from_rgb_u8(r, g, b))
}

pub(super) fn icon_for(name: &str, icons: Option<&Icons<'_>>) -> Image {
    let Some(icons) = icons else { return Image::default() };
    match name {
        "chart" => icons.get_chart(),
        "book" => icons.get_book(),
        "kids" => icons.get_kids(),
        "podcast" => icons.get_podcast(),
        "concerts" => icons.get_tab_concerts(),
        "clip" => icons.get_clip(),
        "playlist" => icons.get_playlist(),
        "album" => icons.get_album(),
        _ => Image::default(),
    }
}

pub(super) fn pcard(c: &LCard, icons: Option<&Icons<'_>>) -> PCard {
    let (month, day, weekday) = c.date.clone().unwrap_or_default();
    let icon = c.extra.strip_prefix("icon:").map(|n| icon_for(n, icons));
    let plate = c.bg.filter(|_| c.covers.is_empty() && c.extra.is_empty());
    PCard {
        title: c.title.clone().into(),
        subtitle: c.subtitle.clone().into(),
        sub2: if icon.is_some() { "icon".into() } else { c.sub2.clone().into() },
        cover: icon.unwrap_or_default(),
        cover2: Image::default(),
        round: c.round,
        explicit: c.explicit,
        bg: color(c.bg, Color::from_rgb_u8(0x33, 0x33, 0x33)),
        fg: plate.map_or_else(|| color(c.fg, Color::from_rgb_u8(0xff, 0xff, 0xff)), |bg| crate::look::ink_on(bg, c.fg.unwrap_or([0xff; 3]))),
        plate: plate.is_some(),
        month: month.into(),
        day: day.into(),
        weekday: weekday.into(),
    }
}

pub(super) fn prow(t: &Track, pos: Option<&String>, best: bool) -> PRow {
    PRow {
        id: t.id.clone().into(),
        title: if t.version.is_empty() { t.title.clone() } else { format!("{} {}", t.title, t.version) }.into(),
        subtitle: if t.artists.is_empty() { t.album_title.clone() } else { t.artists.clone() }.into(),
        cover: Image::default(),
        explicit: t.explicit,
        pos: pos.cloned().unwrap_or_default().into(),
        best: best && t.best,
    }
}

/// Блок на экране с треками или карточками `rows`; у продолжения длинного списка нет заголовка.
pub(super) fn pblock(b: &Block, rows: Range<usize>, icons: Option<&Icons<'_>>) -> PBlock {
    let first = rows.start;
    let (cards, rows) = if is_split_by_cards(b.kind) { (&b.shown_cards()[rows], 0..0) } else { (b.shown_cards(), rows) };
    let mut cards: Vec<PCard> = cards.iter().map(|c| pcard(c, icons)).collect();
    // На карточках новинок текст всегда белый.
    if b.kind == RELEASES {
        cards.iter_mut().for_each(|c| c.bg = crate::look::under_white([c.bg.red(), c.bg.green(), c.bg.blue()]));
    }
    let mut rows: Vec<PRow> = rows.map(|i| prow(&b.tracks[i], b.pos.get(i), b.best)).collect();
    if b.dates {
        let today = chrono::Local::now().date_naive();
        for (row, t) in rows.iter_mut().zip(&b.tracks[first..]) {
            row.subtitle = t.pub_date.map(|day| episode_day(day, today)).unwrap_or_default().into();
        }
    }
    // В альбоме оригинал подписывает только треки с другим составом исполнителей.
    if b.kind == NUMBERED {
        rows.iter_mut().filter(|r| r.subtitle.as_str() == b.subtitle).for_each(|r| r.subtitle = "".into());
    }
    let chips: Vec<SharedString> = b.tabs.iter().map(|t| SharedString::from(t.0.as_str())).collect();
    PBlock {
        kind: b.kind,
        title: if first == 0 { b.title.clone().into() } else { SharedString::default() },
        subtitle: b.subtitle.clone().into(),
        more: first == 0 && b.more.is_some(),
        cards: ModelRc::from(Rc::new(VecModel::from(cards))),
        rows: ModelRc::from(Rc::new(VecModel::from(rows))),
        chips: ModelRc::from(Rc::new(VecModel::from(chips))),
        chip: b.chip as i32,
        image: Image::default(),
        text: b.text.clone().into(),
        bg: crate::look::under_white(b.bg.unwrap_or([0x55; 3])),
        liked: b.liked,
        disliked: b.disliked,
    }
}

/// Размер картинки в точках экрана для блока.
pub(super) fn card_dp(kind: i32) -> f32 {
    match kind {
        MIXES => 96.0,
        PROMO | BANNERS | ABOUT | RELEASES => 400.0,
        WAVE => 56.0,
        CONCERTS | GRID => 200.0,
        PAIR | ROWS | TILES => 72.0,
        VIBES => 400.0,
        _ => 140.0,
    }
}

/// Первая и вторая картинка карточки бывают разного размера; `None`: вторую блок не показывает.
pub(super) fn cover_dp(kind: i32, slot: usize) -> Option<f32> {
    match (kind, slot) {
        (RELEASES, 0) => Some(82.0),
        (PROMO, 0) => Some(104.0),
        (RELEASES | PROMO, _) | (_, 0) => Some(card_dp(kind)),
        _ => None,
    }
}

fn is_loaded(img: &Image) -> bool {
    img.size().width > 0
}

/// Перенести картинки прежнего блока на свежий: на экране они не мигнут.
pub(super) fn keep_images(old: (&Block, &Range<usize>, &PBlock), new: (&Block, &Range<usize>, &mut PBlock)) {
    let ((was, was_rows, from), (b, rows, to)) = (old, new);
    if was.kind != b.kind {
        return;
    }
    if was.image == b.image {
        to.image = from.image.clone();
    }
    let ((old_cards, old_tracks), (cards, tracks)) = (shown_in(was, was_rows), shown_in(b, rows));
    let known: HashMap<&[String], PCard> = old_cards.iter().map(|c| c.covers.as_slice()).zip(from.cards.iter()).collect();
    for (i, c) in cards.iter().enumerate().filter(|(_, c)| !c.covers.is_empty()) {
        if let (Some(k), Some(mut row)) = (known.get(c.covers.as_slice()), to.cards.row_data(i)) {
            (row.cover, row.cover2) = (k.cover.clone(), k.cover2.clone());
            to.cards.set_row_data(i, row);
        }
    }
    let known: HashMap<&str, Image> = old_tracks.iter().zip(from.rows.iter()).filter_map(|(t, r)| Some((t.cover.as_deref()?, r.cover))).collect();
    for (i, t) in tracks.iter().enumerate() {
        if let (Some(k), Some(mut row)) = (t.cover.as_deref().and_then(|c| known.get(c)), to.rows.row_data(i)) {
            row.cover = k.clone();
            to.rows.set_row_data(i, row);
        }
    }
}

/// Сторона обложки в строке трека.
const ROW_DP: f32 = 52.0;

fn head_dp(kind: i32) -> f32 {
    match kind {
        LIKES_HEAD => 84.0,
        ALBUM_HEAD | LIST_HEAD => 240.0,
        _ => 420.0,
    }
}

fn card_url(kind: i32, uri: &str, size: u32) -> String {
    if kind == BANNERS { api::pic_wide(uri) } else { api::pic(uri, size) }
}

/// Столько картинок с запасом занимают первый экран вкладки.
const FIRST_SCREEN: usize = 12;

/// Адреса и размеры картинок, с которых страница начинается.
fn first_images(page: &PageData, scale: f32) -> Vec<(String, u32)> {
    let px = |dp: f32| ((dp * scale).round() as u32).clamp(1, 1000);
    let mut out = Vec::new();
    let tab = page.tabs.get(page.tab).map(|(_, blocks)| blocks.as_slice()).unwrap_or_default();
    for b in page.head.iter().chain(tab) {
        if let Some(uri) = &b.image {
            out.push((api::pic(uri, px(head_dp(b.kind))), px(head_dp(b.kind))));
        }
        let count = if is_split_by_cards(b.kind) { b.shown_cards().len() } else { b.tracks.len() };
        let (cards, tracks) = shown_in(b, &(0..count.min(5)));
        for c in cards.iter().filter(|c| !c.extra.starts_with("icon:")).take(4) {
            for (slot, uri) in c.covers.iter().filter(|u| !u.is_empty()).take(2).enumerate() {
                if let Some(size) = cover_dp(b.kind, slot).map(px) {
                    out.push((card_url(b.kind, uri, size), size));
                }
            }
        }
        out.extend(tracks.iter().filter_map(|t| Some((api::pic(t.cover.as_ref()?, px(ROW_DP)), px(ROW_DP)))));
        if out.len() >= FIRST_SCREEN {
            break;
        }
    }
    out.truncate(FIRST_SCREEN);
    out
}

/// Приготовить картинки первого экрана ещё не открытой вкладки: она появится сразу целой.
pub(super) fn warm(page: &PageData, scale: f32) {
    IMAGES.with(|images| {
        for (url, size) in first_images(page, scale) {
            images.get(&url, size, |_| {});
        }
    });
}

/// Запрашивает только картинки, которых ещё нет: часть попадает на экран не один раз.
pub(super) fn load_block_images(blocks: &Rc<VecModel<PBlock>>, bi: usize, b: &Block, shown_rows: Range<usize>, scale: f32) {
    let (shown_cards, shown_tracks) = shown_in(b, &shown_rows);
    let Some(pb) = blocks.row_data(bi) else { return };
    let px = |dp: f32| ((dp * scale).round() as u32).clamp(1, 1000);
    IMAGES.with(|images| {
        images.start_batch();
        if let Some(uri) = b.image.as_ref().filter(|_| !is_loaded(&pb.image)) {
            let size = px(head_dp(b.kind));
            let (m, url) = (Rc::downgrade(blocks), api::pic(uri, size));
            images.get_cancellable(&url, size, move |img| {
                let Some(m) = m.upgrade() else { return };
                if let Some(mut row) = m.row_data(bi) {
                    row.image = img.clone();
                    m.set_row_data(bi, row);
                }
            });
        }
        let cards = pb.cards.clone();
        for (i, c) in shown_cards.iter().enumerate() {
            if c.extra.starts_with("icon:") {
                continue;
            }
            for (slot, uri) in c.covers.iter().filter(|u| !u.is_empty()).take(2).enumerate() {
                let Some(dp) = cover_dp(b.kind, slot) else { continue };
                if cards.row_data(i).is_some_and(|c| is_loaded(if slot == 0 { &c.cover } else { &c.cover2 })) {
                    continue;
                }
                let size = px(dp);
                let m = cards.clone();
                let url = card_url(b.kind, uri, size);
                images.get_shown(&url, size, move |img| {
                    if let Some(mut row) = m.row_data(i) {
                        if slot == 0 {
                            row.cover = img.clone();
                        } else {
                            row.cover2 = img.clone();
                        }
                        m.set_row_data(i, row);
                    }
                });
            }
        }
        let rows = pb.rows.clone();
        let size = px(ROW_DP);
        for (i, t) in shown_tracks.iter().enumerate() {
            let Some(uri) = &t.cover else { continue };
            if rows.row_data(i).is_some_and(|r| is_loaded(&r.cover)) {
                continue;
            }
            let m = rows.clone();
            images.get_shown(&api::pic(uri, size), size, move |img| {
                if let Some(mut row) = m.row_data(i) {
                    row.cover = img.clone();
                    m.set_row_data(i, row);
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(title: &str, cover: &str) -> LCard {
        LCard { title: title.into(), covers: vec![cover.into()], ..Default::default() }
    }

    #[test]
    fn a_tab_is_warmed_up_to_the_end_of_its_first_screen() {
        let reply = api::json::Reply::parse(r#"{"id": 7, "title": "track"}"#.into()).ok().unwrap();
        let plain = api::parse_track(reply.root()).unwrap();
        let track = |cover: &str| {
            let mut track = plain.clone();
            track.cover = Some(cover.into());
            track
        };
        let likes = Block { image: Some("heart".into()), ..Block::new(LIKES_HEAD, "Мне нравится") };
        // Треков меньше, чем строк на экране.
        let short = Block::tracks("", vec![track("a"), track("b")]);
        let page = PageData::new("Коллекция", vec![likes, short]);
        let found = first_images(&page, 2.0);
        assert_eq!(found, [(api::pic("heart", 168), 168), (api::pic("a", 104), 104), (api::pic("b", 104), 104)]);

        let long: Vec<_> = (0..9).map(|_| Block::tracks("", (0..9).map(|_| track("x")).collect())).collect();
        assert_eq!(first_images(&PageData::new("", long), 2.0).len(), FIRST_SCREEN);
    }

    fn picture() -> Image {
        Image::from_rgba8(slint::SharedPixelBuffer::new(2, 2))
    }

    fn concerts(n: usize) -> Block {
        Block::cards(CONCERTS, "Концерты", (0..n).map(|i| card(&i.to_string(), &format!("u{i}"))).collect())
    }

    #[test]
    fn concerts_are_split_and_every_card_is_shown_once() {
        let parts = parts_of(0, &concerts(PART_CARDS * 2 + 1));
        assert_eq!(parts.iter().map(|p| p.rows.clone()).collect::<Vec<_>>(), [0..12, 12..24, 24..25]);
    }

    #[test]
    fn only_the_part_with_a_change_is_drawn_again() {
        let old = concerts(24);
        let mut new = old.clone();
        new.cards[20].title = "другой".into();
        assert!(is_same_part(&old, &new, &(0..12)));
        assert!(!is_same_part(&old, &new, &(12..24)));
        new = old.clone();
        new.title = "Рядом".into();
        assert!(!is_same_part(&old, &new, &(0..12)), "заголовок блока тоже виден");
        new = concerts(12);
        assert!(!is_same_part(&old, &new, &(12..24)), "части больше нет");
    }

    #[test]
    fn covers_follow_their_cards_to_the_fresh_page() {
        let old = concerts(2);
        let shown = pblock(&old, 0..2, None);
        for i in 0..2 {
            let mut row = shown.cards.row_data(i).unwrap();
            row.cover = picture();
            shown.cards.set_row_data(i, row);
        }
        // Сервер поставил вперёд новый концерт.
        let new = Block { cards: vec![card("новый", "n"), old.cards[0].clone(), old.cards[1].clone()], ..old.clone() };
        let mut fresh = pblock(&new, 0..3, None);
        keep_images((&old, &(0..2), &shown), (&new, &(0..3), &mut fresh));
        assert_eq!(fresh.cards.iter().map(|c| is_loaded(&c.cover)).collect::<Vec<_>>(), [false, true, true]);
    }
}
