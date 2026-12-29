//! Правки, которые видны сразу, а на сервер ещё едут. При отказе возвращается то, что сервер
//! подтвердил последним, и только если с тех пор не нажали снова.

use std::collections::HashMap;
use std::hash::Hash;

struct Edit<T> {
    /// Номер последнего запроса.
    latest: u64,
    saved: T,
    shown: T,
}

pub struct Edits<K, T> {
    count: u64,
    waiting: HashMap<K, Edit<T>>,
}

impl<K, T> Default for Edits<K, T> {
    fn default() -> Self {
        Self { count: 0, waiting: HashMap::new() }
    }
}

impl<K: Eq + Hash + Clone, T: Copy> Edits<K, T> {
    /// Было `before`, показываем `after`. Возвращает номер запроса для [`Edits::finish`].
    pub fn start(&mut self, id: &K, before: T, after: T) -> u64 {
        self.count += 1;
        let edit = self.waiting.entry(id.clone()).or_insert(Edit { latest: 0, saved: before, shown: after });
        (edit.latest, edit.shown) = (self.count, after);
        self.count
    }

    /// Сервер ответил на запрос `number`, который нёс `sent`. `Some`: показать надо вот это.
    pub fn finish(&mut self, id: &K, number: u64, sent: T, accepted: bool) -> Option<T> {
        let edit = self.waiting.get_mut(id)?;
        if accepted {
            edit.saved = sent;
        }
        if edit.latest != number {
            return None;
        }
        let edit = self.waiting.remove(id)?;
        (!accepted).then_some(edit.saved)
    }

    /// Ничего ещё не правили.
    pub fn untouched(&self) -> bool {
        self.count == 0
    }

    /// Что показано, пока ответа нет.
    pub fn shown(&self, id: &K) -> Option<T> {
        self.waiting.get(id).map(|e| e.shown)
    }

    /// Всё, что ещё едет.
    pub fn waiting(&self) -> impl Iterator<Item = (&K, T)> {
        self.waiting.iter().map(|(id, e)| (id, e.shown))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_edit_goes_back() {
        let mut edits = Edits::default();
        let like = edits.start(&"a", false, true);
        assert_eq!(edits.shown(&"a"), Some(true));
        assert_eq!(edits.finish(&"a", like, true, false), Some(false));
        assert_eq!(edits.shown(&"a"), None);
    }

    #[test]
    fn two_refused_edits_end_where_they_began() {
        let mut edits = Edits::default();
        let (like, unlike) = (edits.start(&"a", false, true), edits.start(&"a", true, false));
        assert_eq!(edits.finish(&"a", like, true, false), None);
        assert_eq!(edits.finish(&"a", unlike, false, false), Some(false));
    }

    #[test]
    fn accepted_edit_is_what_a_later_refusal_returns_to() {
        let mut edits = Edits::default();
        let (like, unlike) = (edits.start(&"a", false, true), edits.start(&"a", true, false));
        assert_eq!(edits.finish(&"a", like, true, true), None);
        assert_eq!(edits.finish(&"a", unlike, false, false), Some(true));
        assert_eq!(edits.finish(&"a", unlike, false, false), None, "второй ответ ничего не меняет");
    }
}
