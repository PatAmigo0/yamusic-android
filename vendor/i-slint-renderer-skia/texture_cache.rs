// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Textures of pixel buffers, shared by all the items that show the same picture. The item cache
//! keeps one image per item: a row that comes back to the screen would upload its cover again.

use i_slint_core::graphics::SharedImageBuffer;
use std::cell::RefCell;
use std::collections::HashMap;

/// Pictures nobody shows are kept up to this many bytes.
const BUDGET: usize = 24 << 20;

struct Entry {
    /// Keeps the address in the key from being given to another picture.
    _buffer: SharedImageBuffer,
    image: skia_safe::Image,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<(usize, usize), Entry>,
    bytes: usize,
    clock: u64,
}

#[derive(Default)]
pub struct TextureCache(RefCell<Inner>);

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
        let (key, bytes) = ((pixels.as_ptr() as usize, pixels.len()), pixels.len());
        let mut inner = self.0.borrow_mut();
        inner.clock += 1;
        let clock = inner.clock;
        if let Some(entry) = inner.entries.get_mut(&key) {
            entry.used = clock;
            return Some(entry.image.clone());
        }
        let image = upload()?;
        inner.bytes += bytes;
        inner.entries.insert(
            key,
            Entry { _buffer: buffer.clone(), image: image.clone(), bytes, used: clock },
        );
        while inner.bytes > BUDGET && inner.entries.len() > 1 {
            let oldest = *inner.entries.iter().min_by_key(|(_, entry)| entry.used).unwrap().0;
            inner.bytes -= inner.entries.remove(&oldest).unwrap().bytes;
        }
        Some(image)
    }

    pub fn clear(&self) {
        *self.0.borrow_mut() = Default::default();
    }
}
