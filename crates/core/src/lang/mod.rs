//! Язык приложения. Надписи в коде стоят по-русски и служат ключами словаря. Словарь у языка один:
//! отсюда его читают `tr!` и Java, а при сборке Slint, для `@tr` в разметке.
//!
//! Новый язык: файл `lang/<код>/LC_MESSAGES/yamusic-android.po` и строка в `languages.rs`.
//! Забытую надпись находит тест в `check.rs`.

/// Надпись на языке приложения: `tr!("Пауза")` или `tr!("Скачано {ok} из {total}", ok, total = n)`.
#[macro_export]
macro_rules! tr {
    ($text:literal) => {
        $crate::lang::tr($text)
    };
    ($text:literal, $($name:ident $(= $value:expr)?),+ $(,)?) => {
        $crate::lang::fill($crate::lang::tr($text), &[$((stringify!($name), &$crate::tr!(@value $name $(, $value)?) as &dyn ::std::fmt::Display)),+])
    };
    (@value $name:ident) => { $name };
    (@value $name:ident, $value:expr) => { $value };
}

/// Надпись, которую переведут позже, когда покажут: в таблице или в сохранённых настройках.
#[macro_export]
macro_rules! tr_later {
    ($text:literal) => {
        $text
    };
}

/// Слово в форме для числа: `plural!(n, "трек", "трека", "треков")`.
#[macro_export]
macro_rules! plural {
    ($n:expr, $one:literal, $few:literal, $many:literal) => {
        $crate::lang::plural($n, [$one, $few, $many])
    };
}

mod catalog;
#[cfg(test)]
mod check;
mod languages;

pub use languages::{Language, LANGUAGES};
use std::borrow::Cow;
use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Язык для телефона, где нет ни одного нашего.
const FALLBACK: usize = 1;

static CURRENT: AtomicUsize = AtomicUsize::new(0);

pub fn current() -> &'static Language {
    &LANGUAGES[CURRENT.load(Ordering::Relaxed)]
}

/// Номер языка, который выбран в настройках (`chosen`), а без выбора первого подходящего из `phone`:
/// это языки телефона по порядку, вида `en-US`.
pub fn pick(chosen: &str, phone: &str) -> usize {
    let find = |tag: &str| LANGUAGES.iter().position(|l| tag.split(['-', '_']).next() == Some(l.code));
    find(chosen).or_else(|| phone.split(',').find_map(|tag| find(tag.trim()))).unwrap_or(FALLBACK)
}

/// Дальше всё говорит на этом языке, и сервер тоже.
pub fn set(number: usize) {
    CURRENT.store(number.min(LANGUAGES.len() - 1), Ordering::Relaxed);
    crate::api::set_lang(current().code);
}

/// Надпись на языке приложения. Зови через `tr!`: так её видит проверка словаря.
pub fn tr(text: &'static str) -> &'static str {
    current().catalog().and_then(|c| c.get(text)).unwrap_or(text)
}

/// То же для своей надписи, которая пришла из настроек или с диска. Чужих слов сюда не давать:
/// трек «Рок» стал бы треком «Rock».
pub fn saved(text: &str) -> Cow<'_, str> {
    current().catalog().and_then(|c| c.get(text)).map_or(Cow::Borrowed(text), Cow::Borrowed)
}

/// Есть ли у надписи перевод; у русского есть всё.
pub fn knows(text: &str) -> bool {
    current().catalog().is_none_or(|c| c.get(text).is_some())
}

/// Слово в форме для числа. Зови через `plural!`.
pub fn plural(n: u64, forms: [&'static str; 3]) -> &'static str {
    let language = current();
    language.catalog().and_then(|c| c.form(forms[0], (language.form)(n))).unwrap_or_else(|| forms[languages::russian_form(n)])
}

/// Вставить значения на места вида `{имя}`.
pub fn fill(template: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        let Some((name, tail)) = after.split_once('}') else { break };
        out.push_str(before);
        if let Some((_, value)) = values.iter().find(|(known, _)| *known == name) {
            out.push_str(&value.to_string());
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice_wins_over_the_phone_and_a_foreign_phone_gets_english() {
        let code = |chosen, phone| LANGUAGES[pick(chosen, phone)].code;
        assert_eq!(code("ru", "en-US"), "ru");
        assert_eq!(code("", "en-US,ru-RU"), "en");
        assert_eq!(code("", "be-BY,ru-RU,en-US"), "ru");
        assert_eq!(code("", "de-DE"), "en");
        assert_eq!(code("", ""), "en");
        assert_eq!(code("kk", "ru"), "ru", "язык, которого больше нет");
    }

    #[test]
    fn values_take_their_places_in_any_order() {
        let (ok, total) = (3, "10");
        assert_eq!(fill("{total}: {ok}", &[("ok", &ok), ("total", &total)]), "10: 3");
        assert_eq!(fill("100% {", &[]), "100% {");
        assert_eq!(tr!("Скачано {ok} из {total}", ok, total = 7), "Скачано 3 из 7");
    }
}
