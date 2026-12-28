//! Звук декодируется заранее в своём потоке, а аудиопоток только забирает готовые сэмплы:
//! когда процессор занят, декодер и эквалайзер не успевали внутри колбэка, и звук хрипел (#47).

use rodio::source::SeekError;
use rodio::Source;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::Resampler as _;
use rubato::{Async, FixedAsync, Indexing, SincInterpolationParameters, WindowFunction};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use super::ring::{ring, Consumer, Producer};

/// Сэмплов в одной порции.
const CHUNK: usize = 1024;
/// Сколько звука держать готовым: система придерживает фоновые потоки и сеть.
const AHEAD: Duration = Duration::from_secs(2);
/// Сколько звуковой поток ждёт опоздавшую порцию, прежде чем уйти в тишину и копить запас.
const GRACE: Duration = Duration::from_millis(50);
/// Как часто он в это время проверяет буфер.
const POLL: Duration = Duration::from_millis(1);
/// Дольше этого декодер не спит, даже если его забыли разбудить: запаса хватает с избытком.
const NAP: Duration = Duration::from_millis(500);

#[derive(Default)]
struct Shared {
    /// Растёт при каждой перемотке: записанное до неё выбрасывается.
    gen: AtomicU64,
    closed: AtomicBool,
    /// Последняя перемотка, которую декодер заметил, и место, с которого пошёл звук после неё.
    started: AtomicU64,
    started_at: AtomicUsize,
    /// Номер перемотки, после которой источник дочитан до конца, плюс один.
    drained: AtomicU64,
    /// Декодер спит: буфер полон. Будят его, когда освободится половина, а не на каждую порцию.
    napping: AtomicBool,
}

impl Shared {
    fn gen(&self) -> u64 {
        self.gen.load(Ordering::SeqCst)
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn is_drained(&self, gen: u64) -> bool {
        self.drained.load(Ordering::SeqCst) == gen + 1
    }

    fn nap(&self, ring: &Producer, gen: u64) {
        self.napping.store(true, Ordering::SeqCst);
        // Место могло освободиться до того, как читатель увидел флаг.
        if ring.free() < ring.capacity() / 2 && self.gen() == gen && !self.is_closed() {
            thread::park_timeout(NAP);
        }
        self.napping.store(false, Ordering::SeqCst);
    }
}

/// Сколько тишины вставлено вместо опоздавшего звука. Для rodio это такие же сэмплы, и без
/// поправки позиция трека убегала бы вперёд.
#[derive(Default)]
pub struct Gap {
    nanos: AtomicU64,
}

impl Gap {
    pub fn length(&self) -> Duration {
        Duration::from_nanos(self.nanos.load(Ordering::Relaxed))
    }
}

/// Что нашлось в буфере.
enum Next {
    /// Порция лежит в `chunk`.
    Ready,
    Late,
    End,
}

pub struct Ahead<S> {
    resampler: Arc<Mutex<Resampler<S>>>,
    shared: Arc<Shared>,
    ring: Consumer,
    worker: Thread,
    /// Перемотка, звук после которой сейчас читается.
    gen: u64,
    chunk: Vec<f32>,
    at: usize,
    /// Размер порции: целое число кадров.
    portion: usize,
    ended: bool,
    /// Запас кончился: играет тишина, пока он не наберётся целиком.
    refilling: bool,
    /// Сколько сэмплов составляют полный запас.
    full: usize,
    /// Сколько сэмплов тишины осталось до конца кадра: каналы не должны поменяться местами.
    silence: u16,
    silent_frames: u64,
    gap: Arc<Gap>,
    grace: Duration,
    channels: u16,
    rate: u32,
    total: Option<Duration>,
}

/// Поток декодера: держит буфер полным, пока источник не закроют.
fn decode<S: Source<Item = f32>>(resampler: &Mutex<Resampler<S>>, shared: &Shared, mut ring: Producer, portion: usize) {
    let mut samples = Vec::with_capacity(portion);
    let mut started = 0;
    while !shared.is_closed() {
        let gen = {
            let mut resampler = resampler.lock().unwrap();
            samples.clear();
            samples.extend(resampler.by_ref().take(portion));
            shared.gen()
        };
        if gen != started {
            shared.started_at.store(ring.position(), Ordering::SeqCst);
            shared.started.store(gen, Ordering::SeqCst);
            started = gen;
        }
        if samples.is_empty() {
            shared.drained.store(gen + 1, Ordering::SeqCst);
            // Конец трека: ждём перемотку назад или закрытия.
            while shared.gen() == gen && !shared.is_closed() {
                thread::park_timeout(NAP);
            }
            continue;
        }
        while !ring.push(&samples) && shared.gen() == gen && !shared.is_closed() {
            shared.nap(&ring, gen);
        }
    }
}

impl<S: Source<Item = f32> + Send + 'static> Ahead<S> {
    pub fn new(inner: S, output_rate: u32, gap: Arc<Gap>) -> Self {
        Self::with_grace(inner, output_rate, gap, GRACE)
    }

