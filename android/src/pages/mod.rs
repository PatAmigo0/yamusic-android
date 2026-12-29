//! Светлые страницы: стек живёт в UI-потоке, данные качаются в фоне.

mod actions;
mod cache;
mod fetch;
mod keys;
mod model;
mod nav;
mod parts;
mod playlists;
mod search;
mod state;
mod text;

use crate::session::Session;
use crate::{now, sys, App, Icons, PBlock, PCard, PPage, PRow, Pages, IMAGES};
use chrono::{Datelike, NaiveDate};
use yamusic_core::api::json::Json;
use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use yamusic_core::api::landing::{self, LBlock, LCard};
use yamusic_core::api::{self, Api, Track};
use yamusic_core::config::log;
use yamusic_core::data::edits::Edits;
use yamusic_core::data::save::{list_dir, Naming};
use yamusic_core::fmt;
use yamusic_core::player::{After, Cmd, ListKind, Player, Shared, Source};

use actions::*;
use cache::Cache;
use fetch::*;
use keys::*;
use model::*;
use nav::*;
use parts::*;
use playlists::*;
use search::*;
use state::*;
use text::*;

pub use actions::{about, sync_menu};
pub use nav::{clear, marks_changed, online, open, open_artists, source_changed, start, trim};
pub use text::tracks_word;
