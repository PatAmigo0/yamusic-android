//! Ответ сервера: его текст и плоский список узлов поверх него.
//!
//! `serde_json::Value` выделяет память под каждый ключ и каждую строку, и дерево выходит в разы
//! больше самого ответа. Здесь строки остаются в тексте, а узел занимает [`NODE`] байт.

use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use std::fmt;

const NODE: usize = 12;
const _: () = assert!(size_of::<Node>() == NODE);

/// За составным узлом идут его потомки, у объекта ключ и значение по очереди.
#[derive(Clone, Copy)]
enum Node {
    Null,
    Bool(bool),
    /// Числа половинами, чтобы узлу хватило выравнивания в четыре байта.
    Unsigned([u32; 2]),
    Signed([u32; 2]),
    Float([u32; 2]),
    /// Кусок текста ответа.
    Text { at: u32, len: u32 },
    /// Строка с `\` внутри: она лежит разобранной отдельно.
    Unescaped { at: u32, len: u32 },
    /// `end`: первый узел после потомков.
    Array { end: u32, count: u32 },
    Object { end: u32, count: u32 },
}

fn halves(x: u64) -> [u32; 2] {
    [x as u32, (x >> 32) as u32]
}

fn whole([low, high]: [u32; 2]) -> u64 {
    u64::from(low) | u64::from(high) << 32
}

/// Разобранный ответ.
pub struct Reply {
    text: String,
    unescaped: String,
    nodes: Vec<Node>,
    root: u32,
}

impl Default for Reply {
    fn default() -> Self {
        Self { text: String::new(), unescaped: String::new(), nodes: vec![Node::Null], root: 0 }
    }
}

impl Reply {
    /// Вместе с ошибкой возвращает и текст: по нему видно, что ответил сервер.
    pub fn parse(text: String) -> Result<Self, (String, serde_json::Error)> {
        // Узлов бывает меньше, чем по одному на восемь байт текста. Нетронутый запас памяти не занимает.
        let mut builder = Builder { text: &text, unescaped: String::new(), nodes: Vec::with_capacity(text.len() / 8 + 1) };
        let mut json = serde_json::Deserializer::from_str(&text);
        let parsed = Any(&mut builder).deserialize(&mut json).and_then(|()| json.end());
        let Builder { unescaped, nodes, .. } = builder;
        match parsed {
            Ok(()) => Ok(Self { text, unescaped, nodes, root: 0 }),
            Err(e) => Err((text, e)),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Дальше ответом считается только поле `result`, если оно есть.
    pub(super) fn into_result(mut self) -> Result<Self, Self> {
        match self.root().get("result") {
            Some(result) => {
                self.root = result.at;
                Ok(self)
            }
            None => Err(self),
        }
    }

    pub fn root(&self) -> Json<'_> {
        Json { reply: self, at: self.root, beside: NOTHING }
    }

    pub fn get(&self, key: &str) -> Option<Json<'_>> {
        self.root().get(key)
    }

    pub fn pointer(&self, path: &str) -> Option<Json<'_>> {
        self.root().pointer(path)
    }

    pub fn as_array(&self) -> Option<Array<'_>> {
        self.root().as_array()
    }

    #[inline]
    fn end_of(&self, at: u32) -> u32 {
        match self.nodes[at as usize] {
            Node::Array { end, .. } | Node::Object { end, .. } => end,
            _ => at + 1,
        }
    }

    #[inline]
    fn string(&self, at: u32) -> Option<&str> {
        let (text, at, len) = match *self.nodes.get(at as usize)? {
            Node::Text { at, len } => (&self.text, at, len),
            Node::Unescaped { at, len } => (&self.unescaped, at, len),
            _ => return None,
        };
        let (start, end) = (at as usize, (at + len) as usize);
        debug_assert!(text.is_char_boundary(start) && text.is_char_boundary(end));
        // SAFETY: `Builder::borrowed` and `Builder::copied` only store byte ranges of valid `&str`
        // slices inside `self.text` and `self.unescaped`, neither of which mutates after `parse`.
        Some(unsafe { text.get_unchecked(start..end) })
    }
}