    fn with_grace(inner: S, output_rate: u32, gap: Arc<Gap>, grace: Duration) -> Self {
        let (channels, total) = (inner.channels(), inner.total_duration());
        let frame = usize::from(channels.max(1));
        let portion = (CHUNK / frame).max(1) * frame;
        let full = (output_rate as usize * frame * AHEAD.as_millis() as usize / 1000).max(2 * portion);
        let (producer, consumer) = ring(full + portion);
        // Очередь rodio делит бесконечный источник на короткие кадры. Пересчитываем
        // частоту до очереди, чтобы микшер не сбрасывал фазу на каждой границе.
        let resampler = Arc::new(Mutex::new(Resampler::new(inner, output_rate)));
        let shared = Arc::new(Shared::default());
        let (src, sh) = (resampler.clone(), shared.clone());
        let worker = thread::Builder::new()
            .name("decode".into())
            .spawn(move || decode(&src, &sh, producer, portion))
            .expect("decode thread")
            .thread()
            .clone();
        Ahead {
            resampler,
            shared,
            ring: consumer,
            worker,
            gen: 0,
            chunk: Vec::with_capacity(portion),
            at: 0,
            portion,
            ended: false,
            refilling: false,
            full,
            silence: 0,
            silent_frames: 0,
            gap,
            grace,
            channels,
            rate: output_rate,
            total,
        }
    }
}

impl<S> Ahead<S> {
    /// Набран ли запас. Дочитанному треку больше ждать нечего.
    fn refilled(&self) -> bool {
        self.ring.len() >= self.full || self.shared.is_drained(self.shared.gen())
    }

    /// Порция, если она уже есть. После перемотки сначала дожидается, пока декодер её заметит.
    fn take_portion(&mut self) -> Next {
        let gen = self.shared.gen();
        if self.gen != gen {
            if self.shared.started.load(Ordering::SeqCst) != gen {
                return Next::Late;
            }
            self.ring.skip_to(self.shared.started_at.load(Ordering::SeqCst));
            self.gen = gen;
        }
        // До чтения: иначе последняя порция могла бы прийти между чтением и проверкой.
        let drained = self.shared.is_drained(gen);
        self.chunk.resize(self.portion, 0.0);
        let count = self.ring.pop(&mut self.chunk);
        self.chunk.truncate(count);
        self.at = 0;
        if self.shared.napping.load(Ordering::SeqCst) && self.ring.free() >= self.full / 2 {
            self.worker.unpark();
        }
        match (count, drained) {
            (0, true) => Next::End,
            (0, false) => Next::Late,
            _ => Next::Ready,
        }
    }

    /// Следующая порция. Звуковой поток нельзя держать дольше `grace`: пока он стоит,
    /// rodio не может ни остановить трек, ни включить другой.
    fn next_chunk(&mut self) -> Next {
        if self.refilling && !self.refilled() {
            return Next::Late;
        }
        self.refilling = false;
        let mut deadline = None;
        loop {
            let next = self.take_portion();
            if !matches!(next, Next::Late) {
                return next;
            }
            let now = Instant::now();
            if now >= *deadline.get_or_insert(now + self.grace) {
                self.refilling = true;
                return Next::Late;
            }
            thread::sleep(POLL);
        }
    }

