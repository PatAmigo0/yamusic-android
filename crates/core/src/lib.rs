//! Ядро Яндекс Музыка RS: клиент API, звук, плеер, кэш и настройки без UI.

// Первым: его макросами пользуются остальные.
#[macro_use]
pub mod lang;

pub mod api;
pub mod audio;
pub mod config;
pub mod data;
pub mod fmt;
pub mod player;
pub mod update;
