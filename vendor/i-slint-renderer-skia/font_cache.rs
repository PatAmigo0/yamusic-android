// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use clru::CLruCache;
use i_slint_core::textlayout::sharedparley::{fontique, parley};
use std::cell::RefCell;
use std::hash::{BuildHasher, Hasher};
use std::num::NonZeroUsize;

const FONT_CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(64).unwrap();

#[derive(Default, Clone, Copy)]
struct FastBuildHasher;

struct FastHasher(u64);

impl BuildHasher for FastBuildHasher {
    type Hasher = FastHasher;
    #[inline]
    fn build_hasher(&self) -> FastHasher {
        FastHasher(0)
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 32)
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

struct CachedFont {
    // Keep a strong reference to font data blob so fontique's shared cache does not evict it
    // (see commit 30a03cf), without cloning the blob on every cache hit.
    _blob: fontique::Blob<u8>,
    font: Option<Font>,
}

pub struct FontCache {
    font_mgr: skia_safe::FontMgr,
    // Keyed by (blob_id, face_index, variations_hash) for zero-clone lookups.
    fonts: CLruCache<(u64, u32, u64), CachedFont, FastBuildHasher>,
}

#[derive(Clone)]
pub struct Font {
    pub typeface: skia_safe::Typeface,
    /// Some glyphs, emoji for one, bring their own colors.
    pub has_colors: bool,
}

impl From<skia_safe::Typeface> for Font {
    fn from(typeface: skia_safe::Typeface) -> Self {
        const COLORS: [[u8; 4]; 4] = [*b"COLR", *b"CBDT", *b"sbix", *b"SVG "];
        let has_colors = typeface.read_table_tags().is_none_or(|tags| {
            tags.iter().any(|tag| COLORS.contains(&tag.to_be_bytes()))
        });
        Self { typeface, has_colors }
    }
}

impl Default for FontCache {
    fn default() -> Self {
        Self {
            font_mgr: skia_safe::FontMgr::new(),
            fonts: CLruCache::with_hasher(FONT_CACHE_CAPACITY, FastBuildHasher),
        }
    }
}

impl FontCache {
    pub fn font_with_variations(
        &mut self,
        font: &parley::FontData,
        synthesis: &fontique::Synthesis,
    ) -> Option<Font> {
        let variation_settings = synthesis.variation_settings();

        let mut variations_hash = 0u64;
        if !variation_settings.is_empty() {
            let mut hasher = FastHasher(0);
            for &(tag, value) in variation_settings {
                hasher.write_u32(u32::from_be_bytes(tag.to_be_bytes()));
                hasher.write_u32(value.to_bits());
            }
            variations_hash = hasher.finish();
        }

        let key = (font.data.id(), font.index, variations_hash);

        if let Some(cached) = self.fonts.get(&key) {
            return cached.font.clone();
        }

        let mut typeface = self.load_typeface_internal(font);

        if !variation_settings.is_empty() {
            typeface = typeface.and_then(|base| {
                let coords: Vec<skia_safe::font_arguments::variation_position::Coordinate> =
                    variation_settings
                        .iter()
                        .map(|&(tag, value)| {
                            skia_safe::font_arguments::variation_position::Coordinate {
                                axis: skia_safe::FourByteTag::new(u32::from_be_bytes(
                                    tag.to_be_bytes(),
                                )),
                                value,
                            }
                        })
                        .collect();
                let position =
                    skia_safe::font_arguments::VariationPosition { coordinates: &coords };
                let args = skia_safe::FontArguments::new().set_variation_design_position(position);
                base.clone_with_arguments(&args).or(Some(base))
            });
        }

        let loaded = typeface.map(Font::from);
        self.fonts.put(key, CachedFont { _blob: font.data.clone(), font: loaded.clone() });
        loaded
    }

    fn load_typeface_internal(&self, font: &parley::FontData) -> Option<skia_safe::Typeface> {
        let typeface = self.font_mgr.new_from_data(
            skia_safe::Data::new_with_owner(font.data.clone()),
            if font.index > 0 { Some(font.index as _) } else { None },
        );

        // Due to  https://issues.skia.org/issues/310510989, fonts from true type collections
        // with an index > 0 fail to load on macOS. As a workaround, we manually extract the font from the
        // collection and load it as a single font.
        #[cfg(target_vendor = "apple")]
        if font.index > 0
            && typeface.is_none()
            && let Some(typeface) = read_fonts::CollectionRef::new(font.data.as_ref())
                .ok()
                .and_then(|ttc| ttc.get(font.index).ok())
                .map(|ttf| write_fonts::FontBuilder::new().copy_missing_tables(ttf).build())
                .and_then(|new_ttf| {
                    self.font_mgr.new_from_data(skia_safe::Data::new_with_owner(new_ttf), None)
                })
        {
            return Some(typeface);
        }

        typeface
    }
}

thread_local! {
    pub static FONT_CACHE: RefCell<FontCache> = RefCell::new(Default::default())
}
