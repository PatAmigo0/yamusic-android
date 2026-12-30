//! Пересчёт частоты файла в частоту устройства оконным sinc.

use rodio::source::SeekError;
use rodio::Source;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Сколько сэмплов входа сворачивает фильтр ради одного на выходе.
const TAPS: usize = 128;
const HALF: usize = TAPS / 2;
/// Сколько кадров входа брать за раз.
const BLOCK: usize = 512;
/// Срез относительно меньшей из двух частот Найквиста. Для квадрата окна Блэкмана — Харриса и
/// [`TAPS`] выше него уже слышны отражения.
const CUTOFF: f64 = 0.894;
/// У частот с общим делителем фаз немного: 160 для 44,1 → 48 кГц. Для странных частот берём
/// ближайшую из стольких.
const MAX_PHASES: usize = 1280;

/// Оконный sinc, посчитанный заранее для каждого положения выхода между сэмплами входа.
///
/// Частоты относятся как целые `up` к `down`, поэтому положений ровно `up` и подбирать
/// промежуточные не нужно.
struct Filter {
    up: usize,
    down: usize,
    phases: usize,
    table: Vec<f32>,
}

/// Кэш таблиц по паре частот: один трек не пересчитывает 80 КБ синусов и косинусов заново.
const FILTER_CACHE: usize = 16;
static FILTERS: Mutex<Vec<((u32, u32), Arc<Filter>)>> = Mutex::new(Vec::new());

impl Filter {
    fn cached(input_rate: u32, output_rate: u32) -> Arc<Self> {
        let key = (input_rate, output_rate);
        if let Some(found) = FILTERS.lock().unwrap().iter().find(|(k, _)| *k == key).map(|(_, f)| f.clone()) {
            return found;
        }
        let built = Arc::new(Self::new(input_rate, output_rate));
        let mut cache = FILTERS.lock().unwrap();
        if let Some(found) = cache.iter().find(|(k, _)| *k == key).map(|(_, f)| f.clone()) {
            return found;
        }
        if cache.len() >= FILTER_CACHE {
            cache.remove(0);
        }
        cache.push((key, built.clone()));
        built
    }

    fn new(input_rate: u32, output_rate: u32) -> Self {
        let gcd = |mut a: u32, mut b: u32| {
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a
        };
        let common = gcd(input_rate, output_rate);
        let (up, down) = ((output_rate / common) as usize, (input_rate / common) as usize);
        let phases = up.min(MAX_PHASES);
        let cutoff = CUTOFF * (f64::from(output_rate) / f64::from(input_rate)).min(1.0);
        let mut table = Vec::with_capacity(phases * TAPS);
        for phase in 0..phases {
            let shift = phase as f64 / phases as f64;
            let taps: Vec<f64> = (0..TAPS)
                .map(|tap| {
                    let at = tap as f64 - (HALF - 1) as f64 - shift;
                    let x = std::f64::consts::PI * at * cutoff;
                    let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                    sinc * window((at + HALF as f64) / TAPS as f64)
                })
                .collect();
            // У каждой фазы усиление ровно единица: иначе тихий тон на частоте повтора фаз.
            let sum: f64 = taps.iter().sum();
            table.extend(taps.iter().map(|tap| (tap / sum) as f32));
        }
        Filter { up, down, phases, table }
    }

    /// Коэффициенты для выхода, который отстоит от сэмпла входа на `at` из `up` долей.
    fn taps(&self, at: usize) -> &[f32; TAPS] {
        let phase = if self.phases == self.up { at } else { at * self.phases / self.up };
        self.table[phase * TAPS..][..TAPS].try_into().expect("таблица из целых строк")
    }
}

/// Квадрат окна Блэкмана — Харриса, `x` от 0 до 1.
fn window(x: f64) -> f64 {
    let angle = std::f64::consts::TAU * x;
    let w = 0.35875 - 0.48829 * angle.cos() + 0.14128 * (2.0 * angle).cos() - 0.01168 * (3.0 * angle).cos();
    w * w
}