/// Значение внутри ответа. Методы те же, что у `serde_json::Value`.
#[derive(Clone, Copy)]
pub struct Json<'a> {
    reply: &'a Reply,
    at: u32,
    /// Объект рядом, см. [`Json::or_beside`].
    beside: u32,
}

/// Рядом ничего нет: корень ответа рядом с самим собой не лежит.
const NOTHING: u32 = u32::MAX;

/// Встроенное сравнение коротких JSON-ключей без `memcmp@plt`.
#[inline(always)]
fn key_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let n = a.len();
    if n == 0 {
        return true;
    }
    if a[0] != b[0] || a[n - 1] != b[n - 1] {
        return false;
    }
    let mut i = 0;
    while i + 8 <= n {
        let x = u64::from_ne_bytes(a[i..i + 8].try_into().unwrap());
        let y = u64::from_ne_bytes(b[i..i + 8].try_into().unwrap());
        if x != y {
            return false;
        }
        i += 8;
    }
    while i < n {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

impl<'a> Json<'a> {
    pub const NULL: Json<'static> = Json { reply: &Reply { text: String::new(), unescaped: String::new(), nodes: Vec::new(), root: 0 }, at: 0, beside: NOTHING };

    #[inline]
    fn node(self) -> Node {
        self.reply.nodes.get(self.at as usize).copied().unwrap_or(Node::Null)
    }

    #[cold]
    #[inline(never)]
    fn get_beside(self, key: &str) -> Option<Json<'a>> {
        Json { at: self.beside, beside: NOTHING, ..self }.get(key)
    }

    #[inline]
    pub fn get(self, key: &str) -> Option<Json<'a>> {
        // У повторённого ключа, как и у `Value`, считается последнее значение.
        let own = self.as_object()?.filter(|(name, _)| key_eq(name, key)).last();
        match own {
            Some((_, value)) => Some(value),
            None if self.beside != NOTHING && BESIDE.contains(&key) => self.get_beside(key),
            None => None,
        }
    }

    /// Поле `key` только из соседнего объекта (`or_beside`), без повторного обхода `self`.
    #[inline]
    pub(crate) fn beside_get(self, key: &str) -> Option<Json<'a>> {
        (self.beside != NOTHING && BESIDE.contains(&key))
            .then(|| self.get_beside(key))
            .flatten()
    }

    /// Поле `key`, у которого недостающие [`BESIDE`] берутся из этого объекта.
    pub fn or_beside(self, key: &str) -> Option<Json<'a>> {
        self.get(key).map(|inner| Json { beside: self.at, ..inner })
    }

    /// `/поле/номер/поле`. Экранирования в именах нет: у этого сервера их не бывает.
    pub fn pointer(self, path: &str) -> Option<Json<'a>> {
        path.strip_prefix('/')?.split('/').try_fold(self, |at, step| match at.as_array() {
            Some(items) => items.get(step.parse().ok()?),
            None => at.get(step),
        })
    }

    #[inline]
    pub fn as_str(self) -> Option<&'a str> {
        self.reply.string(self.at)
    }

    pub fn is_string(self) -> bool {
        matches!(self.node(), Node::Text { .. } | Node::Unescaped { .. })
    }

    pub fn is_null(self) -> bool {
        matches!(self.node(), Node::Null)
    }

    pub fn as_bool(self) -> Option<bool> {
        match self.node() {
            Node::Bool(is) => Some(is),
            _ => None,
        }
    }

    pub fn as_u64(self) -> Option<u64> {
        match self.node() {
            Node::Unsigned(n) => Some(whole(n)),
            _ => None,
        }
    }

    pub fn as_i64(self) -> Option<i64> {
        match self.node() {
            Node::Unsigned(n) => i64::try_from(whole(n)).ok(),
            Node::Signed(n) => Some(whole(n) as i64),
            _ => None,
        }
    }

    pub fn as_f64(self) -> Option<f64> {
        match self.node() {
            Node::Unsigned(n) => Some(whole(n) as f64),
            Node::Signed(n) => Some(whole(n) as i64 as f64),
            Node::Float(n) => Some(f64::from_bits(whole(n))),
            _ => None,
        }
    }

    /// Строка как есть, число цифрами.
    pub fn as_text(self) -> Option<String> {
        match self.node() {
            Node::Unsigned(n) => Some(whole(n).to_string()),
            Node::Signed(n) => Some((whole(n) as i64).to_string()),
            Node::Float(n) => serde_json::Number::from_f64(f64::from_bits(whole(n))).map(|n| n.to_string()),
            _ => self.as_str().map(String::from),
        }
    }

    #[inline]
    pub fn as_array(self) -> Option<Array<'a>> {
        match self.node() {
            Node::Array { count, .. } => Some(Array { reply: self.reply, next: self.at + 1, left: count }),
            _ => None,
        }
    }

    #[inline]
    pub fn as_object(self) -> Option<Object<'a>> {
        match self.node() {
            Node::Object { count, .. } => Some(Object { reply: self.reply, next: self.at + 1, left: count }),
            _ => None,
        }
    }

    /// Обычным деревом: для тела следующего запроса.
    pub fn to_value(self) -> serde_json::Value {
        use serde_json::Value;
        match self.node() {
            Node::Null => Value::Null,
            Node::Bool(is) => is.into(),
            Node::Unsigned(n) => whole(n).into(),
            Node::Signed(n) => (whole(n) as i64).into(),
            Node::Float(n) => f64::from_bits(whole(n)).into(),
            Node::Text { .. } | Node::Unescaped { .. } => self.as_str().into(),
            Node::Array { .. } => self.as_array().into_iter().flatten().map(Json::to_value).collect(),
            Node::Object { .. } => self.as_object().into_iter().flatten().map(|(k, v)| (k.to_owned(), v.to_value())).collect(),
        }
    }
}

