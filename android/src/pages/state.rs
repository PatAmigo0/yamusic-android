//! Стек открытых страниц: показать сохранённое, дождаться свежего, вернуться назад.

use super::*;

pub(super) struct Entry {
    pub(super) id: u64,
    pub(super) key: Key,
    pub(super) data: Option<Rc<PageData>>,
    /// В `data` только шапка из нажатой карточки: сама страница ещё едет.
    pub(super) is_preview: bool,
    /// Первые блоки уже из сети. Страница с прошлого раза ждёт в `saved` на случай, если остальные не придут.
    pub(super) is_live: bool,
    pub(super) saved: Option<PageData>,
    pub(super) error: String,
    /// На экране старое, а обновление не удалось: повторить, когда вернётся сеть.
    pub(super) outdated: bool,
    pub(super) scroll: f32,
    /// Что набрано, если это поиск: таких страниц в стеке бывает несколько.
    pub(super) query: SharedString,
    /// На какой запрос отвечает то, что на экране.
    pub(super) found: String,
    /// Лайк, поставленный на этой странице: ответ, запрошенный до него, его не отменяет.
    pub(super) liked: Option<bool>,
    /// Последняя правка страницы, в тех же номерах, что `id`.
    pub(super) edited: u64,
    pub(super) blocks: Rc<VecModel<PBlock>>,
    pub(super) parts: Vec<Part>,
    /// Нажатие «Слушать»/«Скачать» на превью-шапке, пока треки ещё не приехали.
    pub(super) pending_action: Option<(usize, i32)>,
}

pub(super) struct St {
    pub(super) ui: slint::Weak<App>,
    pub(super) api: Arc<Api>,
    pub(super) player: Player,
    pub(super) stack: Vec<Entry>,
    pub(super) tab: i32,
    pub(super) serial: u64,
    /// Номер входа в аккаунт: ответы для прежнего аккаунта отбрасываются.
    pub(super) session: u64,
    pub(super) cache: Cache,
    /// Страницы с прошлого раза, прочитанные с диска заранее.
    pub(super) saved: HashMap<Key, PageData>,
    pub(super) search_timer: slint::Timer,
    /// Номер запроса поиска: устаревшие ответы не показываются.
    pub(super) search_seq: u64,
    pub(super) menu_track: Option<Track>,
    /// Трек и источник, для которых уже решено, играет ли открытая страница.
    pub(super) heard: (String, Source),
    /// Лайки альбомов и плейлистов, на которые сервер ещё не ответил.
    pub(super) likes: Edits<Key, bool>,
    /// Страница, которую попросили, пока палец ещё на карточке.
    pub(super) ahead: Option<Ahead>,
}

/// Запрос страницы, которую вот-вот откроют.
pub(super) struct Ahead {
    key: Key,
    /// Станет номером записи в стеке.
    id: u64,
    at: Instant,
}

/// К этому времени волна и колесо уже на экране.
const WARM_DELAY: Duration = Duration::from_millis(900);

/// Дольше этого палец на карточке не держат: страница могла устареть.
const AHEAD: Duration = Duration::from_secs(10);

thread_local! {
    pub(super) static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

pub(super) fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.borrow_mut().as_mut().map(f))
}

/// То же, если с тех пор не вошли в другой аккаунт. Для ответов из фоновых потоков.
pub(super) fn with_session(session: u64, f: impl FnOnce(&mut St)) {
    with(|s| {
        if s.session == session {
            f(s);
        }
    });
}

/// Прочитать с диска вкладки, которые откроют первыми.
pub(super) fn preload(api: &Api, session: u64) {
    let api = api.replaying();
    std::thread::spawn(move || {
        for key in [Key::Collection, Key::Home] {
            let Ok(saved) = fetch(&api, "", &key, &|_| {}) else { continue };
            let _ = slint::invoke_from_event_loop(move || {
                with_session(session, |s| {
                    if !s.cache.contains(&key) {
                        s.saved.insert(key.clone(), saved);
                        s.warm_later(key);
                    }
                });
            });
        }
    });
}