/// Свёртка нескольких каналов с одними коэффициентами, их читаем один раз на всех. По шестнадцать
/// сэмплов: складывать дробные числа в другом порядке компилятор сам не станет.
fn dot<const N: usize>(channels: [&[f32; TAPS]; N], taps: &[f32; TAPS]) -> [f32; N] {
    #[cfg(target_arch = "aarch64")]
    return dot_neon(channels, taps);
    #[cfg(not(target_arch = "aarch64"))]
    dot_plain(channels, taps)
}

/// Явными векторами: из общего цикла компилятор собирает пары «левый и правый», а это втрое больше
/// команд. Порядок сложения тот же, что в [`dot_plain`], и ответ совпадает до бита.
#[cfg(target_arch = "aarch64")]
#[inline]
fn dot_neon<const N: usize>(channels: [&[f32; TAPS]; N], taps: &[f32; TAPS]) -> [f32; N] {
    use std::arch::aarch64::*;
    const { assert!(TAPS.is_multiple_of(16)) };
    // SAFETY: NEON есть в каждом ARM64. Читаем по 16 чисел с шагом 16, все массивы длиной `TAPS`.
    unsafe {
        let mut sums = [[vdupq_n_f32(0.0); 4]; N];
        for at in (0..TAPS).step_by(16) {
            let taps = vld1q_f32_x4(taps.as_ptr().add(at));
            for (sums, samples) in sums.iter_mut().zip(channels) {
                let samples = vld1q_f32_x4(samples.as_ptr().add(at));
                sums[0] = vfmaq_f32(sums[0], samples.0, taps.0);
                sums[1] = vfmaq_f32(sums[1], samples.1, taps.1);
                sums[2] = vfmaq_f32(sums[2], samples.2, taps.2);
                sums[3] = vfmaq_f32(sums[3], samples.3, taps.3);
            }
        }
        sums.map(|[a, b, c, d]| vaddvq_f32(vaddq_f32(vaddq_f32(a, b), vaddq_f32(c, d))))
    }
}

#[cfg(any(not(target_arch = "aarch64"), test))]
fn dot_plain<const N: usize>(channels: [&[f32; TAPS]; N], taps: &[f32; TAPS]) -> [f32; N] {
    let mut sums = [[0.0f32; 16]; N];
    for (i, taps) in taps.as_chunks::<16>().0.iter().enumerate() {
        for (sums, samples) in sums.iter_mut().zip(channels) {
            for ((sum, sample), tap) in sums.iter_mut().zip(&samples.as_chunks::<16>().0[i]).zip(taps) {
                // Без FMA в процессоре `mul_add` стал бы вызовом функции.
                *sum = if cfg!(any(target_arch = "aarch64", target_feature = "fma")) {
                    sample.mul_add(*tap, *sum)
                } else {
                    *sum + sample * tap
                };
            }
        }
    }
    sums.map(|s| {
        let [a, b, c, d]: [f32; 4] = std::array::from_fn(|i| (s[i] + s[i + 4]) + (s[i + 8] + s[i + 12]));
        (a + b) + (c + d)
    })
}

/// Кусок канала под фильтром.
fn window_at(line: &[f32], from: usize) -> &[f32; TAPS] {
    line[from..][..TAPS].try_into().expect("окно целиком на входе")
}

/// При совпадении частот фильтр не строится и сэмплы идут как есть. Длина выхода относится к
/// длине входа как частоты, первый сэмпл стоит на месте первого.
pub(super) struct Resampler<S> {
    source: S,
    filter: Option<Arc<Filter>>,
    /// Вход по каналам: сначала полфильтра прошлых сэмплов, в начале и в конце трека это тишина.
    lines: Vec<Vec<f32>>,
    /// Где на входе стоит следующий выход: сэмпл и доля до следующего, из `up`.
    from: usize,
    part: usize,
    ready: Vec<f32>,
    ready_at: usize,
    frames_in: usize,
    frames_out: usize,
    input_done: bool,
}

