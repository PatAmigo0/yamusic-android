//! Модели Slint для плеера.

use super::*;

impl State {
    pub(super) fn set_artists(&mut self, ui: &App, list: Vec<(api::Artist, Option<u64>)>) {
        let cards: Vec<ArtistCard> = list
            .iter()
            .map(|(a, listeners)| ArtistCard {
                name: a.name.clone().into(),
                listeners: listeners.map(|n| tr!("{count} за месяц", count = fmt::group_digits(n))).unwrap_or_default().into(),
                photo: Image::default(),
                color: crate::look::under_white(a.color.unwrap_or([0x3a; 3])),
                liked: self.liked_artists.contains(&a.id),
            })
            .collect();
        self.artists = list.iter().map(|(a, _)| a.id.clone()).collect();
        let model = Rc::new(VecModel::from(cards));
        ui.global::<Now>().set_artist_cards(ModelRc::from(model.clone()));
        self.photos_wait = Some((model, list.into_iter().map(|(a, _)| a.cover).collect()));
        if ui.get_player_open() {
            self.load_photos(ui);
        }
    }

    /// Фото во весь экран видно только в плеере: до него они бы зря занимали память.
    pub(super) fn load_photos(&mut self, ui: &App) {
        let Some((model, photos)) = self.photos_wait.take() else { return };
        let px = (355.0 * ui.window().scale_factor()).round() as u32;
        for (i, photo) in photos.iter().enumerate() {
            self.row_image(&model, i, photo.as_ref(), px, |c: &mut ArtistCard, img| c.photo = img);
        }
    }

    pub(super) fn set_similar(&mut self, ui: &App, mut list: Vec<Track>) {
        list.truncate(3);
        let model = Rc::new(VecModel::from(list.iter().map(track_row).collect::<Vec<_>>()));
        let px = (52.0 * ui.window().scale_factor()).round() as u32;
        for (i, t) in list.iter().enumerate() {
            self.row_image(&model, i, t.cover.as_ref(), px, |r: &mut Row, img| r.cover = img);
        }
        ui.global::<Now>().set_similar(ModelRc::from(model));
        self.similar = list;
    }

    pub(super) fn set_playlists(&mut self, list: Vec<Playlist>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let rows: Vec<Row> = list
            .iter()
            .map(|p| Row { title: p.title.clone().into(), subtitle: fmt::tracks_word(p.track_count).into(), cover: Image::default(), explicit: false })
            .collect();
        let model = Rc::new(VecModel::from(rows));
        ui.global::<Now>().set_playlists(ModelRc::from(model.clone()));
        self.playlists = list;
        self.playlist_rows = model;
        // В плеере видны первые три, остальные покажет шторка «Добавить в плейлист».
        let shown = if self.all_covers { usize::MAX } else { PLAYER_PLAYLISTS };
        self.covers_for = 0;
        self.load_playlist_covers(&ui, shown);
    }

    pub(super) fn load_playlist_covers(&mut self, ui: &App, count: usize) {
        let px = (80.0 * ui.window().scale_factor()).round() as u32;
        let count = count.min(self.playlists.len());
        for i in 0..count {
            if self.playlist_rows.row_data(i).is_some_and(|r| r.cover.size().width == 0) {
                self.persistent_row_image(&self.playlist_rows, i, self.playlists[i].covers.first(), px, |r: &mut Row, img| r.cover = img);
            }
        }
        self.covers_for = self.covers_for.max(count);
    }

    pub(super) fn set_devices(&mut self, ui: &App, list: Vec<api::ynison::Device>) {
        let rows: Vec<DeviceRow> = list
            .iter()
            .map(|d| DeviceRow { title: d.title.clone().into(), subtitle: d.kind.clone().into(), active: d.active })
            .collect();
        let now = ui.global::<Now>();
        now.set_remote_device_active(list.iter().any(|d| d.active));
        now.set_devices(ModelRc::new(VecModel::from(rows)));
        self.devices = list;
    }

    pub(super) fn row_image<T: Clone + 'static>(&self, model: &Rc<VecModel<T>>, i: usize, uri: Option<&String>, px: u32, set: fn(&mut T, Image)) {
        let Some(uri) = uri else { return };
        let m = model.clone();
        self.images.get_track(&api::pic(uri, px), px, move |img| {
            if let Some(mut row) = m.row_data(i) {
                set(&mut row, img.clone());
                m.set_row_data(i, row);
            }
        });
    }

    /// Постоянные обложки (список плейлистов): не отменяются при переключении трека.
    fn persistent_row_image<T: Clone + 'static>(&self, model: &Rc<VecModel<T>>, i: usize, uri: Option<&String>, px: u32, set: fn(&mut T, Image)) {
        let Some(uri) = uri else { return };
        let m = model.clone();
        self.images.get(&api::pic(uri, px), px, move |img| {
            if let Some(mut row) = m.row_data(i) {
                set(&mut row, img.clone());
                m.set_row_data(i, row);
            }
        });
    }
}
