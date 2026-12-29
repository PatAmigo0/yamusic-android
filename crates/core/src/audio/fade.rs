//! Громкость трека плавно нарастает в начале и плавно уходит по команде: так треки
//! перетекают друг в друга при кроссфейде.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Пульт затухания: живёт у плеера, пока сам трек играет в звуковом потоке.
#[derive(Default)]
pub struct FadeOut {
    ms: AtomicU32,
}

impl FadeOut {
    /// Начать затухание: за `over` трек сойдёт на нет и закончится.
    pub fn start(&self, over: Duration) {
        self.ms.store(over.as_millis().clamp(1, u32::MAX as u128) as u32, Ordering::Relaxed);
    }
}

/// Нарастание в начале трека и затухание по команде [`FadeOut`].
pub struct Fade {
    out: Arc<FadeOut>,
    rate: f32,
    channels: usize,
    gain: f32,
    /// На сколько громкость меняется за кадр.
    step: f32,
    fading_out: bool,
}

impl Fade {
    /// `fade_in` — за сколько громкость дойдёт до полной; ноль — сразу полная.
    pub fn new(fade_in: Duration, out: Arc<FadeOut>, channels: u16, rate: u32) -> Self {
        let mut fade = Fade { out, rate: rate as f32, channels: usize::from(channels.max(1)), gain: 1.0, step: 0.0, fading_out: false };
        fade.step = fade.step_for(fade_in);
        if fade.step > 0.0 {
            fade.gain = 0.0;
        }
        fade
    }

    /// Шаг громкости на кадр, чтобы пройти от 0 до 1 за `over`.
    fn step_for(&self, over: Duration) -> f32 {
        let frames = over.as_secs_f32() * self.rate;
        if frames >= 1.0 { 1.0 / frames } else { 0.0 }
    }

    /// Возвращает, сколько сэмплов порции звучит: после затухания трек кончается.
    pub fn apply(&mut self, sound: &mut [f32]) -> usize {
        if !self.fading_out {
            let ms = self.out.ms.load(Ordering::Relaxed);
            if ms > 0 {
                self.fading_out = true;
                self.step = -self.step_for(Duration::from_millis(ms.into()));
            }
        }
        for (i, frame) in sound.chunks_exact_mut(self.channels).enumerate() {
            if self.step == 0.0 {
                break;
            }
            self.gain = (self.gain + self.step).clamp(0.0, 1.0);
            if self.fading_out && self.gain <= 0.0 {
                return i * self.channels;
            }
            if !self.fading_out && self.gain >= 1.0 {
                self.step = 0.0;
            }
            frame.iter_mut().for_each(|x| *x *= self.gain);
        }
        sound.len()
    }

    /// На новом месте трек звучит в полную силу, а не доигрывает чужое нарастание.
    pub fn forget(&mut self) {
        (self.gain, self.step, self.fading_out) = (1.0, 0.0, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_rises_plays_and_ends_with_the_fade() {
        let out = Arc::new(FadeOut::default());
        let mut fade = Fade::new(Duration::from_millis(100), out.clone(), 2, 1000);
        let mut sound = [1.0; 400];
        assert_eq!(fade.apply(&mut sound), 400);
        assert!(sound[0] < 0.02 && (sound[99] - 0.5).abs() < 0.02 && sound[200..].iter().all(|x| *x == 1.0));
        assert!(sound.chunks(2).all(|frame| frame[0] == frame[1]), "каналы идут вместе");
        out.start(Duration::from_millis(50));
        let mut sound = [1.0; 400];
        let left = fade.apply(&mut sound);
        assert!((98..=100).contains(&left), "{left}");
        assert!(sound[..left].windows(3).all(|w| w[2] <= w[0]));
        assert_eq!(fade.apply(&mut [1.0; 8]), 0, "после затухания тишина");
    }
}
