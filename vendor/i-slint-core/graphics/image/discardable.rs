// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Pictures that live in the memory of the GPU. Their pixels go away once uploaded, and are made
//! again when the GPU has lost them.

use super::{
    Image, ImageCacheKey, ImageInner, IntSize, OpaqueImage, OpaqueImageVTable, Rgba8Pixel,
    SharedPixelBuffer,
};
use crate::properties::Property;
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::sync::Arc;
use core::cell::{Cell, RefCell};
use core::pin::Pin;

/// Pixels as the application makes them.
pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;
/// Makes the same pixels every time, on any thread.
pub type Maker = Arc<dyn Fn() -> Option<Pixels> + Send + Sync>;

/// See the module.
pub struct DiscardableImage {
    size: IntSize,
    make: Maker,
    pixels: RefCell<Option<Pixels>>,
    /// How many textures of it there are: every window keeps its own.
    uploads: Cell<u32>,
    /// A renderer has taken the pixels, maybe into a cache that does not count its textures.
    was_consumed: Cell<bool>,
    is_asked_for: Cell<bool>,
    /// Changes when pixels arrive: who drew nothing for the lack of them draws again.
    arrivals: Pin<Box<Property<u32>>>,
}

impl OpaqueImage for DiscardableImage {
    fn size(&self) -> IntSize {
        self.size
    }

    fn cache_key(&self) -> ImageCacheKey {
        ImageCacheKey::Invalid
    }
}

crate::thread_local! {
    static REMAKER: RefCell<Option<Rc<dyn Fn(Image)>>> = const { RefCell::new(None) }
}

/// Who runs [`DiscardableImage::maker`] on another thread and hands the result to
/// [`DiscardableImage::put`]. Called while a frame is drawn, once per picture.
pub fn set_image_remaker(remaker: impl Fn(Image) + 'static) {
    REMAKER.with(|r| *r.borrow_mut() = Some(Rc::new(remaker)));
}

impl DiscardableImage {
    /// An image that shows `pixels`, and what `make` returns once those are gone.
    pub fn image(pixels: Pixels, make: Maker) -> Image {
        let picture = Self {
            size: pixels.size(),
            make,
            pixels: RefCell::new(Some(pixels)),
            uploads: Cell::new(0),
            was_consumed: Cell::new(false),
            is_asked_for: Cell::new(false),
            arrivals: Box::pin(Property::new(0)),
        };
        Image(ImageInner::BackendStorage(vtable::VRc::into_dyn(vtable::VRc::new(picture))))
    }

    /// The picture inside of `image`, if it is of this kind.
    pub fn of(image: &Image) -> Option<vtable::VRc<OpaqueImageVTable, Self>> {
        let ImageInner::BackendStorage(storage) = &image.0 else { return None };
        vtable::VRc::downcast::<Self>(storage)
    }

    /// What makes the pixels again.
    pub fn maker(&self) -> Maker {
        self.make.clone()
    }

    /// The pixels, made anew on this thread if they are gone.
    pub fn pixels(&self) -> Option<Pixels> {
        self.pixels.borrow().clone().or_else(|| (self.make)())
    }

    /// Returns currently cached pixels without invoking [`Self::maker`].
    pub fn cached_pixels(&self) -> Option<Pixels> {
        self.pixels.borrow().clone()
    }

    /// For a snapshot: the pixels, made anew only if they have already been on the screen. It must
    /// not wait for a picture the window itself does not show yet.
    pub fn snapshot_pixels(&self) -> Option<Pixels> {
        self.cached_pixels().or_else(|| {
            if self.is_uploaded() || self.was_consumed.get() { (self.make)() } else { None }
        })
    }

    /// Takes already decoded pixels without running [`Self::maker`].
    pub fn take_cached_pixels(&self) -> Option<Pixels> {
        self.pixels.borrow_mut().take()
    }

    /// Subscribes the active property tracker to pixel arrivals.
    pub fn track_arrivals(&self) {
        self.arrivals.as_ref().register_as_new_dependency();
    }

    /// For the renderer that uploads them. Without them it draws nothing, and draws again once
    /// they are made.
    pub fn take_pixels(&self, image: &Image) -> Option<Pixels> {
        self.arrivals.as_ref().register_as_new_dependency();
        let mut pixels = self.pixels.borrow_mut().take();
        if pixels.is_none() && !self.is_asked_for.replace(true) {
            let remaker = REMAKER.with(|r| r.borrow().clone());
            match remaker {
                Some(remaker) => remaker(image.clone()),
                None => {
                    self.is_asked_for.set(false);
                    pixels = (self.make)();
                }
            }
        }
        if pixels.is_some() {
            self.was_consumed.set(true);
        }
        pixels
    }

    /// Pixels asked for by [`Self::take_pixels`]; `None` when they could not be made.
    pub fn put(&self, pixels: Option<Pixels>) {
        self.is_asked_for.set(false);
        if pixels.is_some() {
            *self.pixels.borrow_mut() = pixels;
            self.arrivals.as_ref().set(self.arrivals.as_ref().get().wrapping_add(1));
        }
    }

    /// Nobody looks at the picture now: the pixels that were not uploaded may go as well.
    pub fn discard(&self) {
        self.pixels.borrow_mut().take();
    }

    /// For the renderer: it has made a texture of the picture.
    pub fn add_upload(&self) {
        self.uploads.set(self.uploads.get().saturating_add(1));
        self.was_consumed.set(true);
    }

    /// For the renderer: it has dropped a texture counted by [`Self::add_upload`].
    pub fn remove_upload(&self) {
        self.uploads.set(self.uploads.get().saturating_sub(1));
    }

    /// Whether any window currently holds an uploaded texture for this picture.
    pub fn is_uploaded(&self) -> bool {
        self.uploads.get() > 0
    }

    /// Whether it can be drawn at once.
    pub fn is_ready(&self) -> bool {
        self.is_uploaded() || self.pixels.borrow().is_some()
    }
}
