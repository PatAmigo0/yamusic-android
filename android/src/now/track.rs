//! Смена трека: картинки, текст песни, исполнители и похожие.

use super::*;

/// Заиграл другой трек: всё про старый убрать, про новый — запросить.
pub fn track_changed(track: Option<&Track>) {
    with(|s| {
        if s.track.as_ref().map(|t| &t.id) == track.map(|t| &t.id) {
            return;
        }
        s.track = track.cloned();
        PLAYING.with(|p| *p.borrow_mut() = track.map(|t| t.id.clone()).unwrap_or_default());
        s.synced.clear();
        s.artists.clear();
        s.similar.clear();
        let Some(ui) = s.ui.upgrade() else { return };
        let now = ui.global::<Now>();
        let Some(t) = track else {
            now.set_has_track(false);
            return;
        };
        now.set_has_track(true);
        now.set_title(t.title.clone().into());
        now.set_version(t.version.clone().into());
        now.set_artists(t.artists.clone().into());
        now.set_artist(t.artist_list.first().map(|a| a.name.clone()).unwrap_or_default().into());
        now.set_explicit(t.explicit);
        now.set_bg(t.color.map_or(slint::Color::from_rgb_u8(0x1f, 0x1f, 0x1f), |[r, g, b]| slint::Color::from_rgb_u8(r, g, b)));
        now.set_duration_text(time(t.duration_ms as f32 / 1000.0).into());
        now.set_has_lyrics(t.lyrics);
        now.set_lyrics(ModelRc::default());
        now.set_lyric(-1);
        now.set_artist_cards(ModelRc::default());
        now.set_similar(ModelRc::default());
        for pic in [Pic::Cover, Pic::CoverBig, Pic::Avatar, Pic::Cutout] {
            set_pic(&now, pic, Image::default());
        }

        let px = |dp: f32| (dp * ui.window().scale_factor()).round() as u32;
        let image = |s: &State, uri: Option<&String>, size: u32, pic: Pic| {
            let Some(uri) = uri else { return };
            let (weak, id) = (s.ui.clone(), t.id.clone());
            s.images.get(&api::pic(uri, size), size, move |img| {
                let Some(ui) = weak.upgrade() else { return };
                if PLAYING.with(|p| *p.borrow() == id) {
                    set_pic(&ui.global::<Now>(), pic, img.clone());
                }
            });
        };
        let first = t.artist_list.first();
        image(s, t.cover.as_ref(), px(96.0), Pic::Cover);
        image(s, t.cover.as_ref(), px(355.0), Pic::CoverBig);
        image(s, first.and_then(|a| a.cover.as_ref()), px(52.0), Pic::Avatar);
        image(s, first.and_then(|a| a.cutout.as_ref()), px(355.0), Pic::Cutout);

        if t.lyrics {
            let (api, id) = (s.api.clone(), t.id.clone());
            std::thread::spawn(move || {
                let res = api.lyrics(&id);
                deliver(id, res, "текст песни", |s, ui, l| {
                    let lines: Vec<slint::SharedString> = if l.synced.is_empty() {
                        l.text.iter().map(|x| x.as_str().into()).collect()
                    } else {
                        l.synced.iter().map(|x| x.text.as_str().into()).collect()
                    };
                    s.synced = l.synced;
                    let now = ui.global::<Now>();
                    now.set_has_lyrics(!lines.is_empty());
                    now.set_lyrics(ModelRc::new(VecModel::from(lines)));
                });
            });
        }

        let artists: Vec<String> = t.artist_list.iter().map(|a| a.id.clone()).filter(|id| !id.is_empty()).take(4).collect();
        if !artists.is_empty() {
            let (api, id) = (s.api.clone(), t.id.clone());
            std::thread::spawn(move || {
                let found = std::thread::scope(|sc| {
                    let asked: Vec<_> = artists.iter().map(|a| sc.spawn(|| api.artist_brief(a).ok())).collect();
                    asked.into_iter().filter_map(|a| a.join().ok().flatten()).collect()
                });
                let res: api::Res<Vec<_>> = Ok(found);
                deliver(id, res, "исполнители трека", |s, ui, list| s.set_artists(ui, list));
            });
        }

        let (api, id) = (s.api.clone(), t.id.clone());
        std::thread::spawn(move || {
            let res = api.similar_tracks(&id);
            deliver(id, res, "похожие треки", |s, ui, list| s.set_similar(ui, list));
        });
    });
}

/// Номер строки, которая поётся на секунде `pos`; -1 — текст без времени.
pub fn lyric_at(pos: f32) -> i32 {
    with(|s| s.synced.iter().rposition(|l| l.from <= pos + 0.2).map_or(if s.synced.is_empty() { -1 } else { 0 }, |i| i as i32)).unwrap_or(-1)
}

pub fn api() -> Option<Arc<Api>> {
    with(|s| s.api.clone())
}

pub fn similar() -> Vec<Track> {
    with(|s| s.similar.clone()).unwrap_or_default()
}

/// Строка трека для списков; обложку дозагружает тот, кто строит модель.
pub fn track_row(t: &Track) -> Row {
    Row { title: t.title.clone().into(), subtitle: t.artists.clone().into(), cover: Image::default(), explicit: t.explicit }
}

/// Фото исполнителя тает книзу, к плашке трека, как у оригинала.
pub(super) fn fade_bottom(img: &Image) -> Image {
    let Some(mut buf): Option<SharedPixelBuffer<Rgba8Pixel>> = img.to_rgba8() else { return img.clone() };
    let (w, h) = (buf.width() as usize, buf.height() as usize);
    let pixels = buf.make_mut_slice();
    for y in h * 6 / 10..h {
        let k = ((0.92 - y as f32 / h as f32) / 0.32).clamp(0.0, 1.0);
        let k = k * k * (3.0 - 2.0 * k);
        for p in &mut pixels[y * w..(y + 1) * w] {
            p.a = (p.a as f32 * k) as u8;
        }
    }
    Image::from_rgba8(buf)
}