/// В блоках лендинга и волне эти поля лежат рядом с сущностью, а не внутри неё.
const BESIDE: [&str; 5] = ["artists", "releaseDate", "likesCount", "trackCount", "trackParameters"];

/// Элементы массива. Копируется вместе с местом, на котором стоит.
#[derive(Clone, Copy)]
pub struct Array<'a> {
    reply: &'a Reply,
    next: u32,
    left: u32,
}

impl Default for Array<'_> {
    fn default() -> Self {
        Self { reply: Json::NULL.reply, next: 0, left: 0 }
    }
}

impl<'a> Array<'a> {
    pub fn iter(self) -> Self {
        self
    }

    pub fn len(self) -> usize {
        self.left as usize
    }

    pub fn is_empty(self) -> bool {
        self.left == 0
    }

    pub fn first(mut self) -> Option<Json<'a>> {
        self.next()
    }

    pub fn get(mut self, i: usize) -> Option<Json<'a>> {
        self.nth(i)
    }
}

impl<'a> Iterator for Array<'a> {
    type Item = Json<'a>;

    #[inline]
    fn next(&mut self) -> Option<Json<'a>> {
        self.left = self.left.checked_sub(1)?;
        let item = Json { reply: self.reply, at: self.next, beside: NOTHING };
        self.next = self.reply.end_of(self.next);
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left as usize, Some(self.left as usize))
    }
}

impl ExactSizeIterator for Array<'_> {}

/// Поля объекта в порядке ответа.
#[derive(Clone, Copy)]
pub struct Object<'a> {
    reply: &'a Reply,
    next: u32,
    left: u32,
}

impl<'a> Iterator for Object<'a> {
    type Item = (&'a str, Json<'a>);