impl<S: Source<Item = f32>> Resampler<S> {
    pub(super) fn new(source: S, output_rate: u32) -> Self {
        let (channels, input_rate) = (usize::from(source.channels()), source.sample_rate());
        let same = input_rate == output_rate || input_rate == 0 || output_rate == 0 || channels == 0;
        let mut resampler = Self {
            source,
            filter: (!same).then(|| Filter::cached(input_rate, output_rate)),
            lines: vec![Vec::with_capacity(TAPS + 2 * BLOCK); channels],
            from: 0,
            part: 0,
            ready: Vec::new(),
            ready_at: 0,
            frames_in: 0,
            frames_out: 0,
            input_done: false,
        };
        resampler.rewind();
        resampler
    }

    /// Забыть прочитанное: дальше источник читают с нового места.
    fn rewind(&mut self) {
        for line in &mut self.lines {
            line.clear();
            line.resize(HALF - 1, 0.0);
        }
        self.ready.clear();
        (self.from, self.part, self.ready_at, self.frames_in, self.frames_out) = (0, 0, 0, 0, 0);
        self.input_done = false;
    }

    pub(super) fn seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.source.try_seek(pos)?;
        self.rewind();
        Ok(())
    }

    /// Прочитать до `BLOCK` кадров. `false`: трек кончился.
    fn read_block(&mut self) -> bool {
        let [left, right] = &mut self.lines[..] else {
            return (0..BLOCK).all(|_| self.read_frame());
        };
        let start = left.len();
        left.resize(start + BLOCK, 0.0);
        right.resize(start + BLOCK, 0.0);
        let mut read = 0;
        for (left, right) in left[start..].iter_mut().zip(&mut right[start..]) {
            let Some(l) = self.source.next() else { break };
            let Some(r) = self.source.next() else { break };
            (*left, *right) = (l, r);
            read += 1;
        }
        left.truncate(start + read);
        right.truncate(start + read);
        self.frames_in += read;
        read == BLOCK
    }

    /// Прочитать кадр. Оборванный кадр в конце файла не считается.
    fn read_frame(&mut self) -> bool {
        for channel in 0..self.lines.len() {
            let Some(sample) = self.source.next() else {
                for line in &mut self.lines[..channel] {
                    line.pop();
                }
                return false;
            };
            self.lines[channel].push(sample);
        }
        self.frames_in += 1;
        true
    }

    /// Прочитать ещё входа и пересчитать всё, чему его хватает. `false`: трек кончился.
    fn pump(&mut self) -> bool {
        self.ready.clear();
        self.ready_at = 0;
        if self.input_done {
            return false;
        }
        if !self.read_block() {
            self.input_done = true;
            self.lines.iter_mut().for_each(|line| line.resize(line.len() + HALF, 0.0));
        }
        let Some(filter) = self.filter.as_ref() else { return false };
        let (up, down) = (filter.up, filter.down);
        // Шаг один на весь трек: делить на каждом сэмпле незачем.
        let (step, step_part) = (down / up, down % up);
        let have = self.lines[0].len();
        let last = if self.input_done { (self.frames_in * up).div_ceil(down) } else { usize::MAX };
        while self.from + TAPS <= have && self.frames_out < last {
            let taps = filter.taps(self.part);
            match &self.lines[..] {
                [left, right] => self.ready.extend(dot([window_at(left, self.from), window_at(right, self.from)], taps)),
                lines => self.ready.extend(lines.iter().flat_map(|line| dot([window_at(line, self.from)], taps))),
            }
            self.frames_out += 1;
            self.from += step;
            self.part += step_part;
            if self.part >= up {
                self.part -= up;
                self.from += 1;
            }
        }
        // Шаг бывает длиннее остатка входа: тогда начало окна ещё не прочитано.
        let used = self.from.min(have);
        self.lines.iter_mut().for_each(|line| drop(line.drain(..used)));
        self.from -= used;
        true
    }
}

