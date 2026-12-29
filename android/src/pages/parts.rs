//! Блоки страницы в моделях Slint: части длинных списков, карточки, строки и их картинки.

use super::*;

/// Сколько треков в одной части списка: ListView создаёт только видимые части.
pub(super) const PART_ROWS: usize = 12;
/// Сколько карточек в одной части сетки.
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
        GRID => (b.shown_cards().len(), PART_CARDS),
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
    if kind == GRID { 4 } else { 6 }
}

pub(super) fn color(c: Option<[u8; 3]>, fallback: Color) -> Color {
    c.map_or(fallback, |[r, g, b]| Color::from_rgb_u8(r, g, b))
}

pub(super) fn icon_for(name: &str, icons: &Icons) -> Image {
    match name {
        "chart" => icons.chart.clone(),
        "book" => icons.book.clone(),
        "kids" => icons.kids.clone(),
        "podcast" => icons.podcast.clone(),
        "clip" => icons.clip.clone(),
        "playlist" => icons.playlist.clone(),
        "album" => icons.album.clone(),
        _ => Image::default(),
    }
}

pub(super) fn pcard(c: &LCard, icons: &Icons) -> PCard {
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
pub(super) fn pblock(b: &Block, rows: Range<usize>, icons: &Icons) -> PBlock {
    let first = rows.start;
    let (cards, rows) = if matches!(b.kind, GRID | ROWS) { (&b.shown_cards()[rows], 0..0) } else { (b.shown_cards(), rows) };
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

/// Запрашивает только картинки, которых ещё нет: часть попадает на экран не один раз.
pub(super) fn load_block_images(blocks: &Rc<VecModel<PBlock>>, bi: usize, b: &Block, shown_rows: Range<usize>, scale: f32) {
    let (shown_cards, shown_rows) = if matches!(b.kind, GRID | ROWS) { (&b.shown_cards()[shown_rows], 0..0) } else { (b.shown_cards(), shown_rows) };
    let Some(pb) = blocks.row_data(bi) else { return };
    let px = |dp: f32| ((dp * scale).round() as u32).clamp(1, 1000);
    IMAGES.with(|images| {
        if let Some(uri) = b.image.as_ref().filter(|_| !is_loaded(&pb.image)) {
            let size = px(match b.kind {
                LIKES_HEAD => 84.0,
                ALBUM_HEAD | LIST_HEAD => 240.0,
                _ => 420.0,
            });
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
                let url = if b.kind == BANNERS { api::pic_wide(uri) } else { api::pic(uri, size) };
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
        let size = px(52.0);
        for (i, t) in b.tracks[shown_rows].iter().enumerate() {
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
