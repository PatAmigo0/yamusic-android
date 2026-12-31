//! Эквалайзер из «Настроек звука»: предусиление и 10 пиковых фильтров ±12 дБ.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

pub const FREQS: [f32; 10] = [60.0, 170.0, 310.0, 600.0, 1000.0, 3000.0, 6000.0, 12000.0, 14000.0, 16000.0];

/// Пресеты в порядке выпадающего списка. Первый: «Своя настройка».
pub const PRESETS: [(&str, [f32; 10]); 19] = [
    (tr_later!("Своя настройка"), [0.0; 10]),
    (tr_later!("По умолчанию"), [0.0; 10]),
    (tr_later!("Классическая музыка"), [-0.5, -0.5, -0.5, -0.5, -0.5, -0.5, -3.5, -3.5, -3.5, -4.5]),
    (tr_later!("Клубная музыка"), [-0.5, -0.5, 4.0, 2.5, 2.5, 2.5, 1.5, -0.5, -0.5, -0.5]),
    (tr_later!("Танцевальная музыка"), [4.5, 3.5, 1.0, -0.5, -0.5, -2.5, -3.5, -3.5, -0.5, -0.5]),
    (tr_later!("Усиление НЧ"), [4.0, 4.5, 4.5, 2.5, 0.5, -2.0, -4.0, -5.0, -5.5, -5.5]),
    (tr_later!("Усиление НЧ и ВЧ"), [3.5, 2.5, -0.5, -3.5, -2.0, 0.5, 4.0, 5.5, 6.0, 6.0]),
    (tr_later!("Усиление ВЧ"), [-4.5, -4.5, -4.5, -2.0, 1.0, 5.5, 8.0, 8.0, 8.0, 8.0]),
    (tr_later!("Колонки ноутбука"), [2.0, 5.5, 2.5, -1.5, -1.0, 0.5, 2.0, 4.5, 6.0, 7.0]),
    (tr_later!("Большой зал"), [5.0, 5.0, 2.5, 2.5, -0.5, -2.0, -2.0, -2.0, -0.5, -0.5]),
    (tr_later!("Концерт"), [-2.0, -0.5, 2.0, 2.5, 2.5, 2.5, 2.0, 1.0, 1.0, 1.0]),
    (tr_later!("Вечеринка"), [3.5, 3.5, -0.5, -0.5, -0.5, -0.5, -0.5, -0.5, 3.5, 3.5]),
    (tr_later!("Поп"), [-0.5, 2.0, 3.5, 4.0, 2.5, -0.5, -1.0, -1.0, -0.5, -0.5]),
    (tr_later!("Регги"), [-0.5, -0.5, -0.5, -2.5, -0.5, 3.0, 3.0, -0.5, -0.5, -0.5]),
    (tr_later!("Рок"), [4.0, 2.0, -2.5, -4.0, -1.5, 2.0, 4.0, 5.5, 5.5, 5.5]),
    (tr_later!("Ска"), [-1.0, -2.0, -2.0, -0.5, 2.0, 2.5, 4.0, 4.5, 5.5, 4.5]),
    (tr_later!("Мягкое звучание"), [2.0, 0.5, -0.5, -1.0, -0.5, 2.0, 4.0, 4.5, 5.5, 6.0]),
    (tr_later!("Софт-рок"), [2.0, 2.0, 1.0, -0.5, -2.0, -2.5, -1.5, -0.5, 1.0, 4.0]),
    (tr_later!("Техно"), [4.0, 2.5, -0.5, -2.5, -2.0, -0.5, 4.0, 4.5, 4.5, 4.0]),
];

/// Настройки, общие для UI и аудиопотока.
pub struct EqParams {
    on: AtomicBool,
    preamp: AtomicU32,
    gains: [AtomicU32; 10],
    version: AtomicU64,
}

impl Default for EqParams {
    fn default() -> Self {
        EqParams {
            on: AtomicBool::new(false),
            preamp: AtomicU32::new(1.0f32.to_bits()),
            gains: Default::default(),
            version: AtomicU64::new(1),
        }
    }
}

pub fn clean_preamp(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.5, 1.5) } else { 1.0 }
}

pub fn clean_gain(v: f32) -> f32 {
    if v.is_finite() { v.clamp(-12.0, 12.0) } else { 0.0 }
}

