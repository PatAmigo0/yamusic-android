// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Textures of pictures, shared by all the items that show the same one. The item cache keeps one
//! image per item: a row that comes back to the screen would upload its cover again.

use i_slint_core::graphics::{DiscardableImage, Image, Pixels, SharedImageBuffer};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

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
    fn write_u8(&mut self, i: u8) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

/// Pictures nobody shows are kept up to this many bytes, unless the application says otherwise.
const BUDGET: usize = 24 << 20;

static CURRENT_BUDGET: AtomicUsize = AtomicUsize::new(BUDGET);
static BUDGET_GENERATION: AtomicU64 = AtomicU64::new(0);
static CLEAR_GENERATION: AtomicU64 = AtomicU64::new(0);

/// How many bytes of textures to keep for pictures that nobody shows now.
pub fn set_texture_budget(bytes: usize) {
    if CURRENT_BUDGET.swap(bytes, Ordering::Relaxed) != bytes {
        BUDGET_GENERATION.fetch_add(1, Ordering::Release);
    }
}

/// Drops cached textures on the next frame (inside the active graphics context).
pub fn clear_texture_cache() {
    CLEAR_GENERATION.fetch_add(1, Ordering::Release);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum BufferKind {
    Rgb8,
    Rgba8,
    Rgba8Premultiplied,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Buffer(usize, usize, BufferKind),
    Discardable(usize),
    Svg { id: usize, width: u32, height: u32 },
}

/// Keeps the address in the key from being given to another picture.
enum Owner {
    Buffer { _buffer: SharedImageBuffer },
    Discardable(Image),
    Svg { _image: Image },
}

struct Entry {
    owner: Owner,
    image: skia_safe::Image,
    bytes: usize,
    used: u64,
    last_frame: u64,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if let Owner::Discardable(image) = &self.owner
            && let Some(picture) = DiscardableImage::of(image)
        {
            picture.set_uploaded(false);
        }
    }
}

#[derive(Default)]
struct Inner {
    entries: HashMap<Key, Entry, FastBuildHasher>,
    bytes: usize,
    clock: u64,
    frame: u64,
}

impl Inner {
    fn get(&mut self, key: Key) -> Option<skia_safe::Image> {
        self.clock += 1;
        let entry = self.entries.get_mut(&key)?;
        entry.used = self.clock;
        entry.last_frame = self.frame;
        Some(entry.image.clone())
    }

    fn evict_to(&mut self, budget: usize, keep_current_frame: bool) {
        while self.bytes > budget && (budget == 0 || self.entries.len() > 1) {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| !keep_current_frame || entry.last_frame < self.frame)
                .min_by_key(|(_, entry)| entry.used)
                .map(|(k, _)| *k);
            let Some(oldest) = oldest else { break };
            self.bytes -= self.entries.remove(&oldest).unwrap().bytes;
        }
    }

    fn insert(&mut self, key: Key, owner: Owner, image: skia_safe::Image, bytes: usize) {
        self.clock += 1;
        let frame = self.frame;
        if let Some(old) = self.entries.insert(
            key,
            Entry { owner, image, bytes, used: self.clock, last_frame: frame },
        ) {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes += bytes;
        self.evict_to(CURRENT_BUDGET.load(Ordering::Relaxed), true);
    }
}

#[derive(Default)]
pub struct TextureCache {
    inner: RefCell<Inner>,
    /// All textures are gone, and the frame that shows the window again was not drawn yet.
    was_lost: Cell<bool>,
    budget_gen: Cell<u64>,
    cleared_gen: Cell<u64>,
}

