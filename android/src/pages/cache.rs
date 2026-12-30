//! Недавние страницы в памяти: возврат на них не ждёт сеть.

use super::*;

/// Плейлисты бывают на тысячи треков: старые страницы забываем, на диске они остаются.
const PAGES: usize = 24;
/// Столько страница считается свежей, если слушатель не может поменять её сам.
const FRESH: Duration = Duration::from_secs(5 * 60);

struct Kept {
    key: Key,
    data: Rc<PageData>,
    /// Когда пришла из сети; у страницы с диска неизвестно.
    at: Option<Instant>,
    /// Когда страницу запросили или поменяли: опоздавший ответ не затрёт более новое.
    rev: u64,
}

/// Последняя открытая лежит в конце.
#[derive(Default)]
pub(super) struct Cache {
    pages: Vec<Kept>,
    /// Последние правки страниц, которых здесь ещё нет: ответы на прежние запросы о них не знают.
    ahead: HashMap<Key, u64>,
}

impl Cache {
    pub(super) fn get(&mut self, key: &Key) -> Option<Rc<PageData>> {
        let kept = self.pages.remove(self.pages.iter().position(|k| k.key == *key)?);
        let data = kept.data.clone();
        self.pages.push(kept);
        Some(data)
    }

    pub(super) fn insert(&mut self, key: Key, data: Rc<PageData>, rev: u64) {
        let is_late = self.ahead.get(&key).is_some_and(|&edited| edited > rev);
        if is_late || self.pages.iter().any(|k| k.key == key && (k.rev > rev || data.unsure)) {
            return;
        }
        let at = (!data.unsure).then(Instant::now);
        self.put(Kept { key, data, at, rev });
    }

    fn put(&mut self, page: Kept) {
        // Дальше опоздавших отсеивает номер самой страницы.
        self.ahead.remove(&page.key);
        self.pages.retain(|k| k.key != page.key);
        if self.pages.len() >= PAGES {
            self.pages.remove(0);
        }
        self.pages.push(page);
    }

    /// Слушатель что-то выбрал на странице: содержимое то же, свежее оно не стало.
    pub(super) fn update(&mut self, key: Key, data: Rc<PageData>, rev: u64) {
        let at = self.pages.iter().find(|k| k.key == key).and_then(|k| k.at);
        self.put(Kept { key, data, at, rev });
    }

    /// Правка страницы, которой здесь ещё нет.
    pub(super) fn edited_ahead(&mut self, key: Key, rev: u64) {
        let edited = self.ahead.entry(key).or_default();
        *edited = rev.max(*edited);
    }

    pub(super) fn contains(&self, key: &Key) -> bool {
        self.pages.iter().any(|k| k.key == *key)
    }

    pub(super) fn is_fresh(&self, key: &Key) -> bool {
        !key.is_edited_here() && self.pages.iter().any(|k| k.key == *key && k.at.is_some_and(|at| at.elapsed() < FRESH))
    }

    /// Оставить не больше `keep` последних страниц.
    pub(super) fn trim(&mut self, keep: usize) {
        if self.pages.len() > keep {
            let drop_count = self.pages.len() - keep;
            self.pages.drain(..drop_count);
            self.pages.shrink_to_fit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(liked: bool, unsure: bool) -> Rc<PageData> {
        Rc::new(PageData { unsure, ..PageData::new("Альбом", vec![Block { liked, text: "1".into(), ..Block::new(ALBUM_HEAD, "Альбом") }]) })
    }

    #[test]
    fn page_without_likes_is_asked_again() {
        let (mut cache, key) = (Cache::default(), Key::Album("1".into()));
        cache.insert(key.clone(), page(false, true), 1);
        assert!(cache.contains(&key) && !cache.is_fresh(&key));
        cache.insert(key.clone(), page(true, false), 2);
        assert!(cache.is_fresh(&key));
        cache.insert(key.clone(), page(false, true), 3);
        assert!(cache.get(&key).unwrap().head[0].liked, "неполная страница затёрла полную");
    }

    #[test]
    fn late_answer_does_not_undo_a_like() {
        let (mut cache, key) = (Cache::default(), Key::Album("1".into()));
        cache.update(key.clone(), page(true, false), 5);
        cache.insert(key.clone(), page(false, false), 3);
        assert!(cache.get(&key).unwrap().head[0].liked && !cache.is_fresh(&key));
    }

    #[test]
    fn a_like_on_a_page_still_on_its_way_is_not_undone_by_it() {
        let (mut cache, key) = (Cache::default(), Key::Album("1".into()));
        cache.edited_ahead(key.clone(), 5);
        cache.insert(key.clone(), page(false, false), 3);
        assert!(!cache.contains(&key), "страницу спросят заново");
        cache.insert(key.clone(), page(true, false), 6);
        assert!(cache.is_fresh(&key));
    }

    #[test]
    fn likes_on_two_pages_on_their_way_are_both_kept() {
        let mut cache = Cache::default();
        let [first, second] = ["1", "2"].map(|id| Key::Album(id.into()));
        cache.edited_ahead(first.clone(), 5);
        cache.edited_ahead(second.clone(), 7);
        cache.insert(first.clone(), page(false, false), 3);
        cache.insert(second.clone(), page(false, false), 6);
        assert!(!cache.contains(&first) && !cache.contains(&second), "страницы спросят заново");
        cache.insert(first.clone(), page(true, false), 8);
        assert!(cache.is_fresh(&first) && cache.ahead.len() == 1);
    }

    #[test]
    fn trim_keeps_most_recent_pages_and_ahead_marker() {
        let mut cache = Cache::default();
        let keys: Vec<_> = (0..6).map(|i| Key::Album(i.to_string())).collect();
        for (i, key) in keys.iter().enumerate() {
            cache.insert(key.clone(), page(false, false), i as u64 + 1);
        }
        // Доступ к старой странице поднимает её в конец очереди.
        assert!(cache.get(&keys[0]).is_some());
        cache.trim(2);
        assert!(cache.contains(&keys[0]) && cache.contains(&keys[5]));
        assert!(!cache.contains(&keys[1]) && !cache.contains(&keys[4]));

        cache.edited_ahead(keys[2].clone(), 10);
        cache.trim(0);
        assert!(!cache.contains(&keys[0]) && !cache.contains(&keys[5]));
        cache.insert(keys[2].clone(), page(false, false), 9);
        assert!(!cache.contains(&keys[2]));
    }
}
