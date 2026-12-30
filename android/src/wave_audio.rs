//! Как волна слушает музыку: громкость полос превращается в мягкие движения пятна.

use yamusic_core::audio::tap::{BANDS, TAP};

/// К скольким секундам привыкает волна: движение берётся от обычной громкости трека, и тихая
/// запись двигает пятно так же, как громкая.
const USUAL: f32 = 4.0;
/// Тише этого музыку не усиливаем: в паузах остался бы один шум.
const QUIET: f32 = 0.02;
/// Удар растёт быстро, а гаснет долго. Второе сглаживание убирает углы.
const RISE: f32 = 0.05;
const FALL: f32 = 0.30;
const ROUND: f32 = 0.07;
/// Скорость течения меняется медленнее ударов, иначе пятно бежит рывками.
const FLOW: f32 = 1.0;
/// Когда звук пропал, всё стихает за столько.
const HUSH: f32 = 0.12;
/// Столько звуковой поток может не писать: дальше звука нет, и громкость старая.
const SILENCE: f32 = 0.25;
/// Дыхание на паузе для каждой полосы: обычный уровень, размах и период в секундах. Периоды не
/// кратны друг другу, поэтому узор не повторяется.
const BREATH: [(f32, f32, f32); BANDS] = [(0.26, 0.12, 7.0), (0.20, 0.08, 9.5), (0.14, 0.06, 5.5)];
/// За сколько секунд музыка переходит в дыхание.
const CALM: f32 = 0.8;

/// Какую часть пути к цели пройти за `dt` секунд при постоянной времени `time`.
pub(crate) fn step(dt: f32, time: f32) -> f32 {
    1.0 - (-dt / time).exp()
}

#[derive(Default)]
pub struct AudioMeter {
    writes: u32,
    /// Сколько секунд звуковой поток молчит.
    silent: f32,
    usual: [f32; BANDS],
    swing: [f32; BANDS],
    bands: [f32; BANDS],
    flow: f32,
    /// Сколько секунд волна дышит без музыки.
    breath: f32,
}

impl AudioMeter {
    /// Низ, середина и верх от 0 до 1; ровная музыка держится около половины.
    pub fn sample(&mut self, playing: bool, dt: f32) -> [f32; BANDS] {
        let dt = dt.clamp(0.0, 0.1);
        if !playing {
            self.breathe(dt);
            return self.bands;
        }
        let (writes, levels) = TAP.levels();
        self.silent = if writes == self.writes { self.silent + dt } else { 0.0 };
        self.writes = writes;
        if self.silent > SILENCE {
            self.rest(dt);
        } else {
            self.follow(levels, dt);
        }
        self.bands
    }

    /// Насколько музыка сейчас подгоняет течение, от 0 до 1.
    pub fn flow(&self) -> f32 {
        self.flow
    }

    /// Музыки нет, а волна живёт: полосы медленно поднимаются и опадают, каждая в своём ритме. На
    /// таком движении редкие кадры не видны.
    fn breathe(&mut self, dt: f32) {
        self.breath += dt;
        for (band, (calm, sway, period)) in self.bands.iter_mut().zip(BREATH) {
            let goal = calm + sway * (std::f32::consts::TAU * self.breath / period).sin();
            *band += (goal - *band) * step(dt, CALM);
        }
        self.swing = self.bands;
        self.flow -= self.flow * step(dt, CALM);
    }

    fn rest(&mut self, dt: f32) {
        let keep = 1.0 - step(dt, HUSH);
        for x in self.swing.iter_mut().chain(&mut self.bands).chain([&mut self.flow]) {
            *x = if *x < 1e-4 { 0.0 } else { *x * keep };
        }
    }

    fn follow(&mut self, levels: [f32; BANDS], dt: f32) {
        for (i, level) in levels.into_iter().enumerate() {
            let usual = &mut self.usual[i];
            // Первый звук и есть обычный: иначе начало трека било бы в полную силу.
            *usual = if *usual == 0.0 { level } else { *usual + (level - *usual) * step(dt, USUAL) };
            let goal = (level / (2.0 * usual.max(QUIET))).min(1.0);
            let swing = &mut self.swing[i];
            *swing += (goal - *swing) * step(dt, if goal > *swing { RISE } else { FALL });
            self.bands[i] += (*swing - self.bands[i]) * step(dt, ROUND);
        }
        self.flow += (self.bands[0] - self.flow) * step(dt, FLOW);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f32 = 1.0 / 60.0;

    /// Низ за десять секунд музыки, где бочка бьёт дважды в секунду.
    fn beats(loudness: f32) -> Vec<f32> {
        let mut meter = AudioMeter::default();
        (0..600).map(|frame| {
            let since = (frame % 30) as f32 * FRAME;
            meter.follow([loudness * (0.3 + 0.7 * (-since * 10.0).exp()); BANDS], FRAME);
            meter.bands[0]
        }).skip(300).collect()
    }

    #[test]
    fn a_beat_swells_and_falls_once_without_jumps() {
        let low = beats(0.4);
        let steps: Vec<f32> = low.windows(2).map(|w| w[1] - w[0]).collect();
        let turns = steps.windows(2).filter(|w| w[0] * w[1] < 0.0).count();
        assert!((18..=20).contains(&turns), "десять ударов, а разворотов {turns}");
        let biggest = steps.iter().fold(0.0f32, |most, step| most.max(step.abs()));
        let (least, most) = low.iter().fold((1.0f32, 0.0f32), |(a, b), x| (a.min(*x), b.max(*x)));
        assert!(biggest < 0.06 && most - least > 0.1, "скачок {biggest}, размах {least}..{most}");
    }

    #[test]
    fn a_quiet_record_moves_the_wave_as_a_loud_one() {
        let furthest = beats(0.8).iter().zip(beats(0.2)).fold(0.0f32, |far, (a, b)| far.max((a - b).abs()));
        assert!(furthest < 0.01, "{furthest}");
    }

    #[test]
    fn on_pause_the_wave_breathes_slowly_and_never_stops() {
        let mut meter = AudioMeter::default();
        meter.follow([1.0; BANDS], 0.1);
        // На 20 кадрах в секунду, как в самом экономном режиме.
        let low: Vec<f32> = (0..1200).map(|_| meter.sample(false, 0.05)[0]).skip(100).collect();
        let biggest = low.windows(2).fold(0.0f32, |most, w| most.max((w[1] - w[0]).abs()));
        let (least, most) = low.iter().fold((1.0f32, 0.0f32), |(a, b), x| (a.min(*x), b.max(*x)));
        assert!(biggest < 0.006, "шаг за кадр {biggest}");
        assert!(least > 0.05 && most < 0.5 && most - least > 0.1, "{least}..{most}");
        assert!(meter.flow() < 0.01);
    }

    #[test]
    fn silence_calms_the_wave_down() {
        let mut meter = AudioMeter::default();
        meter.follow([0.5; BANDS], 0.1);
        (0..120).for_each(|_| meter.rest(FRAME));
        assert_eq!((meter.bands, meter.flow()), ([0.0; BANDS], 0.0));
    }
}