    /// Начать кадр тишины и учесть его в [`Gap`].
    fn start_silent_frame(&mut self) {
        self.silence = self.channels.max(1);
        self.silent_frames += 1;
        let nanos = u128::from(self.silent_frames) * 1_000_000_000 / u128::from(self.rate.max(1));
        self.gap.nanos.store(nanos as u64, Ordering::Relaxed);
    }
}

impl<S> Drop for Ahead<S> {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.worker.unpark();
    }
}

impl<S> Iterator for Ahead<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.ended { return None; }
        loop {
            if self.silence > 0 {
                self.silence -= 1;
                return Some(0.0);
            }
            if let Some(&x) = self.chunk.get(self.at) {
                self.at += 1;
                return Some(x);
            }
            match self.next_chunk() {
                Next::Ready => {}
                Next::Late => self.start_silent_frame(),
                Next::End => {
                    self.ended = true;
                    return None;
                }
            }
        }
    }
}

impl<S: Source<Item = f32>> Source for Ahead<S> {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let res = {
            let mut resampler = self.resampler.lock().unwrap();
            let res = resampler.seek(pos);
            self.shared.gen.fetch_add(1, Ordering::SeqCst);
            res
        };
        self.chunk.clear();
        self.at = 0;
        self.ended = false;
        self.refilling = false;
        if res.is_ok() {
            self.silence = 0;
            // После удачной перемотки rodio отсчитывает позицию заново.
            self.silent_frames = 0;
            self.gap.nanos.store(0, Ordering::Relaxed);
        }
        self.worker.unpark();
        res
    }
}

/// Сколько кадров входа отдавать sinc за один вызов. Выход короче или длиннее
/// в зависимости от отношения частот.
const INPUT_CHUNK: usize = 256;

/// Оконный sinc. При совпадении частот фильтр не строится и сэмплы идут как есть.
///
/// Задержка фильтра в начале отбрасывается, в конце добирается тишиной, чтобы
/// длина совпала с отношением частот. Перемотка сбрасывает состояние фильтра.
struct Resampler<S> {
    source: S,
    sinc: Option<Async<f32>>,
    input_rate: u32,
    output_rate: u32,
    channels: usize,
    /// Кадров выхода, которые sinc задерживает. Столько первых кадров выбрасываем.
    delay: usize,
    input: Vec<f32>,
    scratch: Vec<f32>,
    output: Vec<f32>,
    pending: Vec<f32>,
    pending_at: usize,
    skip: usize,
    frames_in: usize,
    emitted: usize,
    input_done: bool,
    finished: bool,
    silence_pumps: u8,
}

