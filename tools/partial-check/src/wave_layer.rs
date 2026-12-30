//! There are no Android surfaces here: the wave is drawn below the interface, as on old phones.

use std::time::Duration;

pub enum Layer {}

pub fn is_possible() -> bool { false }
pub fn on_refresh(_: Duration, _: impl FnOnce() + 'static) {}
pub fn moved(_: &crate::App, _: f32) {}

impl Layer {
    pub unsafe fn new(_: &glow::Context, _: i32, _: i32) -> Option<Layer> { None }
    pub fn size(&self) -> (i32, i32) { match *self {} }
    pub fn is_current(&self) -> bool { match *self {} }
    pub fn is_shown(&self) -> bool { match *self {} }
    pub fn free_buffer(&self) -> Option<usize> { match *self {} }
    pub fn target(&self, _: usize) -> (glow::Framebuffer, bool) { match *self {} }
    pub fn repaint_whole(&mut self) { match *self {} }
    pub unsafe fn show(&mut self, _: &glow::Context, _: usize, _: i32, _: i32, _: i32) { match *self {} }
    pub fn hide(&mut self) { match *self {} }
    pub unsafe fn destroy(self, _: Option<&glow::Context>) { match self {} }
}
