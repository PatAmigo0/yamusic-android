//! Недавние страницы в памяти: возврат на них не ждёт сеть.

use super::*;

/// Плейлисты бывают на тысячи треков: старые страницы забываем, на диске они остаются.
const PAGES: usize = 24;
/// Столько страница считается свежей, если слушатель не может поменять её сам.
const FRESH: Duration = Duration::from_secs(5 * 60);

struct Kept {
    key: Key,
    data: Rc<PageData>,
    at: Instant,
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

    pub(super) fn insert(&mut self, key: Key, data: Rc<PageData>) {
        self.0.retain(|k| k.key != key);
        if self.0.len() >= PAGES {
            self.0.remove(0);
        }
        self.0.push(Kept { key, data, at: Instant::now() });
    }

    /// Слушатель что-то выбрал на странице: содержимое то же, свежее оно не стало.
    pub(super) fn update(&mut self, key: &Key, data: Rc<PageData>) {
        if let Some(kept) = self.0.iter_mut().find(|k| k.key == *key) {
            kept.data = data;
        }
    }

    pub(super) fn contains(&self, key: &Key) -> bool {
        self.0.iter().any(|k| k.key == *key)
    }

    pub(super) fn is_fresh(&self, key: &Key) -> bool {
        !key.is_edited_here() && self.0.iter().any(|k| k.key == *key && k.at.elapsed() < FRESH)
    }
}
