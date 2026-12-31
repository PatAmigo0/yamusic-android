//! Что играет: картинки трека, текст песни, исполнители, похожие треки и плейлисты для плеера.
//! Качается в фоне при смене трека, состояние живёт в UI-потоке.

mod account;
mod artists;
mod devices;
mod models;
mod state;
mod text;
mod track;

use crate::covers::{self, Images};
use crate::session::Session;
use crate::{App, ArtistCard, DeviceRow, Now, Row};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use yamusic_core::api::{self, Api, Playlist, SyncLine, Track};
use yamusic_core::config::{log, Config};
use yamusic_core::fmt;

use state::*;

pub use account::{add_to_playlist, playlist, reload_playlists, set_uid, uid};
pub use artists::{artist_disliked, artist_id, artist_liked, toggle_artist, toggle_artist_dislike, toggle_artist_like};
pub use devices::{device, load_devices, mark_active_device};
pub use state::{clear, start};
pub use text::time;
pub use track::{api, lyric_at, online, player_opened, similar, track_changed, track_row};
