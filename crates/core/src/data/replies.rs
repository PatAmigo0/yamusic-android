//! Ответы API на диске: страница, которую уже открывали, показывается сразу, пока едет свежая.

use super::disk::{file_name, DiskCache};
use reqwest::blocking::Request;
use std::sync::OnceLock;

/// Сколько места занимают все ответы.
const LIMIT: u64 = 32 << 20;
/// Быстрое сжатие: JSON и на первой ступени уменьшается в разы.
const LEVEL: u8 = 1;
/// Заголовок сжатого файла с длиной: байт с `BTYPE=11` (0x06) запрещён RFC 1951 в сыром deflate.
const MAGIC: [u8; 4] = [0x06, b'Y', b'M', 1];
const HEADER: usize = 8;
/// Предел распакованного ответа: испорченный заголовок не выделит гигабайты.
const MAX_UNPACKED: usize = LIMIT as usize;

fn pack(mut input: &[u8]) -> Option<Vec<u8>> {
    use miniz_oxide::deflate::core::{compress, create_comp_flags_from_zip_params, CompressorOxide, TDEFLFlush, TDEFLStatus};
    let len = u32::try_from(input.len()).ok().filter(|_| input.len() <= MAX_UNPACKED)?;
    let flags = create_comp_flags_from_zip_params(LEVEL.into(), 0, 0);
    let mut compressor = CompressorOxide::new(flags);
    let mut out = vec![0u8; HEADER + (input.len() / 4).max(64)];
    out[..4].copy_from_slice(&MAGIC);
    out[4..HEADER].copy_from_slice(&len.to_le_bytes());
    let mut pos = HEADER;
    loop {
        let (status, read, written) = compress(&mut compressor, input, &mut out[pos..], TDEFLFlush::Finish);
        pos += written;
        match status {
            TDEFLStatus::Done => {
                out.truncate(pos);
                return Some(out);
            }
            TDEFLStatus::Okay if read <= input.len() => {
                input = &input[read..];
                if out.len().saturating_sub(pos) < 30 {
                    out.resize(out.len() * 2, 0);
                }
            }
            _ => return None,
        }
    }
}

fn unpack(packed: &[u8]) -> Option<Vec<u8>> {
    use miniz_oxide::inflate::core::{decompress, inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF, DecompressorOxide};
    use miniz_oxide::inflate::TINFLStatus;
    let Some(rest) = packed.strip_prefix(&MAGIC) else {
        // Сырой поток deflate без заголовка длины.
        return miniz_oxide::inflate::decompress_to_vec_with_limit(packed, MAX_UNPACKED).ok();
    };
    let (head, payload) = rest.split_at_checked(4)?;
    let len = u32::from_le_bytes(head.try_into().ok()?) as usize;
    if len > MAX_UNPACKED {
        return None;
    }
    let mut out = vec![0u8; len];
    let mut state = Box::<DecompressorOxide>::default();
    let (status, _, written) = decompress(&mut state, payload, &mut out, 0, TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF);
    (status == TINFLStatus::Done && written == len).then_some(out)
}

fn cache() -> &'static DiskCache {
    static CACHE: OnceLock<DiskCache> = OnceLock::new();
    CACHE.get_or_init(|| DiskCache::new(crate::config::cache_dir().join("replies"), LIMIT))
}

/// Забыть всё сохранённое: при выходе из аккаунта.
pub fn clear() {
    cache().clear();
}

/// Имя ответа. Токен входит в хэш, чтобы страницы одного аккаунта не попали другому.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplyKey(String);

impl ReplyKey {
    pub(crate) fn new(token: &str, request: &Request) -> Self {
        let body = request.body().and_then(|b| b.as_bytes()).unwrap_or_default();
        let lang = request.headers().get("accept-language").map_or(&[][..], |v| v.as_bytes());
        let client = request.headers().get("x-yandex-music-client").map_or(&[][..], |v| v.as_bytes());
        Self(file_name(&[
            token.as_bytes(),
            request.method().as_str().as_bytes(),
            request.url().as_str().as_bytes(),
            body,
            lang,
            client,
        ]))
    }

    /// Имя того, что собрано не из одного ответа.
    pub(crate) fn named(token: &str, name: &str) -> Self {
        Self(file_name(&[token.as_bytes(), name.as_bytes()]))
    }
}