impl<S: Source<Item = f32>> Resampler<S> {
    fn new(source: S, output_rate: u32) -> Self {
        let channels = usize::from(source.channels());
        let input_rate = source.sample_rate();
        let same = input_rate == output_rate || input_rate == 0 || output_rate == 0 || channels == 0;
        let sinc = if same {
            None
        } else {
            // 128 отсчётов и таблица на 128 долей: для обычного 44.1 → 48 кГц этого
            // достаточно. Таблица — десятки килобайт и живёт, только пока играет трек.
            let params = SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris2);
            Some(
                Async::<f32>::new_sinc(
                    f64::from(output_rate) / f64::from(input_rate),
                    1.0,
                    &params,
                    INPUT_CHUNK,
                    channels,
                    FixedAsync::Input,
                )
                .expect("параметры ресемплера корректны"),
            )
        };
        let delay = sinc.as_ref().map(|sinc| sinc.output_delay()).unwrap_or(0);
        Self {
            source,
            sinc,
            input_rate,
            output_rate,
            channels,
            delay,
            input: Vec::new(),
            scratch: Vec::new(),
            output: Vec::new(),
            pending: Vec::new(),
            pending_at: 0,
            skip: delay,
            frames_in: 0,
            emitted: 0,
            input_done: false,
            finished: false,
            silence_pumps: 0,
        }
    }

    fn seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.source.try_seek(pos)?;
        if let Some(sinc) = self.sinc.as_mut() {
            sinc.reset();
        }
        self.input.clear();
        self.pending.clear();
        self.pending_at = 0;
        self.skip = self.delay;
        self.frames_in = 0;
        self.emitted = 0;
        self.input_done = false;
        self.finished = false;
        self.silence_pumps = 0;
        Ok(())
    }

    fn expected_frames(&self) -> usize {
        if self.input_rate == 0 {
            return 0;
        }
        (self.frames_in as u128 * u128::from(self.output_rate)).div_ceil(u128::from(self.input_rate)) as usize
    }

    fn read_frame(&mut self) -> bool {
        let start = self.input.len();
        for _ in 0..self.channels {
            match self.source.next() {
                Some(sample) => self.input.push(sample),
                None => {
                    self.input.truncate(start);
                    return false;
                }
            }
        }
        self.frames_in += 1;
        true
    }

    /// Один вызов sinc. `partial` — кадры входа, если их меньше порции, или 0, чтобы добрать хвост тишиной.
    fn convert(&mut self, frames: usize, partial: Option<usize>) -> bool {
        let channels = self.channels;
        let out_frames = {
            let Some(sinc) = self.sinc.as_ref() else {
                self.finished = true;
                return false;
            };
            sinc.output_frames_next()
        };
        if out_frames == 0 {
            self.finished = true;
            return false;
        }
        let mut input_buf = std::mem::take(&mut self.scratch);
        input_buf.clear();
        input_buf.extend_from_slice(&self.input[..frames * channels]);
        let mut output_buf = std::mem::take(&mut self.output);
        output_buf.resize(out_frames * channels, 0.0);
        let indexing = Indexing { partial_len: partial, ..Indexing::default() };
        let result = {
            let sinc = self.sinc.as_mut().expect("фильтр уже построен");
            let input = InterleavedSlice::new(&input_buf, channels, frames).expect("вход ресемплера");
            let mut output =
                InterleavedSlice::new_mut(&mut output_buf, channels, out_frames).expect("выход ресемплера");
            sinc.process_into_buffer(&input, &mut output, Some(&indexing))
        };
        self.scratch = input_buf;
        self.output = output_buf;
        let (consumed, written) = match result {
            Ok(counts) => counts,
            Err(error) => {
                crate::config::log(format!("ресемплер: {error}"));
                self.finished = true;
                return false;
            }
        };
        let drop_samples = consumed * channels;
        if drop_samples >= self.input.len() {
            self.input.clear();
        } else {
            self.input.drain(..drop_samples);
        }
        self.enqueue(written);
        if written == 0 && consumed == 0 {
            self.finished = true;
            return false;
        }
        true
    }

    fn enqueue(&mut self, written: usize) {
        let channels = self.channels;
        for frame in 0..written {
            if self.skip > 0 {
                self.skip -= 1;
                continue;
            }
            if self.input_done && self.emitted >= self.expected_frames() {
                self.finished = true;
                return;
            }
            let base = frame * channels;
            for channel in 0..channels {
                self.pending.push(self.output[base + channel]);
            }
            self.emitted += 1;
        }
    }

    fn pump(&mut self) -> bool {
        if self.finished {
            return false;
        }
        let need = match self.sinc.as_ref() {
            Some(sinc) => sinc.input_frames_next(),
            None => {
                self.finished = true;
                return false;
            }
        };
        if need == 0 {
            self.finished = true;
            return false;
        }
        while self.input.len() < need * self.channels && !self.input_done {
            if !self.read_frame() {
                self.input_done = true;
            }
        }
        let ready = self.input.len() / self.channels;
        if ready >= need {
            return self.convert(need, None);
        }
        if ready > 0 {
            return self.convert(ready, Some(ready));
        }
        if self.frames_in == 0 || self.emitted >= self.expected_frames() {
            self.finished = true;
            return false;
        }
        self.silence_pumps += 1;
        if self.silence_pumps > 32 {
            self.finished = true;
            return false;
        }
        self.convert(0, Some(0))
    }
}

