//! Проверка словарей по самому коду: все надписи переведены, лишних нет, места для значений те же.

use super::catalog::unquote;
use super::LANGUAGES;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// Где бывают надписи и чем они там помечены.
const SOURCES: [(&str, &str, &[&str]); 4] = [
    ("crates/core/src", "rs", &["tr!(", "tr_later!(", "plural!("]),
    ("android/src", "rs", &["tr!(", "tr_later!(", "plural!("]),
    ("android/ui", "slint", &["@tr("]),
    ("android/java", "java", &["tr("]),
];

/// Здесь пометки встречаются в примерах, а не у надписей.
const OWN: [&str; 2] = ["lang/mod.rs", "lang/check.rs"];

fn files(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, extension, out);
        } else if path.extension().is_some_and(|e| e == extension) && !OWN.iter().any(|own| path.ends_with(own)) {
            out.push(path);
        }
    }
}

fn is_russian(text: &str) -> bool {
    text.contains(|c| matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'))
}

/// Строка в кавычках, с которой начинается `code`.
fn literal(code: &str) -> Option<&str> {
    let mut escaped = false;
    let end = code.strip_prefix('"')?.char_indices().find(|(_, c)| {
        let is_end = *c == '"' && !escaped;
        escaped = *c == '\\' && !escaped;
        is_end
    })?;
    Some(&code[..end.0 + 2])
}

/// Помеченные надписи и место каждой. У слова со счётом ключ его первая форма.
fn marked() -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (dir, extension, marks) in SOURCES {
        let mut found = Vec::new();
        files(&Path::new(ROOT).join(dir), extension, &mut found);
        for file in found {
            let code = std::fs::read_to_string(&file).unwrap();
            for mark in marks {
                // `include_str!(` тоже кончается на `tr!(`.
                let is_mark = |at: &usize| !code[..*at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
                for at in code.match_indices(mark).map(|(at, _)| at).filter(is_mark) {
                    let rest = &code[at + mark.len()..];
                    let rest = if *mark == "plural!(" { rest.split_once(',').map_or(rest, |(_, words)| words) } else { rest };
                    if let Some(text) = literal(rest.trim_start()).map(unquote) {
                        out.insert(text, format!("{}:{}", file.strip_prefix(ROOT).unwrap().display(), code[..at].lines().count()));
                    }
                }
            }
        }
    }
    out
}

/// Имена в фигурных скобках по алфавиту.
fn places(text: &str) -> Vec<&str> {
    let mut names: Vec<_> = text.split('{').skip(1).filter_map(|part| part.split_once('}')).map(|(name, _)| name).collect();
    names.sort_unstable();
    names
}

#[test]
fn every_text_has_a_translation_and_no_translation_is_left_over() {
    let marked = marked();
    assert!(marked.len() > 200, "надписи не нашлись");
    let mut wrong = Vec::new();
    for language in LANGUAGES.iter() {
        let Some(catalog) = language.catalog() else { continue };
        let code = language.code;
        for (text, place) in &marked {
            match catalog.texts().get(text) {
                None => wrong.push(format!("{code}: нет перевода, {place}: {text}")),
                Some(forms) => wrong.extend(
                    forms.iter().filter(|form| places(form) != places(text)).map(|form| format!("{code}: другие места для значений: {text} | {form}")),
                ),
            }
        }
        wrong.extend(catalog.texts().keys().filter(|text| !marked.contains_key(*text)).map(|text| format!("{code}: лишнее: {text}")));
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// В разметке и в Java каждая русская строка видна человеку.
#[test]
fn nothing_visible_is_left_unmarked() {
    let mut forgotten = Vec::new();
    for (dir, extension, marks) in SOURCES.into_iter().filter(|(_, extension, _)| *extension != "rs") {
        let mut found = Vec::new();
        files(&Path::new(ROOT).join(dir), extension, &mut found);
        for file in found {
            for (number, line) in std::fs::read_to_string(&file).unwrap().lines().enumerate() {
                let code = line.split(" //").next().unwrap_or_default().trim_start();
                if ["//", "*", "/*"].iter().any(|comment| code.starts_with(comment)) {
                    continue;
                }
                let mut rest = code;
                while let Some(at) = rest.find('"') {
                    let Some(text) = literal(&rest[at..]) else { break };
                    if is_russian(text) && !marks.iter().any(|mark| rest[..at].ends_with(mark)) {
                        forgotten.push(format!("{}:{}: {text}", file.display(), number + 1));
                    }
                    rest = &rest[at + text.len()..];
                }
            }
        }
    }
    assert!(forgotten.is_empty(), "\n{}", forgotten.join("\n"));
}