    #[inline]
    fn next(&mut self) -> Option<(&'a str, Json<'a>)> {
        self.left = self.left.checked_sub(1)?;
        let key = self.reply.string(self.next).unwrap_or_default();
        let value = Json { reply: self.reply, at: self.next + 1, beside: NOTHING };
        self.next = self.reply.end_of(value.at);
        Some((key, value))
    }
}

struct Builder<'t> {
    text: &'t str,
    unescaped: String,
    nodes: Vec<Node>,
}

impl Builder<'_> {
    fn size<E: Error>(n: usize) -> Result<u32, E> {
        u32::try_from(n).map_err(|_| E::custom("ответ больше четырёх гигабайт"))
    }

    fn borrowed<E: Error>(&mut self, s: &str) -> Result<(), E> {
        // `s` обычно лежит прямо в `text`, но чужой указатель уходит в `copied`.
        let base = self.text.as_ptr() as usize;
        let Some(offset) = (s.as_ptr() as usize).checked_sub(base).filter(|&at| at + s.len() <= self.text.len()) else {
            return self.copied(s);
        };
        let at = Self::size(offset)?;
        self.nodes.push(Node::Text { at, len: Self::size(s.len())? });
        Ok(())
    }

    fn copied<E: Error>(&mut self, s: &str) -> Result<(), E> {
        let at = Self::size(self.unescaped.len())?;
        self.unescaped.push_str(s);
        self.nodes.push(Node::Unescaped { at, len: Self::size(s.len())? });
        Ok(())
    }
}

/// Любое значение, следующее в тексте.
struct Any<'b, 't>(&'b mut Builder<'t>);

impl<'de> DeserializeSeed<'de> for Any<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, json: D) -> Result<(), D::Error> {
        json.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Any<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON")
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        self.0.nodes.push(Node::Null);
        Ok(())
    }

    fn visit_bool<E>(self, is: bool) -> Result<(), E> {
        self.0.nodes.push(Node::Bool(is));
        Ok(())
    }

    fn visit_u64<E>(self, n: u64) -> Result<(), E> {
        self.0.nodes.push(Node::Unsigned(halves(n)));
        Ok(())
    }

    fn visit_i64<E>(self, n: i64) -> Result<(), E> {
        self.0.nodes.push(Node::Signed(halves(n as u64)));
        Ok(())
    }

    fn visit_f64<E>(self, n: f64) -> Result<(), E> {
        self.0.nodes.push(Node::Float(halves(n.to_bits())));
        Ok(())
    }

    fn visit_borrowed_str<E: Error>(self, s: &'de str) -> Result<(), E> {
        self.0.borrowed(s)
    }

    fn visit_str<E: Error>(self, s: &str) -> Result<(), E> {
        self.0.copied(s)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
        let (at, mut count) = (self.0.nodes.len(), 0);
        self.0.nodes.push(Node::Null);
        while items.next_element_seed(Any(self.0))?.is_some() {
            count += 1;
        }
        self.0.nodes[at] = Node::Array { end: Builder::size(self.0.nodes.len())?, count };
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<(), A::Error> {
        let (at, mut count) = (self.0.nodes.len(), 0);
        self.0.nodes.push(Node::Null);
        while fields.next_key_seed(Any(self.0))?.is_some() {
            fields.next_value_seed(Any(self.0))?;
            count += 1;
        }
        self.0.nodes[at] = Node::Object { end: Builder::size(self.0.nodes.len())?, count };
        Ok(())
    }
}

/// Готовое дерево как ответ. Память не возвращает: тестам так проще.
#[cfg(test)]
pub(crate) fn tree(value: serde_json::Value) -> Json<'static> {
    Box::leak(Box::new(Reply::from(value))).root()
}