impl EqParams {
    /// `preamp` — множитель громкости 0,5…1,5, `gains` — дБ по полосам.
    pub fn set(&self, on: bool, preamp: f32, gains: &[f32; 10]) {
        self.on.store(on, Ordering::Relaxed);
        self.preamp.store(clean_preamp(preamp).to_bits(), Ordering::Relaxed);
        for (a, &g) in self.gains.iter().zip(gains) {
            a.store(clean_gain(g).to_bits(), Ordering::Relaxed);
        }
        self.version.fetch_add(1, Ordering::Release);
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

#[derive(Clone, Copy)]
struct Peak {
    cos: f32,
    alpha: f32,
}

fn peak(freq: f32, rate: f32) -> Peak {
    let w0 = 2.0 * std::f32::consts::PI * (freq.min(rate * 0.45)) / rate;
    Peak { cos: w0.cos(), alpha: w0.sin() / (2.0 * 1.4) }
}

impl Biquad {
    /// Пиковый фильтр по RBJ Audio EQ Cookbook, добротность 1,4 — примерно октава.
    fn peaking(p: Peak, gain_db: f32) -> Biquad {
        let a = 10f32.powf(gain_db / 40.0);
        let a0 = 1.0 + p.alpha / a;
        Biquad {
            b0: (1.0 + p.alpha * a) / a0,
            b1: -2.0 * p.cos / a0,
            b2: (1.0 - p.alpha * a) / a0,
            a1: -2.0 * p.cos / a0,
            a2: (1.0 - p.alpha / a) / a0,
        }
    }

    /// Стерео: каналы друг от друга не зависят, и процессор считает их одновременно.
    fn run_stereo(&self, sound: &mut [f32], [left, right]: [&mut [f32; 4]; 2]) {
        let Biquad { b0, b1, b2, a1, a2 } = *self;
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::aarch64::*;
            // SAFETY: AArch64 baseline guarantees NEON; every chunk in `as_chunks_mut::<2>()`
            // is two contiguous `f32` samples. Separate mul/add/sub (no FMA) keeps rounding
            // bit-identical to the scalar `run` path.
            unsafe {
                let (vb0, vb1, vb2) = (vdup_n_f32(b0), vdup_n_f32(b1), vdup_n_f32(b2));
                let (va1, va2) = (vdup_n_f32(a1), vdup_n_f32(a2));
                let mut vx1 = vld1_f32([left[0], right[0]].as_ptr());
                let mut vx2 = vld1_f32([left[1], right[1]].as_ptr());
                let mut vy1 = vld1_f32([left[2], right[2]].as_ptr());
                let mut vy2 = vld1_f32([left[3], right[3]].as_ptr());
                for frame in sound.as_chunks_mut::<2>().0 {
                    let vx = vld1_f32(frame.as_ptr());
                    let mut vy = vadd_f32(vmul_f32(vb0, vx), vmul_f32(vb1, vx1));
                    vy = vadd_f32(vy, vmul_f32(vb2, vx2));
                    vy = vsub_f32(vy, vmul_f32(va1, vy1));
                    vy = vsub_f32(vy, vmul_f32(va2, vy2));
                    vst1_f32(frame.as_mut_ptr(), vy);
                    vx2 = vx1;
                    vx1 = vx;
                    vy2 = vy1;
                    vy1 = vy;
                }
                let (mut sx1, mut sx2, mut sy1, mut sy2) = ([0.0f32; 2], [0.0f32; 2], [0.0f32; 2], [0.0f32; 2]);
                vst1_f32(sx1.as_mut_ptr(), vx1);
                vst1_f32(sx2.as_mut_ptr(), vx2);
                vst1_f32(sy1.as_mut_ptr(), vy1);
                vst1_f32(sy2.as_mut_ptr(), vy2);
                *left = [sx1[0], sx2[0], sy1[0], sy2[0]];
                *right = [sx1[1], sx2[1], sy1[1], sy2[1]];
                return;
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let step = |sample: &mut f32, [x1, x2, y1, y2]: [f32; 4]| {
                let x = *sample;
                let y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
                *sample = y;
                [x, x1, y, y1]
            };
            let (mut l, mut r) = (*left, *right);
            for frame in sound.as_chunks_mut::<2>().0 {
                l = step(&mut frame[0], l);
                r = step(&mut frame[1], r);
            }
            (*left, *right) = (l, r);
        }
    }

    /// Каждый `stride`-й сэмпл: один канал порции.
    fn run(&self, sound: &mut [f32], stride: usize, state: &mut [f32; 4]) {
        let Biquad { b0, b1, b2, a1, a2 } = *self;
        let [mut x1, mut x2, mut y1, mut y2] = *state;
        for sample in sound.iter_mut().step_by(stride) {
            let x = *sample;
            let y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
            (x2, x1, y2, y1) = (x1, x, y1, y);
            *sample = y;
        }
        *state = [x1, x2, y1, y2];
    }
}

/// До этого уровня сэмпл не трогаем. Выше мягкая кривая сходится к ±1.
const LIMIT_KNEE: f32 = 0.9;

/// Мягкий порог вместо жёсткого среза. До колена сигнал тот же, дальше производная
/// в колене равна единице и кривая подходит к ±1, без плоской площадки на пике.
fn hold(sample: f32) -> f32 {
    super::limit::soft_limit(sample, LIMIT_KNEE)
}

/// Предусиление меняется, как у оригинала: каждое применение настроек эквалайзера —
/// `preamp.gain.linearRampToValueAtTime(e, currentTime + .3)`. Такая рампа Web Audio идёт не от
/// текущего момента, а от предыдущего события: после паузы в правках громкость почти сразу
/// оказывается у нового значения, а частые правки (ползунок тянут) догоняет с отставанием 0,3 с.
struct Ramp {
    /// Предыдущее событие: кадр и значение. Без кадра — событие было до этого трека, давно.
    from: (Option<u64>, f32),
    /// Запланированные события: кадр, к которому значение должно дойти, и само значение.
    to: VecDeque<(u64, f32)>,
}

impl Ramp {
    fn new(value: f32) -> Ramp {
        Ramp { from: (None, value), to: VecDeque::new() }
    }

    fn schedule(&mut self, now: u64, at: u64, value: f32) {
        let current = self.at(now);
        if self.to.is_empty() {
            if current == value {
                return;
            }
            self.from = (Some(now), current);
        }
        self.to.push_back((at, value));
    }

    fn at(&mut self, frame: u64) -> f32 {
        while let Some(&(t, v)) = self.to.front() {
            if t > frame {
                break;
            }
            self.from = (Some(t), v);
            self.to.pop_front();
        }
        match (self.from, self.to.front()) {
            (_, None) => self.from.1,
            // Предыдущее событие было давно: значение сразу новое.
            ((None, _), Some(&(_, v1))) => v1,
            ((Some(t0), v0), Some(&(t1, v1))) => v0 + (v1 - v0) * (frame - t0) as f32 / (t1 - t0) as f32,
        }
    }
}

/// Одна полоса: усиление в децибелах едет той же рампой 0,3 с, что и предусиление.
/// Коэффициенты считаются заново от текущего значения рампы, а не подменяются скачком.
struct Band {
    peak: Peak,
    gain: Ramp,
    filter: Biquad,
    built: f32,
}

impl Band {
    fn new(freq: f32, rate: f32) -> Band {
        Band {
            peak: peak(freq, rate),
            gain: Ramp::new(0.0),
            filter: Biquad { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 },
            built: 0.0,
        }
    }
}

/// Сколько кадров подряд играет с одними коэффициентами: за 0,7 мс рампа почти не сдвигается.
const STEP: usize = 32;

pub struct Eq {
    params: Arc<EqParams>,
    version: u64,
    on: bool,
    rate: f32,
    preamp: Ramp,
    /// Кадров с начала трека: часы для рамп, перемотка их не двигает.
    frame: u64,
    bands: [Band; 10],
    /// Состояние фильтров: [канал][полоса] = (x1, x2, y1, y2).
    state: Vec<[[f32; 4]; 10]>,
}

impl Eq {
    pub fn new(params: Arc<EqParams>, channels: u16, rate: u32) -> Self {
        let rate = rate.max(8000) as f32;
        let mut eq = Eq {
            params,
            version: 0,
            on: false,
            rate,
            preamp: Ramp::new(1.0),
            frame: 0,
            bands: std::array::from_fn(|i| Band::new(FREQS[i], rate)),
            state: vec![[[0.0; 4]; 10]; usize::from(channels.max(1))],
        };
        eq.refresh();
        // Новый трек начинает с уже установленного значения, с якорем на кадр 0, чтобы
        // первая правка предусиления ехала плавно, как и полосы.
        let preamp = f32::from_bits(eq.params.preamp.load(Ordering::Relaxed));
        eq.preamp = Ramp { from: (Some(eq.frame), preamp), to: VecDeque::new() };
        eq.snap_bands();
        eq
    }

    fn refresh(&mut self) {
        let v = self.params.version.load(Ordering::Acquire);
        if v == self.version {
            return;
        }
        self.version = v;
        let was_on = std::mem::replace(&mut self.on, self.params.on.load(Ordering::Relaxed));
        if self.on && !was_on {
            // В фильтрах остался звук с прошлого раза: первый сэмпл щёлкнул бы.
            self.state.fill([[0.0; 4]; 10]);
        }
        // Оригинал применяет настройки, только пока эквалайзер включён.
        if self.on {
            let at = self.frame + (0.3 * self.rate) as u64;
            let preamp = f32::from_bits(self.params.preamp.load(Ordering::Relaxed));
            self.preamp.schedule(self.frame, at, preamp);
            for (i, band) in self.bands.iter_mut().enumerate() {
                let gain = f32::from_bits(self.params.gains[i].load(Ordering::Relaxed));
                band.gain.schedule(self.frame, at, gain);
            }
        }
    }

    /// Поставить полосы на текущие децибелы. Якорь рампы — этот кадр, поэтому
    /// следующая правка ползунка едет 0,3 с, а не начинается «давним» скачком.
    fn snap_bands(&mut self) {
        for (i, band) in self.bands.iter_mut().enumerate() {
            let gain = f32::from_bits(self.params.gains[i].load(Ordering::Relaxed));
            band.gain = Ramp { from: (Some(self.frame), gain), to: VecDeque::new() };
            band.filter = Biquad::peaking(band.peak, gain);
            band.built = gain;
        }
    }

    fn update_bands(&mut self) {
        for band in &mut self.bands {
            let gain = band.gain.at(self.frame);
            if (gain - band.built).abs() < 1e-3 {
                continue;
            }
            band.filter = Biquad::peaking(band.peak, gain);
            band.built = gain;
        }
    }

    /// Пропустить через фильтры порцию из целых кадров.
    pub fn apply(&mut self, sound: &mut [f32]) {
        self.refresh();
        let channels = self.state.len();
        if !self.on {
            self.frame += (sound.len() / channels) as u64;
            return;
        }
        for part in sound.chunks_mut(channels * STEP) {
            self.update_bands();
            if self.preamp.to.is_empty() {
                let gain = self.preamp.from.1;
                if gain != 1.0 {
                    for x in part.iter_mut() {
                        *x *= gain;
                    }
                }
            } else {
                for (i, frame) in part.chunks_exact_mut(channels).enumerate() {
                    let gain = self.preamp.at(self.frame + i as u64);
                    frame.iter_mut().for_each(|x| *x *= gain);
                }
            }
            if let [left, right] = &mut self.state[..] {
                for (band, state) in self.bands.iter().zip(left.iter_mut().zip(right)) {
                    band.filter.run_stereo(part, state.into());
                }
            } else {
                for (channel, state) in self.state.iter_mut().enumerate() {
                    for (band, state) in self.bands.iter().zip(state) {
                        band.filter.run(&mut part[channel..], channels, state);
                    }
                }
            }
            for chunk in part.chunks_mut(16) {
                if chunk.iter().fold(true, |ok, &x| ok & (x.abs() <= LIMIT_KNEE)) {
                    continue;
                }
                for x in chunk {
                    *x = hold(*x);
                }
            }
            self.frame += (part.len() / channels) as u64;
        }
    }

    /// Трек перемотали: прежний звук в фильтрах лишний.
    pub fn forget(&mut self) {
        self.state.fill([[0.0; 4]; 10]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Моно по одному сэмплу.
    struct Filtered {
        source: std::vec::IntoIter<f32>,
        eq: Eq,
    }

    impl Filtered {
        fn new(params: Arc<EqParams>, samples: Vec<f32>) -> Self {
            Filtered { source: samples.into_iter(), eq: Eq::new(params, 1, 44_100) }
        }
    }

    impl Iterator for Filtered {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            let mut x = [self.source.next()?];
            self.eq.apply(&mut x);
            Some(x[0])
        }
    }

    /// Те же правки, что в OfflineAudioContext Chromium с `linearRampToValueAtTime(v, currentTime + .3)`
    /// (кадр — миллисекунда); ожидаемые значения сняты с него.
    #[test]
    fn preamp_ramp_matches_web_audio() {
        let mut r = Ramp { from: (Some(300), 0.5), to: VecDeque::new() };
        let close = |a: f32, b: f32| (a - b).abs() < 1e-4;
        // Правка через 0,7 с после конца прошлой рампы: сразу 70% пути.
        r.to.push_back((1300, 1.5));
        for (t, v) in [(1000, 1.2), (1100, 1.3), (1300, 1.5), (1990, 1.5)] {
            assert!(close(r.at(t), v), "{t}");
        }
        r.to.push_back((2300, 1.0));
        for (t, v) in [(2000, 1.15), (2150, 1.075), (2300, 1.0)] {
            assert!(close(r.at(t), v), "{t}");
        }
        // Ползунок тянут: правка каждые 20 мс, значение идёт за ними с отставанием 0,3 с.
        for k in 0..10u64 {
            r.to.push_back((3300 + 20 * k, 0.5 + 0.05 * k as f32));
            if k == 0 {
                assert!(close(r.at(3000), 0.65));
            }
        }
        for (t, v) in [(3100, 0.6), (3200, 0.55), (3300, 0.5), (3400, 0.75), (3500, 0.95)] {
            assert!(close(r.at(t), v), "{t}");
        }
        assert!(r.to.is_empty());
    }

    #[test]
    fn new_track_starts_at_current_preamp() {
        let params = Arc::new(EqParams::default());
        params.set(true, 0.5, &[0.0; 10]);
        let mut eq = Eq::new(params.clone(), 2, 44_100);
        assert_eq!(eq.preamp.at(eq.frame), 0.5);
        assert!(eq.preamp.to.is_empty());
        eq.apply(&mut [0.1; 64]);
        // Первая правка после старта трека начинается от текущего кадра, без мгновенного скачка.
        eq.frame = 4_410;
        params.set(true, 1.5, &[0.0; 10]);
        eq.refresh();
        assert_eq!(eq.preamp.at(4_410), 0.5);
        let mid = eq.preamp.at(4_410 + 6_615);
        assert!(mid > 0.9 && mid < 1.1, "expected smooth ramp, got {mid}");
        assert_eq!(eq.preamp.at(4_410 + 13_230), 1.5);
    }

    #[test]
    fn late_eq_edit_ramps_from_current_frame() {
        let params = Arc::new(EqParams::default());
        params.set(true, 1.0, &[0.0; 10]);
        let mut eq = Eq::new(params.clone(), 2, 44_100);
        // 3 минуты воспроизведения до правки ползунка.
        let t = 3 * 60 * 44_100;
        eq.frame = t;
        let mut gains = [0.0; 10];
        gains[3] = 6.0;
        params.set(true, 1.4, &gains);
        eq.refresh();
        assert_eq!(eq.preamp.at(t), 1.0);
        assert_eq!(eq.bands[3].gain.at(t), 0.0);
        // Неизменённые полосы не заводят лишних событий в очереди.
        assert!(eq.bands[0].gain.to.is_empty());
        let half = t + 6_615;
        let mid_preamp = eq.preamp.at(half);
        let mid_band = eq.bands[3].gain.at(half);
        assert!((mid_preamp - 1.2).abs() < 0.02, "got {mid_preamp}");
        assert!((mid_band - 3.0).abs() < 0.1, "got {mid_band}");
        assert_eq!(eq.preamp.at(t + 13_230), 1.4);
        assert_eq!(eq.bands[3].gain.at(t + 13_230), 6.0);
    }

    #[test]
    fn non_finite_eq_params_are_sanitized() {
        let params = Arc::new(EqParams::default());
        params.set(true, f32::INFINITY, &[f32::NAN, f32::NEG_INFINITY, 1e30, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let mut eq = Eq::new(params, 2, 44_100);
        let mut samples = [0.0, 0.25, -0.25, 0.5, 0.0, -0.5, 0.1, -0.1];
        eq.apply(&mut samples);
        assert!(samples.iter().all(|s| s.is_finite()), "{samples:?}");
    }

    #[test]
    fn soft_limit_leaves_the_knee_and_rounds_what_would_have_been_cut() {
        assert_eq!(hold(0.25), 0.25);
        assert_eq!(hold(-0.9), -0.9);
        let rounded = hold(1.2);
        assert!(rounded > LIMIT_KNEE && rounded < 1.0, "{rounded}");
        assert!(hold(-1.2) > -1.0 && hold(-1.2) < -LIMIT_KNEE);
        assert!(hold(6.0) <= 1.0);
        assert!(hold(-6.0) >= -1.0);
    }

    #[test]
    fn disabled_eq_does_not_limit() {
        let params = Arc::new(EqParams::default());
        params.set(false, 1.5, &[12.0; 10]);
        let mut eq = Filtered::new(params, vec![1.2, -1.2]);
        assert_eq!(eq.next(), Some(1.2));
        assert_eq!(eq.next(), Some(-1.2));
    }

    #[test]
    fn enabled_eq_rounds_a_peak_instead_of_flattening_it() {
        let params = Arc::new(EqParams::default());
        params.set(true, 1.5, &[0.0; 10]);
        let rate = 44_100u32;
        let samples: Vec<f32> = (0..rate).map(|n| (std::f32::consts::TAU * 440.0 * n as f32 / rate as f32).sin()).collect();
        let played: Vec<f32> = Filtered::new(params, samples).collect();
        let peak = played.iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        // Жёсткий срез дал бы ровно 1. Мягкий порог остаётся ниже полной шкалы.
        assert!(peak > 0.99 && peak < 1.0, "{peak}");
    }

    #[test]
    fn band_gain_follows_the_preamp_ramp() {
        let params = Arc::new(EqParams::default());
        params.set(true, 1.0, &[0.0; 10]);
        let rate = 44_100u32;
        let samples: Vec<f32> = (0..rate * 2)
            .map(|n| 0.05 * (std::f32::consts::TAU * 1000.0 * n as f32 / rate as f32).sin())
            .collect();
        let mut eq = Filtered::new(params.clone(), samples);
        for _ in 0..rate / 10 {
            eq.next();
        }
        let quiet = peak_of(&mut eq, 200);
        let mut gains = [0.0; 10];
        gains[4] = 12.0;
        params.set(true, 1.0, &gains);
        // Через 46 мс полоса ещё в начале рампы.
        for _ in 0..2048 {
            eq.next();
        }
        let early = peak_of(&mut eq, 100);
        for _ in 0..rate * 4 / 10 {
            eq.next();
        }
        let late = peak_of(&mut eq, 200);
        assert!(early < quiet * 1.8, "рано {early}, было {quiet}");
        assert!(late > quiet * 3.0, "после рампы {late}, было {quiet}");
    }

    fn peak_of(eq: &mut impl Iterator<Item = f32>, n: usize) -> f32 {
        (0..n).filter_map(|_| eq.next()).fold(0.0, |peak, sample| peak.max(sample.abs()))
    }

    /// До бита: своя дорога для стерео не должна менять звук.
    #[test]
    fn stereo_filters_give_exactly_what_each_channel_gives_alone() {
        let filter = Biquad::peaking(peak(600.0, 48_000.0), 5.0);
        let mut both: Vec<f32> = (0..2000).map(|n| 0.4 * (n as f32 * 0.13).sin() + 0.1 * (n as f32 * 1.7).cos()).collect();
        let mut alone = both.clone();
        let (mut l, mut r) = ([0.1, -0.2, 0.3, 0.0], [0.0; 4]);
        let (mut l_alone, mut r_alone) = (l, r);
        filter.run_stereo(&mut both, [&mut l, &mut r]);
        filter.run(&mut alone, 2, &mut l_alone);
        filter.run(&mut alone[1..], 2, &mut r_alone);
        assert_eq!((both, l, r), (alone, l_alone, r_alone));
    }

    #[test]
    fn a_portion_sounds_like_the_same_samples_one_by_one() {
        let params = Arc::new(EqParams::default());
        params.set(true, 0.8, &[4.0, 0.0, -3.0, 0.0, 2.0, 0.0, 0.0, 6.0, 0.0, -6.0]);
        let samples: Vec<f32> = (0..4000).map(|n| 0.3 * (n as f32 * 0.07).sin() + 0.2 * (n as f32 * 0.9).sin()).collect();
        let single: Vec<f32> = Filtered::new(params.clone(), samples.clone()).collect();
        let mut stereo: Vec<f32> = samples.iter().flat_map(|x| [*x, -*x]).collect();
        let mut eq = Eq::new(params, 2, 44_100);
        stereo.chunks_mut(2 * 441).for_each(|part| eq.apply(part));
        for (frame, x) in stereo.chunks(2).zip(&single) {
            assert!((frame[0] - x).abs() < 1e-6 && (frame[1] + x).abs() < 1e-6, "{frame:?} {x}");
        }
    }
}
