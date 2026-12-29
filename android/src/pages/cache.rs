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
pub(super) struct Cache(Vec<Kept>);

impl Cache {
    pub(super) fn get(&mut self, key: &Key) -> Option<Rc<PageData>> {
        let kept = self.0.remove(self.0.iter().position(|k| k.key == *key)?);
        let data = kept.data.clone();
        self.0.push(kept);
        Some(data)
    }

    pub(super) fn insert(&mut self, key: Key, data: Rc<PageData>, rev: u64) {
        if self.0.iter().any(|k| k.key == key && (k.rev > rev || data.unsure)) {
            return;
        }
        let at = (!data.unsure).then(Instant::now);
        self.put(Kept { key, data, at, rev });
    }

    fn put(&mut self, page: Kept) {
        self.0.retain(|k| k.key != page.key);
        if self.0.len() >= PAGES {
            self.0.remove(0);
        }
        self.0.push(page);
    }

    /// Слушатель что-то выбрал на странице: содержимое то же, свежее оно не стало.
    pub(super) fn update(&mut self, key: Key, data: Rc<PageData>, rev: u64) {
        let at = self.0.iter().find(|k| k.key == key).and_then(|k| k.at);
        self.put(Kept { key, data, at, rev });
    }

    pub(super) fn contains(&self, key: &Key) -> bool {
        self.0.iter().any(|k| k.key == *key)
    }

    pub(super) fn is_fresh(&self, key: &Key) -> bool {
        !key.is_edited_here() && self.0.iter().any(|k| k.key == *key && k.at.is_some_and(|at| at.elapsed() < FRESH))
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
}