fn buffer_key(buffer: &SharedImageBuffer) -> Option<(Key, usize)> {
    match buffer {
        SharedImageBuffer::RGB8(pixels) => {
            let bytes = (pixels.width() as usize)
                .saturating_mul(pixels.height() as usize)
                .saturating_mul(4);
            let raw = pixels.as_bytes();
            Some((Key::Buffer(raw.as_ptr() as usize, raw.len(), BufferKind::Rgb8), bytes))
        }
        SharedImageBuffer::RGBA8(pixels) => {
            let raw = pixels.as_bytes();
            Some((Key::Buffer(raw.as_ptr() as usize, raw.len(), BufferKind::Rgba8), raw.len()))
        }
        SharedImageBuffer::RGBA8Premultiplied(pixels) => {
            let raw = pixels.as_bytes();
            Some((
                Key::Buffer(raw.as_ptr() as usize, raw.len(), BufferKind::Rgba8Premultiplied),
                raw.len(),
            ))
        }
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

impl TextureCache {
    /// Applies pending clears or budget reductions while the graphics context is current.
    pub fn sync(&self) {
        let clear_epoch = CLEAR_GENERATION.load(Ordering::Acquire);
        let budget_epoch = BUDGET_GENERATION.load(Ordering::Acquire);
        if self.cleared_gen.get() != clear_epoch {
            *self.inner.borrow_mut() = Default::default();
            self.cleared_gen.set(clear_epoch);
            self.budget_gen.set(budget_epoch);
            return;
        }
        if self.budget_gen.get() != budget_epoch {
            self.inner.borrow_mut().evict_to(CURRENT_BUDGET.load(Ordering::Relaxed), false);
            self.budget_gen.set(budget_epoch);
        }
    }

    pub fn get_or_insert(
        &self,
        buffer: &SharedImageBuffer,
        upload: impl FnOnce() -> Option<skia_safe::Image>,
    ) -> Option<skia_safe::Image> {
        let Some((key, bytes)) = buffer_key(buffer) else { return upload() };
        let mut inner = self.inner.borrow_mut();
        if let Some(image) = inner.get(key) {
            return Some(image);
        }
        let image = upload()?;
        inner.insert(key, Owner::Buffer { _buffer: buffer.clone() }, image.clone(), bytes);
        Some(image)
    }

    /// Read-only lookup for snapshots: returns the already-uploaded texture without touching recency.
    pub fn peek_discardable(&self, picture: &DiscardableImage) -> Option<skia_safe::Image> {
        let key = Key::Discardable(picture as *const DiscardableImage as usize);
        self.inner.borrow().entries.get(&key).map(|entry| entry.image.clone())
    }

    /// The same for a picture that keeps no pixels once they are uploaded.
    pub fn get_or_take(
        &self,
        image: &Image,
        picture: &DiscardableImage,
        upload: impl FnOnce(Pixels) -> Option<skia_safe::Image>,
    ) -> Option<skia_safe::Image> {
        let key = Key::Discardable(picture as *const DiscardableImage as usize);
        if let Some(texture) = self.inner.borrow_mut().get(key) {
            return Some(texture);
        }
        // The system shows the last picture of the window until the first frame: better a little
        // later than with holes in it. Fall back to `take_pixels` if sync decode returns `None` so
        // the item still subscribes to `arrivals`.
        let pixels = if self.was_lost.get() {
            picture.pixels().or_else(|| picture.take_pixels(image))
        } else {
            picture.take_pixels(image)
        };
        let pixels = pixels?;
        let bytes = pixels.as_bytes().len();
        let texture = upload(pixels)?;
        picture.discard();
        picture.set_uploaded(true);
        let owner = Owner::Discardable(image.clone());
        self.inner.borrow_mut().insert(key, owner, texture.clone(), bytes);
        Some(texture)
    }

    /// One raster or GPU texture shared by every item showing the same SVG at the same size.
    pub fn get_or_render_svg(
        &self,
        image: &Image,
        id: usize,
        width: u32,
        height: u32,
        render: impl FnOnce() -> Option<skia_safe::Image>,
    ) -> Option<skia_safe::Image> {
        let key = Key::Svg { id, width, height };
        if let Some(texture) = self.inner.borrow_mut().get(key) {
            return Some(texture);
        }
        let texture = render()?;
        let bytes = texture.width().max(0) as usize * texture.height().max(0) as usize * 4;
        self.inner.borrow_mut().insert(key, Owner::Svg { _image: image.clone() }, texture.clone(), bytes);
        Some(texture)
    }

    /// The textures are gone together with the surface.
    pub fn clear(&self) {
        *self.inner.borrow_mut() = Default::default();
        self.cleared_gen.set(CLEAR_GENERATION.load(Ordering::Acquire));
        self.budget_gen.set(BUDGET_GENERATION.load(Ordering::Acquire));
        self.was_lost.set(true);
    }

    pub fn frame_is_drawn(&self) {
        self.was_lost.set(false);
        let mut inner = self.inner.borrow_mut();
        inner.frame = inner.frame.wrapping_add(1);
    }
}
