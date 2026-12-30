// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Color filters of images tinted with one color. An interface has a handful of such colors and
//! dozens of icons, and Skia allocates a filter for each one drawn.

use crate::itemrenderer::to_skia_color;
use i_slint_core::Color;
use skia_safe::ColorFilter;
use std::cell::RefCell;

/// More colors than this at once is an animation: its colors do not come back.
const LIMIT: usize = 16;

#[derive(Default)]
pub struct Tints {
    /// The oldest first.
    filters: RefCell<Vec<(u32, ColorFilter)>>,
}

pub fn filter(color: Color) -> Option<ColorFilter> {
    skia_safe::color_filters::blend(to_skia_color(&color), skia_safe::BlendMode::SrcIn)
}

impl Tints {
    pub fn get(&self, color: Color) -> Option<ColorFilter> {
        let key = color.as_argb_encoded();
        let mut filters = self.filters.borrow_mut();
        if let Some((_, known)) = filters.iter().find(|(k, _)| *k == key) {
            return Some(known.clone());
        }
        let made = filter(color)?;
        if filters.len() == LIMIT {
            filters.remove(0);
        }
        filters.push((key, made.clone()));
        Some(made)
    }

    pub fn clear(&self) {
        self.filters.borrow_mut().clear();
    }
}
