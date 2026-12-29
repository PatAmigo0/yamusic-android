// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Textures of pictures, shared by all the items that show the same one. The item cache keeps one
//! image per item: a row that comes back to the screen would upload its cover again.

use i_slint_core::graphics::{DiscardableImage, Image, Pixels, SharedImageBuffer};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// Pictures nobody shows are kept up to this many bytes, unless the application says otherwise.
const BUDGET: usize = 24 << 20;

std::thread_local! {
    static CURRENT_BUDGET: Cell<usize> = const { Cell::new(BUDGET) };
}

/// How many bytes of textures to keep for pictures that nobody shows now.
pub fn set_texture_budget(bytes: usize) {
    CURRENT_BUDGET.set(bytes);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Buffer(usize, usize),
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
    entries: HashMap<Key, Entry>,
    bytes: usize,
    clock: u64,
}

impl Inner {
    fn get(&mut self, key: Key) -> Option<skia_safe::Image> {
        self.clock += 1;
        let entry = self.entries.get_mut(&key)?;
        entry.used = self.clock;
        Some(entry.image.clone())
    }

    fn insert(&mut self, key: Key, owner: Owner, image: skia_safe::Image, bytes: usize) {
        self.bytes += bytes;
        self.entries.insert(key, Entry { owner, image, bytes, used: self.clock });
        while self.bytes > CURRENT_BUDGET.get() && self.entries.len() > 1 {
            let oldest = *self.entries.iter().min_by_key(|(_, entry)| entry.used).unwrap().0;
            self.bytes -= self.entries.remove(&oldest).unwrap().bytes;
        }
    }
}

#[derive(Default)]
pub struct TextureCache {
    inner: RefCell<Inner>,
    /// All textures are gone, and the frame that shows the window again was not drawn yet.
    was_lost: Cell<bool>,
}

fn pixels(buffer: &SharedImageBuffer) -> Option<&[u8]> {
    match buffer {
        SharedImageBuffer::RGB8(pixels) => Some(pixels.as_bytes()),
        SharedImageBuffer::RGBA8(pixels) | SharedImageBuffer::RGBA8Premultiplied(pixels) => {
            Some(pixels.as_bytes())
        }
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

impl TextureCache {
    pub fn get_or_insert(
        &self,
        buffer: &SharedImageBuffer,
        upload: impl FnOnce() -> Option<skia_safe::Image>,
    ) -> Option<skia_safe::Image> {
        let Some(pixels) = pixels(buffer) else { return upload() };
        let (key, bytes) = (Key::Buffer(pixels.as_ptr() as usize, pixels.len()), pixels.len());
        let mut inner = self.inner.borrow_mut();
        if let Some(image) = inner.get(key) {
            return Some(image);
        }
        let image = upload()?;
        inner.insert(key, Owner::Buffer { _buffer: buffer.clone() }, image.clone(), bytes);
        Some(image)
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
        self.was_lost.set(true);
    }

    pub fn frame_is_drawn(&self) {
        self.was_lost.set(false);
    }
}