impl<S: Source<Item = f32>> Iterator for Resampler<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.filter.is_none() {
            return self.source.next();
        }
        loop {
            if let Some(&sample) = self.ready.get(self.ready_at) {
                self.ready_at += 1;
                return Some(sample);
            }
            if !self.pump() {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sinc_keeps_a_low_tone_and_rejects_one_above_the_new_nyquist() {
        let kept = play_sine(44_100, 48_000, 1000.0, 8_192);
        let (frames, _) = kept.as_chunks::<2>();
        let middle = &frames[frames.len() / 4..frames.len() * 3 / 4];
        let peak = middle.iter().fold(0.0f32, |peak, frame| peak.max(frame[0].abs()));
        let power = middle.iter().map(|frame| frame[0] * frame[0]).sum::<f32>() / middle.len() as f32;
        assert!((peak - 1.0).abs() < 0.02, "амплитуда 1 кГц: {peak}");
        assert!((power - 0.5).abs() < 0.02, "мощность 1 кГц: {power}");

        // 20 кГц не проходит в 32 кГц (Найквист 16 кГц). Линейный пересчёт оставлял бы громкий алиас.
        let rejected = play_sine(44_100, 32_000, 20_000.0, 8_192);
        let (frames, _) = rejected.as_chunks::<2>();
        let middle = &frames[frames.len() / 4..frames.len() * 3 / 4];
        let peak = middle.iter().fold(0.0f32, |peak, frame| peak.max(frame[0].abs()));
        assert!(peak < 0.01, "алиас 20 кГц: {peak}");
    }

    /// Синус обязан остаться тем же синусом: и громкость, и место каждого сэмпла.
    #[test]
    fn a_tone_lands_exactly_where_it_was() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (22_050, 48_000), (96_000, 48_000), (44_100, 192_000), (32_000, 48_000), (44_099, 48_000)] {
            for freq in [50.0f64, 997.0, 0.35 * f64::from(from.min(to))] {
                let frames = 6000;
                let samples: Vec<f32> = (0..frames).map(|i| (std::f64::consts::TAU * freq * f64::from(i) / f64::from(from)).sin() as f32).collect();
                let out: Vec<f32> = Resampler::new(rodio::buffer::SamplesBuffer::new(1, from, samples), to).collect();
                assert_eq!(out.len(), (frames as usize * to as usize).div_ceil(from as usize), "{from} -> {to}");
                let edge = out.len() / 8;
                let worst = (edge..out.len() - edge)
                    .map(|i| (f64::from(out[i]) - (std::f64::consts::TAU * freq * i as f64 / f64::from(to)).sin()).abs())
                    .fold(0.0, f64::max);
                // У частот без общего делителя фаза берётся ближайшая.
                let limit = if from == 44_099 { 4e-3 } else { 2e-5 };
                assert!(worst < limit, "{from} -> {to}, {freq} Гц: ошибка {worst:e}");
            }
        }
    }

    /// На ARM64 сверяет векторный цикл с обычным.
    #[test]
    fn both_convolutions_agree_to_the_bit() {
        let noise = |seed: u32| -> [f32; TAPS] {
            let mut x = seed;
            std::array::from_fn(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 8) as f32 / 8_388_608.0 - 1.0
            })
        };
        for seed in 0..50 {
            let (left, right, taps) = (noise(seed), noise(seed + 100), noise(seed + 200));
            assert_eq!(dot([&left, &right], &taps), dot_plain([&left, &right], &taps));
        }
    }

    #[test]
    fn a_torn_last_frame_is_dropped_and_an_empty_track_ends() {
        let play = |samples: Vec<f32>| Resampler::new(rodio::buffer::SamplesBuffer::new(2, 44_100, samples), 48_000).count();
        assert_eq!(play(vec![]), 0);
        assert_eq!(play(vec![0.5; 7]), (3usize * 160).div_ceil(147) * 2);
    }

    #[test]
    fn filter_table_is_reused_for_same_rate_pair() {
        let a = Filter::cached(44_100, 48_000);
        let b = Filter::cached(44_100, 48_000);
        assert!(Arc::ptr_eq(&a, &b));
        let fresh = Filter::new(44_100, 48_000);
        assert_eq!(a.table, fresh.table);
    }

    fn play_sine(input_rate: u32, output_rate: u32, freq: f32, frames: usize) -> Vec<f32> {
        let samples: Vec<f32> = (0..frames)
            .flat_map(|frame| {
                let value = (std::f32::consts::TAU * freq * frame as f32 / input_rate as f32).sin();
                [value, -value]
            })
            .collect();
        let source = rodio::buffer::SamplesBuffer::new(2, input_rate, samples);
        Resampler::new(source, output_rate).collect()
    }
}
