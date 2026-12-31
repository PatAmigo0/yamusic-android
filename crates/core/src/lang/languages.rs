//! Какие языки есть. Новый язык: строка в [`LANGUAGES`] и его словарь в `lang/`.

use super::catalog::Catalog;
use std::sync::OnceLock;

pub struct Language {
    /// Он же уходит серверу в `Accept-Language`.
    pub code: &'static str,
    /// Как язык называет себя сам.
    pub name: &'static str,
    /// Как он называется по-русски.
    russian_name: &'static str,
    /// Которая из форм слова нужна числу.
    pub(super) form: fn(u64) -> usize,
    /// У русского словаря нет: на нём написан код.
    dictionary: Option<&'static str>,
    catalog: OnceLock<Catalog>,
}

impl Language {
    const fn new(code: &'static str, names: [&'static str; 2], form: fn(u64) -> usize, dictionary: Option<&'static str>) -> Self {
        let [name, russian_name] = names;
        Self { code, name, russian_name, form, dictionary, catalog: OnceLock::new() }
    }

    /// Название на языке приложения, если язык называет себя иначе.
    pub fn translated_name(&self) -> Option<&'static str> {
        Some(super::tr(self.russian_name)).filter(|name| *name != self.name)
    }

    pub(super) fn catalog(&self) -> Option<&Catalog> {
        self.dictionary.map(|text| self.catalog.get_or_init(|| Catalog::parse(text)))
    }
}

macro_rules! dictionary {
    ($code:literal) => {
        Some(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../lang/", $code, "/LC_MESSAGES/yamusic-android.po")))
    };
}

/// Первый язык: на нём написан код.
pub static LANGUAGES: [Language; 2] = [
    Language::new("ru", ["Русский", tr_later!("Русский")], russian_form, None),
    Language::new("en", ["English", tr_later!("Английский")], |n| usize::from(n != 1), dictionary!("en")),
];

pub(super) fn russian_form(n: u64) -> usize {
    match (n % 10, n % 100) {
        (1, tens) if tens != 11 => 0,
        (2..=4, tens) if !(12..=14).contains(&tens) => 1,
        _ => 2,
    }
}

#[test]
fn russian_words_follow_the_number() {
    let word = |n| ["трек", "трека", "треков"][russian_form(n)];
    assert_eq!([1, 21, 101].map(word), ["трек"; 3]);
    assert_eq!([2, 34, 104].map(word), ["трека"; 3]);
    assert_eq!([0, 5, 11, 12, 14, 111, 112].map(word), ["треков"; 7]);
}