/// Ответы, которые запоминает и отдаёт один клиент API.
#[derive(Clone)]
pub(crate) struct ReplyStore {
    cache: DiskCache,
    epoch: u64,
}

impl ReplyStore {
    pub(crate) fn open() -> Self {
        Self::of(cache().clone())
    }

    pub(crate) fn of(cache: DiskCache) -> Self {
        Self { epoch: cache.epoch(), cache }
    }

    pub(crate) fn read(&self, key: &ReplyKey) -> Option<String> {
        let packed = self.cache.read(&key.0)?;
        let raw = unpack(&packed)?;
        drop(packed);
        String::from_utf8(raw).ok()
    }

    pub(crate) fn write(&self, key: &ReplyKey, text: &str) {
        if let Some(packed) = pack(text.as_bytes()) {
            self.cache.write(&key.0, &packed, self.epoch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::disk::TempDir;
    use super::*;

    fn key(token: &str, body: &str) -> ReplyKey {
        let request = reqwest::blocking::Client::new().post("https://example.com/tracks").body(body.to_string()).build().unwrap();
        ReplyKey::new(token, &request)
    }

    #[test]
    fn reply_is_found_only_for_the_same_account_and_body() {
        let dir = TempDir::new("replies-key");
        let store = ReplyStore::of(DiskCache::new(dir.0.clone(), LIMIT));
        store.write(&key("one", "ids=1"), "ответ");
        assert_eq!(store.read(&key("one", "ids=1")).as_deref(), Some("ответ"));
        assert_eq!(store.read(&key("two", "ids=1")), None);
        assert_eq!(store.read(&key("one", "ids=2")), None);
    }

    #[test]
    fn damaged_reply_reads_as_missing() {
        let dir = TempDir::new("replies-damaged");
        let store = ReplyStore::of(DiskCache::new(dir.0.clone(), LIMIT));
        let k = key("one", "ids=1");
        store.write(&k, "ответ");
        std::fs::write(dir.0.join(&k.0), b"\xff\xff\xff").unwrap();
        assert_eq!(store.read(&k), None);
    }

    #[test]
    fn unpack_allocates_exact_size_and_rejects_bad_lengths() {
        let dir = TempDir::new("replies-exact");
        let store = ReplyStore::of(DiskCache::new(dir.0.clone(), LIMIT));
        let big = format!("[{}]", vec![r#"{"id":"12345","title":"Песня"}"#; 4000].join(","));
        let k = key("one", "big");
        store.write(&k, &big);
        let got = store.read(&k).unwrap();
        assert_eq!(got, big);
        assert_eq!(got.capacity(), got.len());

        // Пустой ответ.
        let empty = key("one", "empty");
        store.write(&empty, "");
        assert_eq!(store.read(&empty).as_deref(), Some(""));

        // Файл без заголовка длины тоже читается.
        let raw_key = key("one", "raw");
        std::fs::write(dir.0.join(&raw_key.0), miniz_oxide::deflate::compress_to_vec(b"legacy", LEVEL)).unwrap();
        assert_eq!(store.read(&raw_key).as_deref(), Some("legacy"));

        // Ложная длина: больше предела, больше настоящей, меньше настоящей.
        let mut bytes = std::fs::read(dir.0.join(&k.0)).unwrap();
        for bad in [u32::MAX, big.len() as u32 + 10, big.len() as u32 - 10] {
            bytes[4..8].copy_from_slice(&bad.to_le_bytes());
            assert!(unpack(&bytes).is_none(), "bad len {bad}");
        }
    }

    #[test]
    fn reply_key_separates_language_and_client_headers() {
        let req = |lang: &str, client: &str| {
            reqwest::blocking::Client::new()
                .get("https://example.com/landing")
                .header("Accept-Language", lang)
                .header("X-Yandex-Music-Client", client)
                .build()
                .unwrap()
        };
        let ru_mob = ReplyKey::new("t", &req("ru", "YandexMusicAndroid/1"));
        let en_mob = ReplyKey::new("t", &req("en", "YandexMusicAndroid/1"));
        let ru_desk = ReplyKey::new("t", &req("ru", "YandexMusicDesktopAppWindows/5"));
        assert_ne!(ru_mob, en_mob);
        assert_ne!(ru_mob, ru_desk);
        assert_ne!(en_mob, ru_desk);
    }
}
