//! Словарь в формате gettext (`.po`): его же понимают Slint и редакторы переводов.

use std::collections::HashMap;

pub struct Catalog {
    /// Перевод, а у слов со счётом все формы по порядку.
    texts: HashMap<String, Vec<String>>,
}

impl Catalog {
    pub fn parse(text: &str) -> Self {
        let mut texts = HashMap::new();
        let (mut id, mut forms) = (String::new(), Vec::<String>::new());
        let mut field = Field::Other;
        let mut keep = |id: &mut String, forms: &mut Vec<String>| {
            let (id, forms) = (std::mem::take(id), std::mem::take(forms));
            // Без ключа идёт заголовок файла, пустой перевод значит «ещё не переведено».
            if !id.is_empty() && forms.iter().all(|form| !form.is_empty()) && !forms.is_empty() {
                texts.insert(id, forms);
            }
        };
        for line in text.lines().map(str::trim) {
            let quoted = if line.starts_with('"') {
                line
            } else {
                let Some((name, value)) = line.split_once(' ').filter(|_| line.starts_with("msg")) else { continue };
                field = match name {
                    "msgid" => {
                        keep(&mut id, &mut forms);
                        Field::Id
                    }
                    "msgid_plural" => Field::Other,
                    _ => {
                        forms.push(String::new());
                        Field::Text
                    }
                };
                value
            };
            let part = unquote(quoted);
            match field {
                Field::Id => id.push_str(&part),
                Field::Text => forms.last_mut().expect("форма начата строкой msgstr").push_str(&part),
                Field::Other => {}
            }
        }
        keep(&mut id, &mut forms);
        Self { texts }
    }

    pub fn get(&self, text: &str) -> Option<&str> {
        self.form(text, 0)
    }

    pub fn form(&self, text: &str, form: usize) -> Option<&str> {
        self.texts.get(text)?.get(form).map(String::as_str)
    }

    #[cfg(test)]
    pub fn texts(&self) -> &HashMap<String, Vec<String>> {
        &self.texts
    }
}

enum Field {
    Id,
    Text,
    Other,
}

/// `"строка \"в кавычках\"\n"` без кавычек по краям и с настоящим переводом строки.
pub fn unquote(quoted: &str) -> String {
    let inner = quoted.trim().trim_start_matches('"');
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

#[test]
fn a_dictionary_with_plurals_long_lines_and_gaps() {
    let c = Catalog::parse(
        r#"
msgid ""
msgstr "Language: en\n"

# подсказка
msgid "Пауза"
msgstr "Pause"

msgid "Два "
"куска\n\"и\" кавычки"
msgstr "Two "
"pieces\n\"and\" quotes"

msgid "трек"
msgid_plural "треков"
msgstr[0] "track"
msgstr[1] "tracks"

msgid "Не готово"
msgstr ""
"#,
    );
    assert_eq!(c.get("Пауза"), Some("Pause"));
    assert_eq!(c.get("Два куска\n\"и\" кавычки"), Some("Two pieces\n\"and\" quotes"));
    assert_eq!((c.form("трек", 0), c.form("трек", 1)), (Some("track"), Some("tracks")));
    assert_eq!((c.get("Не готово"), c.get("")), (None, None));
}
