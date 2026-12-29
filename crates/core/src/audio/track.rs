//! Путь трека до микшера: запас, эквалайзер, затухание.

use rodio::source::SeekError;
use rodio::Source;
use std::sync::Arc;
use std::time::Duration;

use super::ahead::Ahead;
use super::deck::Voice;
use super::eq::{Eq, EqParams};
use super::fade::{Fade, FadeOut};

pub struct Track<S> {
    ready: Ahead<S>,
    eq: Eq,
    fade: Fade,
}

impl<S: Source<Item = f32> + Send> Track<S> {
    /// Эквалайзер стоит после запаса, иначе его правки были бы слышны через две секунды.
    pub fn new(ready: Ahead<S>, eq: Arc<EqParams>, fade_in: Duration, fade_out: Arc<FadeOut>) -> Self {
        let (channels, rate) = (ready.channels(), ready.rate());
        Track { ready, eq: Eq::new(eq, channels, rate), fade: Fade::new(fade_in, fade_out, channels, rate) }
    }
}

impl<S: Source<Item = f32> + Send> Voice for Track<S> {
    fn read(&mut self, out: &mut [f32]) -> usize {
        let count = self.ready.read(out);
        let sound = &mut out[..count];
        self.eq.apply(sound);
        self.fade.apply(sound)
    }

    fn seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.ready.seek(pos)?;
        self.eq.forget();
        self.fade.forget();
        Ok(())
    }

    fn channels(&self) -> u16 {
        self.ready.channels()
    }

    fn rate(&self) -> u32 {
        self.ready.rate()
    }
}
