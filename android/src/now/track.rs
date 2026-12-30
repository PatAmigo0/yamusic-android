//! Смена трека: картинки, текст песни, исполнители и похожие.

use super::*;

/// Треки, сменившиеся быстрее, пролистывают: подробности про них не нужны.
const LEAFING: Duration = Duration::from_millis(600);

/// Заиграл другой трек: всё про старый убрать, про новый — запросить.
pub fn track_changed(track: Option<&Track>) {
    with(|s| {
        if s.track.as_ref().map(|t| &t.id) == track.map(|t| &t.id) {
            return;
        }
        let cutout = track.and_then(cutout_of).cloned();
        // Тот же исполнитель: его фото остаётся на экране.
        let same_photo = cutout.is_some() && cutout.as_ref() == s.track.as_ref().and_then(cutout_of);
        s.track = track.cloned();
        PLAYING.with(|p| *p.borrow_mut() = track.map(|t| t.id.clone()).unwrap_or_default());
        s.images.cancel_track();
        s.synced.clear();
        s.artists.clear();
        s.photos_wait = None;
        s.similar.clear();
        s.details_failed = false;
        s.details.stop();
        let Some(ui) = s.ui.upgrade() else { return };
        let now = ui.global::<Now>();
        now.set_has_track(track.is_some());
        let Some(t) = track else {
            // Волна ждёт новую пачку: на плашке статус, а не прошлый трек.
            now.set_title(Default::default());
            now.set_version(Default::default());
            now.set_artists(Default::default());
            now.set_artist(Default::default());
            now.set_explicit(false);
            now.set_has_lyrics(false);
            now.set_has_cutout(false);
            return clear_details(&now, false);
        };
        now.set_title(t.title.clone().into());
        now.set_version(t.version.clone().into());
        now.set_artists(t.artists.clone().into());
        now.set_artist(t.artist_list.first().map(|a| a.name.clone()).unwrap_or_default().into());
        now.set_explicit(t.explicit);
        now.set_bg(crate::look::under_text(t.color.unwrap_or([0x1f; 3])));
        now.set_duration_text(time(t.duration_ms as f32 / 1000.0).into());
        now.set_has_lyrics(t.lyrics);
        now.set_has_cutout(cutout.is_some());
        clear_details(&now, same_photo);
        s.track_image(&ui, t, t.cover.as_ref(), 96.0, Pic::Cover);
        let leafing = s.changed_at.replace(Instant::now()).is_some_and(|at| at.elapsed() < LEAFING);
        if !leafing {
            return s.load_details();
        }
        s.details.start(slint::TimerMode::SingleShot, LEAFING, || {
            with(State::load_details);
        });
    });
}

/// Фото без фона есть только у первого исполнителя трека.
fn cutout_of(track: &Track) -> Option<&String> {
    track.artist_list.first()?.cutout.as_ref()
}

/// Убрать с экрана то, что загрузили про прошлый трек.
pub(super) fn clear_details(now: &Now, keep_cutout: bool) {
    now.set_lyrics(ModelRc::default());
    now.set_lyric(-1);
    now.set_artist_cards(ModelRc::default());
    now.set_similar(ModelRc::default());
    for pic in [Pic::Cover, Pic::CoverBig, Pic::Avatar] {
        set_pic(now, pic, Image::default());
    }
    if !keep_cutout {
        set_pic(now, Pic::Cutout, Image::default());
    }
}

/// Плеер открыт: нужны и картинки, которых без него не видно.
pub fn player_opened(ui: &App) {
    with(|s| s.load_photos(ui));
}

/// Вернулась сеть: догрузить то, чего не хватает у этого трека.
pub fn online() {
    with(|s| {
        if let Some(ui) = s.ui.upgrade() {
            if let Some(t) = s.track.clone() {
                let now = ui.global::<Now>();
                if now.get_cover().size().width == 0 {
                    s.track_image(&ui, &t, t.cover.as_ref(), 96.0, Pic::Cover);
                }
                if !s.details.running() {
                    let first = t.artist_list.first();
                    if now.get_cover_big().size().width == 0 {
                        s.track_image(&ui, &t, t.cover.as_ref(), 355.0, Pic::CoverBig);
                    }
                    if now.get_avatar().size().width == 0 {
                        s.track_image(&ui, &t, first.and_then(|a| a.cover.as_ref()), 52.0, Pic::Avatar);
                    }
                    if now.get_cutout().size().width == 0 {
                        s.track_image(&ui, &t, cutout_of(&t), 355.0, Pic::Cutout);
                    }
                }
            }
            if s.covers_for > 0 {
                let count = s.covers_for;
                s.load_playlist_covers(&ui, count);
            }
        }
        if s.details_failed {
            s.load_details();
        }
        if s.playlists_failed {
            account::load_playlists(s);
        }
    });
}

impl State {
    /// Подробности о треке `id` не пришли. Пустой экран текста открывать незачем, а готовый текст остаётся.
    pub(super) fn details_missing(&mut self, id: &str, what: &str) {
        if self.track.as_ref().is_none_or(|t| t.id != id) {
            return;
        }
        self.details_failed = true;
        let Some(ui) = self.ui.upgrade() else { return };
        let now = ui.global::<Now>();
        if what == LYRICS && now.get_lyrics().row_count() == 0 {
            now.set_has_lyrics(false);
        }
    }

