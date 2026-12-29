// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Glyph runs as Skia text blobs. Skia prepares the glyphs of a blob once and finds them by the
//! blob's id, but does it anew for glyphs that come as plain lists. The blobs are looked up by
//! what they draw, so that a changed text can't meet its old blob.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};

/// Blobs that weren't drawn for this many frames go away, a quarter of a minute of scrolling.
const KEPT_FRAMES: u32 = 2000;
/// How often to look for them.
const SWEEP_FRAMES: u32 = 256;

/// What a font adds to the glyphs.
#[derive(Clone, Copy, PartialEq)]
pub struct Style {
    pub typeface: u32,
    pub size: f32,
    pub skew: f32,
    pub embolden: bool,
}

struct Entry {
    style: Style,
    glyphs: Box<[skia_safe::GlyphId]>,
    positions: Box<[skia_safe::Point]>,
    blob: skia_safe::TextBlob,
    used: u32,
}

#[derive(Default)]
struct Inner {
    blobs: HashMap<u64, Entry, BuildKeyHasher>,
    frame: u32,
}

#[derive(Default)]
pub struct TextBlobs(RefCell<Inner>);

/// The key is a hash already.
#[derive(Default, Clone, Copy)]
struct BuildKeyHasher;
struct KeyHasher(u64);

impl BuildHasher for BuildKeyHasher {
    type Hasher = KeyHasher;
    fn build_hasher(&self) -> KeyHasher {
        KeyHasher(0)
    }
}

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!()
    }
    fn write_u64(&mut self, key: u64) {
        self.0 = key;
    }
}

fn key(style: &Style, glyphs: &[skia_safe::GlyphId], positions: &[skia_safe::Point]) -> u64 {
    let mix = |hash: u64, x: u64| (hash.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95);
    let mut hash = mix(style.typeface as u64, (style.size.to_bits() as u64) << 1 | style.embolden as u64);
    hash = mix(hash, style.skew.to_bits() as u64);
    for (glyph, at) in glyphs.iter().zip(positions) {
        hash = mix(hash, (at.x.to_bits() as u64) << 32 | at.y.to_bits() as u64);
        hash = mix(hash, *glyph as u64);
    }
    // The table takes its slot from the low bits and its tag from the high ones.
    hash ^ (hash >> 32)
}

impl TextBlobs {
    pub fn get(
        &self,
        style: Style,
        font: &skia_safe::Font,
        glyphs: &[skia_safe::GlyphId],
        positions: &[skia_safe::Point],
    ) -> Option<skia_safe::TextBlob> {
        let mut inner = self.0.borrow_mut();
        let (key, frame) = (key(&style, glyphs, positions), inner.frame);
        if let Some(entry) = inner.blobs.get_mut(&key)
            && entry.style == style
            && *entry.glyphs == *glyphs
            && *entry.positions == *positions
        {
            entry.used = frame;
            return Some(entry.blob.clone());
        }
        let mut builder = skia_safe::TextBlobBuilder::new();
        let (to_glyphs, to_positions) = builder.alloc_run_pos(font, glyphs.len(), None);
        to_glyphs.copy_from_slice(glyphs);
        to_positions.copy_from_slice(positions);
        let blob = builder.make()?;
        inner.blobs.insert(
            key,
            Entry {
                style,
                glyphs: glyphs.into(),
                positions: positions.into(),
                blob: blob.clone(),
                used: frame,
            },
        );
        Some(blob)
    }

    pub fn end_frame(&self) {
        let mut inner = self.0.borrow_mut();
        inner.frame = inner.frame.wrapping_add(1);
        let frame = inner.frame;
        if frame.is_multiple_of(SWEEP_FRAMES) {
            inner.blobs.retain(|_, entry| frame.wrapping_sub(entry.used) < KEPT_FRAMES);
        }
    }

    pub fn clear(&self) {
        self.0.borrow_mut().blobs.clear();
    }
}
