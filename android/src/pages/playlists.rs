//! Порядок «Моих плейлистов».

use super::*;

/// Порядок «Моих плейлистов» из шторки «Сортировка»; живёт до закрытия приложения.
pub(super) static PLAYLIST_SORT: AtomicI32 = AtomicI32::new(0);

pub(super) fn sorted_playlists(tabs: &[(String, Vec<api::Playlist>)], sort: i32) -> Vec<(String, Vec<Block>)> {
    tabs.iter()
        .map(|(title, list)| {
            let mut list: Vec<&api::Playlist> = list.iter().collect();
            match sort {
                1 => list.sort_by(|a, b| b.modified.cmp(&a.modified)),
                2 => list.sort_by_cached_key(|p| p.title.to_lowercase()),
                _ => {}
            }
            let cards = list.into_iter().map(|p| lcard_from(&api::playlist_card(p))).collect();
            (title.clone(), vec![Block::cards(ROWS, "", cards).or_nothing()])
        })
        .collect()
}