/// Ответ из готового дерева, для тестов разбора.
#[cfg(test)]
impl From<serde_json::Value> for Reply {
    fn from(value: serde_json::Value) -> Self {
        Self::parse(value.to_string()).map_err(|(_, e)| e).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const REPLY: &str = r#" {"result":{"id":17,"minus":-3,"part":0.5,"big":18446744073709551615,"name":"Кино","quote":"а \"б\" \u0436\n",
        "none":null,"yes":true,"empty":{},"list":[1,[2,{"deep":["x"]}],"y"],"twice":1,"twice":"last","ключ\t":7}} "#;

    fn reply() -> Reply {
        Reply::parse(REPLY.into()).map_err(|(_, e)| e).unwrap()
    }

    #[test]
    fn says_the_same_as_the_ordinary_tree() {
        let ours = reply().root().to_value();
        assert_eq!(ours, serde_json::from_str::<Value>(REPLY).unwrap());
    }

    #[test]
    fn finds_fields_past_nested_ones() {
        let r = reply().into_result().ok().unwrap();
        assert_eq!(r.pointer("/list/1/1/deep/0").and_then(Json::as_str), Some("x"));
        assert_eq!(r.pointer("/list/2").and_then(Json::as_str), Some("y"));
        assert_eq!(r.get("quote").and_then(Json::as_str), Some("а \"б\" ж\n"));
        assert_eq!(r.get("twice").and_then(Json::as_str), Some("last"));
        assert_eq!(r.get("ключ\t").and_then(Json::as_u64), Some(7));
        assert!(r.pointer("/list/3").is_none() && r.pointer("/empty/x").is_none() && r.get("нет").is_none());
        let list = r.get("list").and_then(Json::as_array).unwrap();
        assert_eq!((list.len(), list.first().and_then(Json::as_u64), list.count()), (3, Some(1), 3));
    }

    #[test]
    fn a_missing_field_is_taken_from_the_object_beside() {
        let r = Reply::from(serde_json::json!({
            "album": { "title": "А", "likesCount": null, "inner": {} }, "artists": [{ "name": "Б" }], "likesCount": 5, "title": "чужое", "year": 1,
        }));
        let album = r.root().or_beside("album").unwrap();
        assert_eq!(album.pointer("/artists/0/name").and_then(Json::as_str), Some("Б"));
        assert_eq!(album.get("title").and_then(Json::as_str), Some("А"));
        // Поле есть, хоть и пустое; остальные поля и вложенные объекты соседа не видят.
        assert!(album.get("likesCount").unwrap().is_null() && album.get("year").is_none());
        assert!(album.get("inner").unwrap().get("artists").is_none());
    }

    #[test]
    fn numbers_are_read_and_written_as_serde_does() {
        let r = reply().into_result().ok().unwrap();
        let text = |key: &str| r.get(key).and_then(Json::as_text).unwrap();
        assert_eq!((text("id"), text("minus"), text("part"), text("big")), ("17".into(), "-3".into(), "0.5".into(), u64::MAX.to_string()));
        assert_eq!(r.get("minus").and_then(Json::as_u64), None);
        assert_eq!(r.get("minus").and_then(Json::as_i64), Some(-3));
        assert_eq!(r.get("id").and_then(Json::as_f64), Some(17.0));
    }

    #[test]
    fn a_broken_reply_gives_its_text_back() {
        for text in ["<html>войдите в сеть", "{\"a\":1", "{} лишнее", ""] {
            assert_eq!(Reply::parse(text.into()).err().map(|(text, _)| text).as_deref(), Some(text));
        }
        assert!(Json::NULL.is_null() && Json::NULL.get("x").is_none() && Json::NULL.as_str().is_none());
        assert!(Reply::default().root().is_null());
    }

    #[test]
    fn key_eq_matches_std_str_eq_for_all_short_and_word_lengths() {
        for len in 0..=20 {
            let a: String = (0..len).map(|i| (b'a' + (i % 26) as u8) as char).collect();
            assert!(key_eq(&a, &a));
            assert!(!key_eq(&a, &format!("{a}x")));
            for pos in 0..len {
                let mut bytes = a.clone().into_bytes();
                bytes[pos] ^= 1;
                let b = String::from_utf8(bytes).unwrap();
                assert!(!key_eq(&a, &b), "len={len} pos={pos}");
            }
        }
    }
}
