//! Громкость музыки по полосам для волны на экране. Считает её звуковой поток по всем сэмплам:
//! окно, которое берёт на кадр несколько сэмплов, ловило бы не громкость, а случайное место
//! колебания, и волна дёргалась бы невпопад.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Низ, середина и верх.
pub const BANDS: usize = 3;
/// Где кончается низ и где начинается верх, Гц.
const EDGES: [f32; 2] = [150.0, 2000.0];
/// За столько секунд сглаживается громкость: отдельные колебания баса уже не видны, удары видны.
const SMOOTH: f32 = 0.05;

pub struct Tap {
    on: AtomicBool,
    levels: [AtomicU32; BANDS],
    /// Сколько раз звуковой поток писал: не растёт, значит, звук не идёт и громкость старая.
    writes: AtomicU32,
}

pub static TAP: Tap = Tap { on: AtomicBool::new(false), levels: [const { AtomicU32::new(0) }; BANDS], writes: AtomicU32::new(0) };

impl Tap {
    pub fn listen(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    /// Счётчик записей и громкость полос, от 0 до 1.
    pub fn levels(&self) -> (u32, [f32; BANDS]) {
        let levels = std::array::from_fn(|i| f32::from_bits(self.levels[i].load(Ordering::Relaxed)));
        (self.writes.load(Ordering::Relaxed), levels)
    }
}

/// Счёт громкости в звуковом потоке.
pub(super) struct Meter {
    rate: f32,
    /// Доли, на которые фильтры за сэмпл подходят к нему.
    steps: [f32; 2],
    /// Звук ниже каждой из границ [`EDGES`].
    below: [f32; 2],
    /// Средний квадрат каждой полосы.
    power: [f32; BANDS],
}

impl Meter {
    pub(super) fn new(rate: u32) -> Self {
        let rate = rate.max(1) as f32;
        let steps = EDGES.map(|edge| 1.0 - (-std::f32::consts::TAU * edge / rate).exp());
        Self { rate, steps, below: [0.0; 2], power: [0.0; BANDS] }
    }

    /// Послушать порцию, если волну сейчас видно.
    pub(super) fn hear(&mut self, sound: &[f32], channels: usize) {
        if !TAP.on.load(Ordering::Relaxed) || sound.is_empty() {
            return;
        }
        let levels = self.measure(sound, channels);
        for (to, level) in TAP.levels.iter().zip(levels) {
            to.store(level.to_bits(), Ordering::Relaxed);
        }
        TAP.writes.fetch_add(1, Ordering::Relaxed);
    }

    fn measure(&mut self, sound: &[f32], channels: usize) -> [f32; BANDS] {
        let ([low_step, mid_step], [mut low, mut mid]) = (self.steps, self.below);
        let share = 1.0 / channels as f32;
        let mut sums = [0.0f32; BANDS];
        for frame in sound.chunks_exact(channels) {
            let mono = frame.iter().sum::<f32>() * share;
            low += low_step * (mono - low);
            mid += mid_step * (mono - mid);
            for (sum, band) in sums.iter_mut().zip([low, mid - low, mono - mid]) {
                *sum += band * band;
            }
        }
        let frames = (sound.len() / channels).max(1) as f32;
        let keep = (-frames / (self.rate * SMOOTH)).exp();
        let power = std::array::from_fn(|i| sums[i] / frames + (self.power[i] - sums[i] / frames) * keep);
        // Испорченный сэмпл остался бы в фильтрах навсегда.
        let is_sound = power.iter().chain([&low, &mid]).all(|x: &f32| x.is_finite());
        (self.below, self.power) = if is_sound { ([low, mid], power) } else { ([0.0; 2], [0.0; BANDS]) };
        self.power.map(|power| power.sqrt().min(1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// Громкость после каждой порции по 4 мс, как её отдаёт звуковая карта.
    fn levels_of(sound: impl Fn(f32) -> f32) -> Vec<[f32; BANDS]> {
        let mut meter = Meter::new(RATE);
        (0..250).map(|part| {
            let frames: Vec<f32> = (0..192).flat_map(|i| [sound((part * 192 + i) as f32 / RATE as f32); 2]).collect();
            meter.measure(&frames, 2)
        }).collect()
    }

    fn tone(hz: f32) -> impl Fn(f32) -> f32 {
        move |t| 0.5 * (std::f32::consts::TAU * hz * t).sin()
    }

    #[test]
    fn an_even_bass_has_an_even_level() {
        let settled = &levels_of(tone(60.0))[100..];
        let (least, most) = settled.iter().fold((1.0f32, 0.0f32), |(a, b), l| (a.min(l[0]), b.max(l[0])));
        assert!(least > 0.25 && most / least < 1.1, "{least}..{most}");
    }

    #[test]
    fn each_tone_is_heard_in_its_band() {
        for (hz, band) in [(50.0, 0), (600.0, 1), (9000.0, 2)] {
            let last = *levels_of(tone(hz)).last().unwrap();
            assert!((0..BANDS).all(|i| i == band || last[i] < last[band] * 0.6), "{hz} Гц: {last:?}");
        }
    }

    #[test]
    fn a_broken_sample_is_forgotten() {
        let mut meter = Meter::new(RATE);
        assert_eq!(meter.measure(&[f32::NAN; 4], 2), [0.0; BANDS]);
        assert!(meter.measure(&[0.5; 400], 2)[0] > 0.0);
    }
}