/// Id аккаунта при первом входе приходит чуть позже окна.
pub(super) fn wait_uid(player: &Player) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let uid = player.uid();
        if !uid.is_empty() || std::time::Instant::now() >= deadline {
            return uid;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Нажатие, которое ждало треки страницы `id`. Пока до него дошла очередь, могли уйти назад: блок с
/// тем же номером на другой странице включил бы чужую музыку.
fn act_later(id: u64, pending: Option<(usize, i32)>) {
    let Some((block, button)) = pending else { return };
    let _ = slint::invoke_from_event_loop(move || {
        if with(|s| s.top().is_some_and(|e| e.id == id)) == Some(true) {
            action(block, button);
        }
    });
}

impl St {
    /// Картинки вкладки готовятся после первого кадра: запуск они не задерживают.
    fn warm_later(&self, key: Key) {
        let session = self.session;
        slint::Timer::single_shot(WARM_DELAY, move || {
            with_session(session, |s| {
                if let Some((ui, saved)) = s.ui.upgrade().zip(s.saved.get(&key)) {
                    parts::warm(saved, ui.window().scale_factor());
                }
            });
        });
    }

    /// Экраны профиля лежат поверх страниц: новая страница осталась бы под ними.
    pub(super) fn leave_profile(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<crate::Prof>().set_screen(0);
        }
    }

    pub(super) fn open(&mut self, key: Key) {
        self.open_from(key, None);
    }

    /// `card`: карточка, по которой открыли. Её название и обложка видны, пока страница едет.
    pub(super) fn open_from(&mut self, key: Key, card: Option<&LCard>) {
        // Двойной тап по карточке или подсказка поиска: эта страница уже открыта.
        if self.top().is_some_and(|e| e.key == key) {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        if let Some(top) = self.stack.last_mut() {
            top.scroll = ui.global::<Pages>().get_scroll();
            top.query = ui.global::<Pages>().get_query();
            // Модели и картинки закрытой страницы соберутся заново при возврате.
            top.blocks = Rc::new(VecModel::default());
            top.parts.clear();
        }
        self.search_timer.stop();
        IMAGES.with(|images| images.cancel_pending());
        if key == Key::Search {
            ui.global::<Pages>().set_query("".into());
            // Ответ на запрос с прошлого раза сюда уже не относится.
            self.search_seq += 1;
        }
        let is_fresh = self.cache.is_fresh(&key);
        let asked = self.ahead.take().filter(|a| a.key == key && a.at.elapsed() < AHEAD).map(|a| a.id);
        let id = asked.unwrap_or_else(|| {
            self.serial += 1;
            self.serial
        });
        let shown = self.cache.get(&key).or_else(|| self.saved.remove(&key).map(Rc::new));
        let is_shown = shown.is_some();
        let preview = card.filter(|_| !is_shown).and_then(|card| preview(&key, card)).map(Rc::new);
        let is_preview = preview.is_some();
        self.stack.push(Entry { id, key: key.clone(), data: shown.or(preview), is_preview, is_live: false, saved: None, error: String::new(), outdated: false, scroll: 0.0, query: SharedString::default(), found: String::new(), liked: self.likes.shown(&key), edited: id, blocks: Rc::new(VecModel::default()), parts: Vec::new(), pending_action: None });
        self.show();
        if !is_shown {
            self.request_saved(id, key.clone());
        }
        if !is_fresh && asked.is_none() {
            self.request(id, key, is_shown);
        }
    }

    /// Попросить страницу, которую сейчас откроют.
    pub(super) fn ask_ahead(&mut self, key: Key) {
        let is_known = self.cache.is_fresh(&key) || self.top().is_some_and(|e| e.key == key);
        if is_known || self.ahead.as_ref().is_some_and(|a| a.key == key && a.at.elapsed() < AHEAD) {
            return;
        }
        self.serial += 1;
        let id = self.serial;
        self.ahead = Some(Ahead { key: key.clone(), id, at: Instant::now() });
        self.request(id, key, true);
    }

    /// Страница с прошлого раза. Читается рядом с запросом, а не перед ним: свежая диск не ждёт.
    pub(super) fn request_saved(&self, id: u64, key: Key) {
        if !key.is_kept() {
            return;
        }
        let (api, uid, session) = (self.api.replaying(), now::uid(), self.session);
        std::thread::spawn(move || {
            if let Ok(saved) = fetch(&api, &uid, &key, &|_| {}) {
                let _ = slint::invoke_from_event_loop(move || with_session(session, |s| s.show_saved(id, saved)));
            }
        });
    }

    /// Запросить страницу для записи `id`; `is_shown`: на экране уже вся она, хоть и прежняя.
    pub(super) fn request(&self, id: u64, key: Key, is_shown: bool) {
        let (api, player, mut uid, session) = (self.api.clone(), self.player.clone(), now::uid(), self.session);
        // До потока: ответ на запрос, отправленный до выхода из аккаунта, на диск не попадёт.
        let network = if key.is_kept() { api.recording() } else { Api::clone(&api) };
        std::thread::spawn(move || {
            if uid.is_empty() && key.needs_uid() {
                uid = wait_uid(&player);
            }
            let show_part = |part| {
                if !is_shown {
                    let _ = slint::invoke_from_event_loop(move || with_session(session, |s| s.show_part(id, part)));
                }
            };
            let res = fetch(&network, &uid, &key, &show_part);
            let _ = slint::invoke_from_event_loop(move || with_session(session, |s| s.loaded(id, key, res)));
        });
    }

    /// Начало страницы: остальные её блоки ещё едут. Целой она станет в `loaded`.
    fn show_part(&mut self, id: u64, part: PageData) {
        let is_top = self.stack.last().is_some_and(|e| e.id == id);
        let query = self.ui.upgrade().map(|ui| ui.global::<Pages>().get_query()).unwrap_or_default();
        let Some(e) = self.stack.iter_mut().find(|e| e.id == id && (e.data.is_none() || e.is_preview)) else { return };
        // Уже ищут: на экране найденное, а не подсказки.
        if e.key == Key::Search && !query.trim().is_empty() {
            return;
        }
        let mut part = part;
        if let Some(old) = &e.data {
            part.keep_choices(old);
        }
        (e.is_preview, e.is_live) = (true, true);
        let old = e.data.replace(Rc::new(part));
        match old {
            _ if !is_top => {}
            Some(old) => self.refresh(&old),
            None => self.show(),
        }
    }

    /// Страница с прошлого раза, пока свежая ещё едет. В `cache` не кладётся: она не свежая.
    pub(super) fn show_saved(&mut self, id: u64, mut saved: PageData) {
        let Some(e) = self.stack.iter_mut().find(|e| {
            e.id == id && (e.data.is_none() || e.is_preview || (e.outdated && !saved.unsure))
        }) else { return };
        if e.is_live {
            e.saved = Some(saved);
            return;
        }
        if let Some(old) = &e.data {
            saved.keep_choices(old);
        }
        // Свежая уже не пришла или оказалась неполной: иначе здесь была бы она.
        e.is_preview = false;
        // Запрос уже не удался или был неполным: обновить, когда вернётся сеть.
        e.outdated = e.outdated || !e.error.is_empty();
        e.error.clear();
        let has_tracks = !saved.tracks().is_empty();
        let pending = has_tracks.then(|| e.pending_action.take()).flatten();
        let mut saved = Rc::new(saved);
        saved.mark_liked(e.liked);
        saved.mark_artist();
        let old = e.data.replace(saved);
        let is_top = self.stack.last().is_some_and(|e| e.id == id);
        if is_top {
            match old {
                Some(old) => self.refresh(&old),
                None => self.show(),
            }
            act_later(id, pending);
        }
    }

    pub(super) fn loaded(&mut self, id: u64, key: Key, res: Result<PageData, String>) {
        // Обновление не должно сбивать место и вкладку на странице, которую уже читают.
        let scroll = self.ui.upgrade().map(|ui| ui.global::<Pages>().get_scroll());
        let is_top = self.stack.last().is_some_and(|e| e.id == id);
        let Some(e) = self.stack.iter_mut().find(|e| e.id == id) else {
            // Палец с карточки убрали или ответ опередил нажатие. Отказ запоминать незачем: спросим снова.
            self.ahead.take_if(|a| a.id == id);
            if let Ok(d) = res {
                self.cache.insert(key, Rc::new(d), id);
            }
            return;
        };
        // Пока ехали подсказки, начали набирать: на экране уже найденное.
        let query = if is_top { self.ui.upgrade().map(|ui| ui.global::<Pages>().get_query()).unwrap_or_default() } else { e.query.clone() };
        let is_searching = key == Key::Search && !query.trim().is_empty();
        if is_searching {
            if let Ok(d) = res {
                self.cache.insert(key, Rc::new(d), id);
            }
            return;
        }
        e.is_live = false;
        if let Some(mut saved) = e.saved.take().filter(|_| res.as_ref().map_or(true, |d| d.unsure)) {
            // Целая страница с прошлого раза лучше, чем начало свежей.
            if let Some(old) = &e.data {
                saved.keep_choices(old);
            }
            (e.is_preview, e.outdated) = (false, true);
            let mut saved = Rc::new(saved);
            saved.mark_liked(e.liked);
            saved.mark_artist();
            let old = e.data.replace(saved);
            if let Some(old) = old.filter(|_| is_top) {
                self.refresh(&old);
            }
            return;
        }
        match res {
            Ok(d) if d.unsure && e.data.is_some() && !e.is_preview => {
                e.outdated = true;
                return;
            }
            Ok(mut d) => {
                if let Some(old) = &e.data {
                    d.keep_choices(old);
                    if let Some(scroll) = scroll.filter(|_| is_top) {
                        e.scroll = scroll;
                    }
                }
                let mut d = Rc::new(d);
                d.mark_liked(e.liked);
                d.mark_artist();
                self.cache.insert(key, d.clone(), id.max(e.edited));
                e.error.clear();
                e.is_preview = false;
                e.outdated = d.unsure;
                let pending = (!d.tracks().is_empty()).then(|| e.pending_action.take()).flatten();
                if e.data.as_ref() == Some(&d) {
                    if is_top {
                        self.reload_images();
                        act_later(id, pending);
                    }
                    return;
                }
                let old = e.data.replace(d);
                if let Some(old) = old.filter(|_| is_top) {
                    self.refresh(&old);
                    act_later(id, pending);
                    return;
                }
                if is_top {
                    self.show();
                    act_later(id, pending);
                }
                return;
            }
            Err(err) => {
                log(format!("страница {key:?}: {err}"));
                e.pending_action = None;
                if e.data.is_some() && !e.is_preview {
                    e.outdated = true;
                    return;
                }
                (e.data, e.is_preview) = (None, false);
                e.error = tr!("Не удалось загрузить: {why}", why = api::for_screen(&err));
            }
        }
        if is_top {
            self.show();
        }
    }

    /// Свежая страница поверх прежней `old`: меняются только блоки, которые стали другими.
    fn refresh(&mut self, old: &PageData) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (icons, scale) = (ui.global::<Icons>(), ui.window().scale_factor());
        let Some(e) = self.stack.last_mut() else { return };
        let Some(data) = e.data.clone() else { return };
        let (before, after) = (old.visible(), data.visible());
        let was = std::mem::take(&mut e.parts);
        e.parts = after.iter().enumerate().flat_map(|(i, b)| parts_of(i, b)).collect();
        for (i, p) in e.parts.iter_mut().enumerate() {
            let block = after[p.block];
            let Some((was, old_block)) = was.get(i).and_then(|w| Some((w, *before.get(w.block)?))) else {
                e.blocks.push(pblock(block, p.rows.clone(), Some(&icons)));
                continue;
            };
            p.loaded = was.loaded;
            if was.rows != p.rows || !is_same_part(old_block, block, &p.rows) {
                let mut fresh = pblock(block, p.rows.clone(), Some(&icons));
                if let Some(shown) = e.blocks.row_data(i) {
                    keep_images((old_block, &was.rows, &shown), (block, &p.rows, &mut fresh));
                }
                e.blocks.set_row_data(i, fresh);
            }
        }
        // Обложки могли не прийти, пока не было сети. Последними просим верхние: они придут первыми.
        for (i, p) in e.parts.iter().enumerate().rev().filter(|(_, p)| p.loaded) {
            load_block_images(&e.blocks, i, after[p.block], p.rows.clone(), scale);
        }
        while e.blocks.row_count() > e.parts.len() {
            e.blocks.remove(e.blocks.row_count() - 1);
        }
        self.set_page(&ui);
        self.sync_here(&self.player.state());
    }

    /// Шапка страницы и её блоки. Те же значения Slint заново не рисует.
    fn set_page(&self, ui: &App) {
        let Some(e) = self.stack.last() else { return };
        let d = e.data.as_ref();
        let empty_live_tab = e.is_live
            && d.is_some_and(|d| d.tabs.get(d.tab).is_some_and(|(_, bs)| bs.is_empty()));
        ui.global::<Pages>().set_page(PPage {
            title: d.map(|d| d.title.clone()).unwrap_or_else(|| title_of(&e.key)).into(),
            overlay: d.is_some_and(|d| d.overlay),
            search: matches!(e.key, Key::Search),
            has_search: d.is_some_and(|d| d.has_search),
            has_sort: d.is_some_and(|d| !d.playlists.is_empty()),
            root: self.stack.len() == 1 && self.tab != 0,
            loading: (e.data.is_none() || empty_live_tab) && e.error.is_empty(),
            error: e.error.clone().into(),
            blocks: ModelRc::from(e.blocks.clone()),
        });
    }

    /// Показать верх стека: собрать модели и докачать картинки.
    pub(super) fn show(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let pages = ui.global::<Pages>();
        let Some(e) = self.stack.last_mut() else { return hide(&ui) };
        if let Some(d) = e.data.as_mut() {
            d.mark_liked(e.liked);
            d.mark_artist();
        }
        let icons = ui.global::<Icons>();
        let visible = e.data.as_ref().map(|d| d.visible()).unwrap_or_default();
        e.parts = visible.iter().enumerate().flat_map(|(i, b)| parts_of(i, b)).collect();
        let blocks: Vec<PBlock> = e.parts.iter().map(|p| pblock(visible[p.block], p.rows.clone(), Some(&icons))).collect();
        e.blocks = Rc::new(VecModel::from(blocks));
        let scroll = e.scroll;
        self.set_page(&ui);
        pages.set_scroll(scroll);
        pages.set_shown(true);
        self.sync_here(&self.player.state());
    }

    /// Страница та же, но обложки могли не прийти, пока не было сети.
    pub(super) fn reload_images(&self) {
        let Some((ui, e)) = self.ui.upgrade().zip(self.stack.last()) else { return };
        let visible = e.data.as_ref().map(|d| d.visible()).unwrap_or_default();
        for (shown, p) in e.parts.iter().enumerate().rev().filter(|(_, p)| p.loaded) {
            if let Some(block) = visible.get(p.block) {
                load_block_images(&e.blocks, shown, block, p.rows.clone(), ui.window().scale_factor());
            }
        }
    }

    /// Играет ли открытая страница: на кнопке «Слушать» тогда пауза.
    pub(super) fn sync_here(&self, now: &Shared) {
        let Some(ui) = self.ui.upgrade() else { return };
        let here = self.top().and_then(|e| e.data.as_ref()).is_some_and(|d| d.is_playing(now, &self.list_source()));
        ui.global::<Pages>().set_here(here);
    }

    /// Вернулись на страницу поиска: в строке снова её запрос.
    pub(super) fn restore_query(&mut self) {
        self.search_timer.stop();
        self.search_seq += 1;
        let Some((ui, e)) = self.ui.upgrade().zip(self.stack.last()) else { return };
        if e.key != Key::Search {
            return;
        }
        ui.global::<Pages>().set_query(e.query.clone());
        let query = e.query.trim().to_string();
        // Ушли раньше, чем нашлось: на экране ответ на прежний запрос.
        if e.found != query && !query.is_empty() {
            let _ = slint::invoke_from_event_loop(move || search_edited(query, Duration::ZERO));
        }
    }

    pub(super) fn top(&self) -> Option<&Entry> {
        self.stack.last()
    }

    /// Блок страницы и сдвиг его треков для блока на экране.
    pub(super) fn part(&self, shown: usize) -> (usize, usize) {
        self.top().and_then(|e| e.parts.get(shown)).map_or((shown, 0), |p| (p.block, p.rows.start))
    }

    /// Картинки части грузятся, когда она впервые попала на экран.
    pub(super) fn load_part(&mut self, shown: usize) {
        let Some(ui) = self.ui.upgrade() else { return };
        let scale = ui.window().scale_factor();
        let icons = ui.global::<Icons>();
        let Some(e) = self.stack.last_mut() else { return };
        let Some(visible) = e.data.as_ref().map(|d| d.visible()) else { return };
        let Some(kind) = e.parts.get(shown).and_then(|p| visible.get(p.block)).map(|b| b.kind) else { return };
        // Дальние части отдают картинки и загрузят их снова, когда вернутся на экран.
        for (i, p) in e.parts.iter_mut().enumerate().filter(|(i, p)| p.loaded && i.abs_diff(shown) > keep_parts(kind)) {
            p.loaded = false;
            if let Some(block) = visible.get(p.block) {
                e.blocks.set_row_data(i, pblock(block, p.rows.clone(), Some(&icons)));
            }
        }
        let Some(p) = e.parts.get_mut(shown) else { return };
        let Some(block) = visible.get(p.block) else { return };
        p.loaded = true;
        load_block_images(&e.blocks, shown, block, p.rows.clone(), scale);
    }

    /// На открытой странице что-то поменяли: при возврате она должна быть такой же.
    pub(super) fn remember_top(&mut self) {
        self.serial += 1;
        let Some(e) = self.stack.last_mut() else { return };
        e.edited = self.serial;
        if let Some(data) = e.data.as_ref().filter(|_| !e.is_preview) {
            self.cache.update(e.key.clone(), data.clone(), self.serial);
        }
    }

    /// Показать лайк на странице, где бы она ни была открыта.
    pub(super) fn show_like(&mut self, key: &Key, block: usize, liked: bool) {
        let mark = |data: &mut Rc<PageData>| {
            if let Some(b) = Rc::make_mut(data).visible_mut(block) {
                b.liked = liked;
            }
        };
        self.serial += 1;
        let cached = self.cache.get(key);
        let mut updated_cached: Option<Rc<PageData>> = None;
        let mut shown: Option<Rc<PageData>> = None;
        for e in self.stack.iter_mut().filter(|e| e.key == *key) {
            (e.liked, e.edited) = (Some(liked), self.serial);
            if let Some(data) = e.data.as_mut() {
                if cached.as_ref().is_some_and(|c| Rc::ptr_eq(c, data)) {
                    if let Some(reused) = &updated_cached {
                        *data = reused.clone();
                    } else {
                        mark(data);
                        updated_cached = Some(data.clone());
                    }
                } else {
                    mark(data);
                }
                if !e.is_preview && shown.is_none() {
                    shown = Some(data.clone());
                }
            }
        }
        // Страницы с диска в памяти нет: без записи опоздавший ответ принёс бы туда старую отметку.
        if let Some(data) = updated_cached.or(shown) {
            self.cache.update(key.clone(), data, self.serial);
        } else if let Some(mut data) = cached {
            mark(&mut data);
            self.cache.update(key.clone(), data, self.serial);
        } else {
            self.cache.edited_ahead(key.clone(), self.serial);
        }
        if self.top().is_some_and(|e| e.key == *key) {
            self.rebuild_block(block, None);
        }
    }

    pub(super) fn block(&self, b: usize) -> Option<&Block> {
        self.top()?.data.as_ref()?.visible().get(b).copied()
    }

    pub(super) fn play(&self, tracks: Vec<Track>, start: usize, kind: ListKind, id: String, title: String) {
        if tracks.is_empty() {
            return;
        }
        // Список из одних треков 18+ плеер не возьмёт: «играть» досталось бы прежнему треку.
        let is_refused = !api::allow_explicit() && tracks.iter().all(|t| t.explicit);
        self.player.send(Cmd::PlayList { source: Source::List { kind, id, title }, tracks, start, after: After::Wave(Source::Wave) });
        // На паузе трек иначе только встаёт текущим и ждёт второго нажатия (#124).
        if !is_refused {
            self.player.send(Cmd::Resume);
        }
    }

    /// Источник для плеера по открытой странице.
    pub(super) fn list_source(&self) -> (ListKind, String, String) {
        let Some(e) = self.top() else { return (ListKind::Tracks, String::new(), String::new()) };
        let title = e.data.as_ref().map(|d| d.title.clone()).unwrap_or_default();
        match &e.key {
            Key::Album(id) => (ListKind::Album, id.clone(), title),
            Key::Playlist(u, k) => (ListKind::Playlist, format!("{u}:{k}"), title),
            Key::Artist(id) | Key::ArtistTracks(id) => (ListKind::Artist, id.clone(), title),
            Key::Likes => (ListKind::Likes, "likes".into(), tr!("Мне нравится").into()),
            _ => (ListKind::Tracks, String::new(), title),
        }
    }

    pub(super) fn rebuild_block(&mut self, b: usize, prev_block: Option<&Block>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let icons = ui.global::<Icons>();
        let scale = ui.window().scale_factor();
        let Some(e) = self.stack.last() else { return };
        let Some(block) = e.data.as_ref().and_then(|d| d.visible().get(b).copied()) else { return };
        let was = prev_block.unwrap_or(block);
        for (shown, p) in e.parts.iter().enumerate().filter(|(_, p)| p.block == b) {
            let mut next = pblock(block, p.rows.clone(), Some(&icons));
            if let Some(prev) = e.blocks.row_data(shown) {
                keep_images((was, &p.rows, &prev), (block, &p.rows, &mut next));
            }
            e.blocks.set_row_data(shown, next);
            if p.loaded {
                load_block_images(&e.blocks, shown, block, p.rows.clone(), scale);
            }
        }
    }
}

/// Убрать страницы с экрана. Последняя не держит в памяти обложки, которых уже не видно.
pub(super) fn hide(ui: &App) {
    let pages = ui.global::<Pages>();
    pages.set_shown(false);
    pages.set_page(PPage::default());
}