    /// Картинка трека `t` со стороной `dp`; к другому треку она уже не попадёт.
    fn track_image(&self, ui: &App, t: &Track, uri: Option<&String>, dp: f32, pic: Pic) {
        let Some(uri) = uri else { return };
        let size = (dp * ui.window().scale_factor()).round() as u32;
        let (weak, id) = (self.ui.clone(), t.id.clone());
        let (url, images) = (api::pic(uri, size), self.images.clone());
        self.images.get_track(&url.clone(), size, move |img| {
            let Some(ui) = weak.upgrade().filter(|_| PLAYING.with(|p| *p.borrow() == id)) else { return };
            if let Pic::Cutout = pic {
                fade_later(id, img);
                // На экране будет растаявшая книзу копия, исходное фото больше не нужно.
                return images.drop_cached(&url, size);
            }
            set_pic(&ui.global::<Now>(), pic, img.clone());
        });
    }

    /// Большие картинки, текст песни, исполнители и похожие треки.
    fn load_details(&mut self) {
        self.details.stop();
        self.details_failed = false;
        let Some((ui, t)) = self.ui.upgrade().zip(self.track.clone()) else { return };
        let session = Session::now();
        let first = t.artist_list.first();
        self.track_image(&ui, &t, t.cover.as_ref(), 355.0, Pic::CoverBig);
        self.track_image(&ui, &t, first.and_then(|a| a.cover.as_ref()), 52.0, Pic::Avatar);
        if ui.global::<Now>().get_cutout().size().width == 0 {
            self.track_image(&ui, &t, cutout_of(&t), 355.0, Pic::Cutout);
        }

        if t.lyrics {
            let (api, id) = (self.api.clone(), t.id.clone());
            std::thread::spawn(move || {
                let res = api.lyrics(&id);
                deliver(session, id, res, LYRICS, |s, ui, l| {
                    let lines: Vec<slint::SharedString> = if l.synced.is_empty() {
                        l.text.iter().map(|x| x.as_str().into()).collect()
                    } else {
                        l.synced.iter().map(|x| x.text.as_str().into()).collect()
                    };
                    s.synced = l.synced;
                    let now = ui.global::<Now>();
                    now.set_has_lyrics(!lines.is_empty());
                    now.set_lyrics(ModelRc::new(VecModel::from(lines)));
                    // На паузе опроса плеера нет, а поющуюся строку показать надо.
                    let weak = s.ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.invoke_refresh();
                        }
                    });
                });
            });
        }

        let artists: Vec<String> = t.artist_list.iter().map(|a| a.id.clone()).filter(|id| !id.is_empty()).take(4).collect();
        if !artists.is_empty() {
            let (api, id) = (self.api.clone(), t.id.clone());
            std::thread::spawn(move || {
                let found = std::thread::scope(|sc| {
                    let asked: Vec<_> = artists.iter().map(|a| sc.spawn(|| api.artist_brief(a).ok())).collect();
                    asked.into_iter().filter_map(|a| a.join().ok().flatten()).collect::<Vec<_>>()
                });
                let res = if found.is_empty() { Err("не загрузились".into()) } else { Ok(found) };
                deliver(session, id, res, "исполнители трека", |s, ui, list| s.set_artists(ui, list));
            });
        }

        let (api, id) = (self.api.clone(), t.id);
        std::thread::spawn(move || {
            let res = api.similar_tracks(&id);
            deliver(session, id, res, "похожие треки", |s, ui, list| s.set_similar(ui, list));
        });
    }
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

/// Фото исполнителя тает книзу, к плашке трека, как у оригинала. Считаем в фоне: в нём миллион пикселей.
fn fade_later(id: String, img: &Image) {
    let Some((ready, make)) = covers::take_ready(img) else { return };
    let session = Session::now();
    std::thread::spawn(move || {
        let Some(mut photo) = ready.or_else(|| make()) else { return };
        fade_bottom(&mut photo);
        let fade = move || {
            let mut photo = make()?;
            fade_bottom(&mut photo);
            Some(photo)
        };
        deliver(session, id, Ok((photo, fade)), "фото исполнителя", |_, ui, (photo, fade)| {
            set_pic(&ui.global::<Now>(), Pic::Cutout, covers::picture(photo, fade));
        });
    });
}

fn fade_bottom(photo: &mut SharedPixelBuffer<Rgba8Pixel>) {
    let (w, h) = (photo.width() as usize, photo.height() as usize);
    let pixels = photo.make_mut_slice();
    for y in h * 6 / 10..h {
        let k = ((0.92 - y as f32 / h as f32) / 0.32).clamp(0.0, 1.0);
        let k = k * k * (3.0 - 2.0 * k);
        for p in &mut pixels[y * w..(y + 1) * w] {
            p.a = (p.a as f32 * k) as u8;
        }
    }
}