impl<S: Source<Item = f32>> Iterator for Resampler<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.sinc.is_none() {
            return self.source.next();
        }
        loop {
            if self.pending_at < self.pending.len() {
                let sample = self.pending[self.pending_at];
                self.pending_at += 1;
                if self.pending_at == self.pending.len() {
                    self.pending.clear();
                    self.pending_at = 0;
                }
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
    use std::sync::mpsc;

    /// Тест читает быстрее, чем играет музыка: вместо тишины ждёт данные сколько нужно.
    fn patient<S: Source<Item = f32> + Send + 'static>(inner: S, rate: u32) -> Ahead<S> {
        Ahead::with_grace(inner, rate, Arc::default(), Duration::from_secs(20))
    }

    fn stereo_ramp() -> rodio::buffer::SamplesBuffer<f32> {
        let samples: Vec<_> = (0..4096).flat_map(|frame| {
            let value = frame as f32 / 4096.0;
            [value, -value]
        }).collect();
        rodio::buffer::SamplesBuffer::new(2, 44_100, samples)
    }

    #[test]
    fn resampling_preserves_duration_and_continuity_through_the_queue() {
        for rate in [192_000, 48_000, 44_100, 32_000] {
            let (input, mut queue) = rodio::queue::queue(false);
            input.append(patient(stereo_ramp(), rate));
            // Очередь забирает первый кадр, пока сообщаются параметры источника.
            let first = queue.next().unwrap();
            let second = queue.next().unwrap();
            assert!((first + second).abs() < 1e-4, "каналы разъехались при {rate} Гц");
            if rate == 44_100 {
                assert_eq!(first, 0.0);
                assert_eq!(second, 0.0);
            } else {
                // Рампа начинается с нуля, после среза задержки sinc первые сэмплы рядом с нулём.
                assert!(first.abs() < 1e-2 && second.abs() < 1e-2, "{first} {second} при {rate} Гц");
            }

            let mut output = rodio::source::UniformSourceIterator::<_, f32>::new(queue, 2, rate);
            // Читаем по одному сэмплу, как в микшере: size_hint в rodio 0.20
            // для пустого буфера посреди стереокадра возвращает неверную оценку.
            let played: Vec<_> = std::iter::from_fn(|| output.next()).collect();
            let expected = ((4096 * rate as usize).div_ceil(44_100) - 1) * 2;
            assert_eq!(played.len(), expected, "длительность при {rate} Гц");
            let (frames, rest) = played.as_chunks::<2>();
            assert!(rest.is_empty(), "оборванный кадр при {rate} Гц");
            let slope = 44_100.0 / rate as f32 / 4096.0;
            // У краёв sinc видит тишину за пределами рампы и слегка звенит. Середина должна идти ровно.
            let start = if rate == 44_100 { 0 } else { frames.len() / 10 };
            let end = if rate == 44_100 { frames.len() } else { frames.len() * 9 / 10 };
            for (previous, next) in frames[start..end].windows(2).map(|pair| (&pair[0], &pair[1])) {
                let step = slope * if rate == 44_100 { 1.0 } else { 3.0 } + 1e-4;
                assert!((next[0] - previous[0]).abs() < step, "разрыв при {rate} Гц");
                assert!((next[0] + next[1]).abs() < 1e-5, "каналы при {rate} Гц");
            }
            if rate == 44_100 {
                for (index, frame) in frames.iter().enumerate() {
                    let value = (index + 1) as f32 / 4096.0;
                    assert_eq!(frame[0], value);
                    assert_eq!(frame[1], -value);
                }
            }
        }
    }

    #[test]
    fn resampling_starts_at_the_new_position_after_seek() {
        // Та же частота: фильтр не строится, позиция попадает в тот же сэмпл.
        let mut source = patient(stereo_ramp(), 44_100);
        assert!(source.by_ref().nth(1257).is_some());
        source.try_seek(Duration::from_millis(20)).unwrap();
        let frame = 882.0 / 4096.0;
        assert_eq!(source.next(), Some(frame));
        assert_eq!(source.next(), Some(-frame));
        assert!((source.next().unwrap() - 883.0 / 4096.0).abs() < 1e-6);

        // Полсекунды тишины, потом полсекунды постоянного уровня.
        // Перемотка обязана сбросить фильтр: из «громкой» части назад в тишину.
        let mut samples = Vec::with_capacity(44_100 * 2);
        for frame in 0..44_100 {
            let value = if frame < 22_050 { 0.0 } else { 0.5 };
            samples.extend([value, value]);
        }
        let stepped = rodio::buffer::SamplesBuffer::new(2, 44_100, samples);
        let mut source = patient(stepped, 48_000);
        // Доигрываем до постоянного уровня, затем возвращаемся в тишину.
        assert!(source.by_ref().nth(48_000).is_some());
        source.try_seek(Duration::from_millis(100)).unwrap();
        // Длины фильтра хватает, чтобы хвост прежней позиции затух, а скачок впереди ещё далеко.
        let settled: Vec<f32> = source.by_ref().skip(400).take(2).collect();
        assert!(settled.iter().all(|sample| sample.abs() < 1e-3), "после перемотки в тишину: {settled:?}");
        source.try_seek(Duration::from_millis(600)).unwrap();
        let settled: Vec<f32> = source.by_ref().skip(400).take(2).collect();
        assert!(
            settled.iter().all(|sample| (sample - 0.5).abs() < 1e-2),
            "после перемотки в сигнал: {settled:?}"
        );
    }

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

    #[test]
    fn resampling_a_finished_track_returns_and_seek_can_replay_it() {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let samples = rodio::buffer::SamplesBuffer::new(1, 48_000, vec![0.5f32; 16]);
            let mut src = rodio::source::UniformSourceIterator::<_, f32>::new(patient(samples, 48_000), 1, 48_000);
            assert_eq!(src.by_ref().count(), 16);
            assert_eq!(src.next(), None);
            src.try_seek(Duration::ZERO).unwrap();
            tx.send(src.next()).unwrap();
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Some(0.5));
    }

    /// Источник, который отдаёт сэмплы, только пока их разрешили: как трек, который не успевает докачаться.
    struct Trickle {
        allowed: mpsc::Receiver<usize>,
        left: usize,
        next: f32,
    }

    impl Iterator for Trickle {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            while self.left == 0 {
                self.left = self.allowed.recv().ok()?;
            }
            self.left -= 1;
            self.next += 1.0;
            Some(self.next)
        }
    }

    impl Source for Trickle {
        fn current_frame_len(&self) -> Option<usize> { None }
        fn channels(&self) -> u16 { 2 }
        fn sample_rate(&self) -> u32 { 48_000 }
        fn total_duration(&self) -> Option<Duration> { None }
    }

    #[test]
    fn late_data_gives_silence_then_a_full_refill_without_losing_samples() {
        let (allow, allowed) = mpsc::channel();
        let gap = Arc::new(Gap::default());
        let mut source = Ahead::new(Trickle { allowed, left: 0, next: 0.0 }, 48_000, gap.clone());
        allow.send(CHUNK).unwrap();
        let heard: Vec<f32> = source.by_ref().take(CHUNK).collect();
        assert_eq!((heard[0], heard[CHUNK - 1]), (1.0, CHUNK as f32));

        // Данных нет: ждём не дольше GRACE, дальше тишина без ожидания.
        let started = Instant::now();
        assert!(source.by_ref().take(4800).all(|x| x == 0.0));
        assert!(started.elapsed() < GRACE * 4, "{:?}", started.elapsed());
        assert_eq!(gap.length(), Duration::from_millis(50));

        // Одной порции мало: иначе звук рвался бы на каждой.
        allow.send(CHUNK).unwrap();
        thread::sleep(Duration::from_millis(30));
        assert!(source.by_ref().take(480).all(|x| x == 0.0));

        // Запас набран: музыка идёт дальше с того же сэмпла.
        allow.send(source.full + CHUNK).unwrap();
        while !source.refilled() {
            thread::sleep(Duration::from_millis(1));
        }
        let next: Vec<f32> = source.by_ref().take(4).collect();
        let from = CHUNK as f32;
        assert_eq!(next, [from + 1.0, from + 2.0, from + 3.0, from + 4.0]);
        assert_eq!(gap.length(), Duration::from_millis(55));
    }

    #[test]
    fn short_tail_plays_without_waiting_for_a_full_refill() {
        let (allow, allowed) = mpsc::channel();
        let mut source = Ahead::new(Trickle { allowed, left: 0, next: 0.0 }, 48_000, Arc::default());
        assert_eq!(source.next(), Some(0.0));
        assert_eq!(source.next(), Some(0.0));
        allow.send(4).unwrap();
        drop(allow);
        let started = Instant::now();
        let tail: Vec<f32> = source.by_ref().skip_while(|x| *x == 0.0).collect();
        assert_eq!(tail, [1.0, 2.0, 3.0, 4.0]);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
