//! Звук декодируется заранее в своём потоке, а аудиопоток только забирает готовые сэмплы:
//! когда процессор занят, декодер и эквалайзер не успевали внутри колбэка, и звук хрипел (#47).

use rodio::source::SeekError;
use rodio::Source;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use super::deck::Voice;
use super::resample::Resampler;
use super::ring::{ring, Consumer, Producer};
use super::stream::Interrupt;

/// Сэмплов в одной порции.
const CHUNK: usize = 1024;
/// Сколько звука держать готовым: система придерживает фоновые потоки и сеть.
const AHEAD: Duration = Duration::from_secs(2);
/// Сколько тишины сыграть в ожидании опоздавшей порции, прежде чем копить весь запас заново.
const GRACE: Duration = Duration::from_millis(50);
/// Дольше этого декодер не спит, даже если его забыли разбудить: запаса хватает с избытком.
const NAP: Duration = Duration::from_secs(5);
/// Сколько перемотка ждёт данные. Докачано ли место, плеер проверяет заранее, это на случай ошибки.
const SEEK_WAIT: Duration = Duration::from_millis(300);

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
    /// Перемотка сорвалась: источник стоит неизвестно где, до следующей его не читают.
    lost: AtomicBool,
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

/// Сколько тишины вставлено вместо опоздавшего звука. Для дорожки это такие же сэмплы, и без
/// поправки позиция трека убегала бы вперёд.
#[derive(Default)]
pub struct Gap {
    nanos: AtomicU64,
    /// Прямо сейчас вместо звука тишина.
    open: AtomicBool,
}

impl Gap {
    pub fn length(&self) -> Duration {
        Duration::from_nanos(self.nanos.load(Ordering::Relaxed))
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }
}

/// Что нашлось в буфере.
enum Next {
    /// Столько сэмплов прочитано.
    Ready(usize),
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
    /// Запас кончился: играет тишина, пока он не наберётся целиком.
    refilling: bool,
    /// Сколько сэмплов составляют полный запас.
    full: usize,
    interrupt: Option<Interrupt>,
    silent_frames: u64,
    gap: Arc<Gap>,
    /// Порция опаздывает: с какого времени и сколько кадров тишины уже сыграно.
    late: Option<(Instant, u64)>,
    /// Тест читает быстрее, чем играет музыка: сколько ему ждать данные вместо тишины.
    #[cfg(test)]
    patience: Duration,
    channels: u16,
    rate: u32,
}

/// Поток декодера: держит буфер полным, пока источник не закроют.
fn decode<S: Source<Item = f32>>(resampler: &Mutex<Resampler<S>>, shared: &Shared, mut ring: Producer, portion: usize) {
    let mut samples = Vec::with_capacity(portion);
    let mut started = 0;
    while !shared.is_closed() {
        if shared.lost.load(Ordering::SeqCst) {
            thread::park_timeout(NAP);
            continue;
        }
        let gen = {
            let mut resampler = resampler.lock().unwrap();
            // Поток мог ждать мьютекс во время неудачной перемотки: повторно проверяем `lost` под замком.
            if shared.lost.load(Ordering::SeqCst) {
                drop(resampler);
                thread::park_timeout(NAP);
                continue;
            }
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
    /// Рубильник источника: с ним перемотка и закрытие не ждут сеть.
    pub fn with_interrupt(mut self, interrupt: Option<Interrupt>) -> Self {
        self.interrupt = interrupt;
        self
    }

    pub fn new(inner: S, output_rate: u32, gap: Arc<Gap>) -> Self {
        let channels = inner.channels();
        let frame = usize::from(channels.max(1));
        let portion = (CHUNK / frame).max(1) * frame;
        let full = (output_rate as usize * frame * AHEAD.as_millis() as usize / 1000).max(2 * portion);
        let (producer, consumer) = ring(full + portion);
        // Частоту пересчитывает декодер: в звуковом потоке дорожки остаётся только сложить.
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
            refilling: false,
            full,
            interrupt: None,
            silent_frames: 0,
            gap,
            late: None,
            #[cfg(test)]
            patience: Duration::ZERO,
            channels,
            rate: output_rate,
        }
    }
}

impl<S> Ahead<S> {
    /// Набран ли запас. Дочитанному треку больше ждать нечего.
    fn refilled(&self) -> bool {
        let gen = self.shared.gen();
        if self.gen != gen {
            // После перемотки в кольце ещё прежний звук: запасом он не считается.
            return self.shared.started.load(Ordering::SeqCst) == gen;
        }
        self.ring.len() >= self.full || self.shared.is_drained(gen)
    }

    /// Сколько есть, но не больше `out`. После перемотки сначала дожидается, пока декодер её заметит.
    fn take(&mut self, out: &mut [f32]) -> Next {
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
        let count = self.ring.pop(out);
        if self.shared.napping.load(Ordering::SeqCst) && self.ring.free() >= self.full / 2 {
            self.worker.unpark();
        }
        match (count, drained) {
            (0, true) => Next::End,
            (0, false) => Next::Late,
            (count, _) => Next::Ready(count),
        }
    }

    fn next(&mut self, out: &mut [f32]) -> Next {
        if self.refilling && !self.refilled() {
            return Next::Late;
        }
        self.refilling = false;
        let next = self.take(out);
        #[cfg(test)]
        let next = self.wait_for(next, out);
        next
    }

    #[cfg(test)]
    fn wait_for(&mut self, mut next: Next, out: &mut [f32]) -> Next {
        let until = Instant::now() + self.patience;
        while matches!(next, Next::Late) && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
            next = self.take(out);
        }
        next
    }

    /// Звук опоздал, вместо него `frames` кадров тишины. Ждать здесь нельзя: звуковой поток стоял
    /// бы, а с ним и вывод системы.
    fn stay_silent(&mut self, frames: u64) {
        let (since, late) = self.late.map_or_else(|| (Instant::now(), frames), |(since, late)| (since, late + frames));
        self.late = Some((since, late));
        // Система забирает кадры рывками, быстрее, чем они звучат: одних кадров для срока мало.
        let is_long = late * 1000 >= u64::from(self.rate) * GRACE.as_millis() as u64;
        self.refilling |= is_long && since.elapsed() >= GRACE;
        self.silent_frames += frames;
        let nanos = u128::from(self.silent_frames) * 1_000_000_000 / u128::from(self.rate.max(1));
        self.gap.nanos.store(nanos as u64, Ordering::Relaxed);
        self.gap.open.store(true, Ordering::Relaxed);
    }
}

impl<S> Drop for Ahead<S> {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        if let Some(interrupt) = &self.interrupt {
            interrupt.close();
        }
        self.worker.unpark();
    }
}

impl<S: Source<Item = f32> + Send> Voice for Ahead<S> {
    fn read(&mut self, out: &mut [f32]) -> usize {
        let mut done = 0;
        while done < out.len() {
            match self.next(&mut out[done..]) {
                Next::Ready(count) => {
                    self.late = None;
                    self.gap.open.store(false, Ordering::Relaxed);
                    done += count;
                }
                Next::Late => {
                    let rest = &mut out[done..];
                    rest.fill(0.0);
                    let frames = rest.len() / usize::from(self.channels.max(1));
                    self.stay_silent(frames as u64);
                    return out.len();
                }
                Next::End => break,
            }
        }
        done
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn rate(&self) -> u32 {
        self.rate
    }

    fn seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        // Декодер может ждать сеть и держать источник: сначала снимаем его с ожидания.
        if let Some(interrupt) = &self.interrupt {
            interrupt.close();
        }
        let res = {
            let mut resampler = self.resampler.lock().unwrap();
            if let Some(interrupt) = &self.interrupt {
                interrupt.open();
                interrupt.limit(Some(SEEK_WAIT));
            }
            let res = resampler.seek(pos);
            if let Some(interrupt) = &self.interrupt {
                interrupt.limit(None);
            }
            self.shared.lost.store(res.is_err(), Ordering::SeqCst);
            self.shared.gen.fetch_add(1, Ordering::SeqCst);
            res
        };
        self.refilling = false;
        self.late = None;
        if res.is_ok() {
            // После удачной перемотки дорожка отсчитывает позицию заново.
            self.silent_frames = 0;
            self.gap.nanos.store(0, Ordering::Relaxed);
        }
        self.worker.unpark();
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::deck::Each;
    use std::sync::mpsc;

    /// Тест читает быстрее, чем играет музыка: вместо тишины ждёт данные сколько нужно.
    fn patient<S: Source<Item = f32> + Send + 'static>(inner: S, rate: u32) -> Each<Ahead<S>> {
        let mut ahead = Ahead::new(inner, rate, Arc::default());
        ahead.patience = Duration::from_secs(20);
        Each::new(ahead)
    }

    fn stereo_ramp() -> rodio::buffer::SamplesBuffer<f32> {
        let samples: Vec<_> = (0..4096).flat_map(|frame| {
            let value = frame as f32 / 4096.0;
            [value, -value]
        }).collect();
        rodio::buffer::SamplesBuffer::new(2, 44_100, samples)
    }

    #[test]
    fn resampling_preserves_duration_and_continuity() {
        for rate in [192_000, 48_000, 44_100, 32_000] {
            let mut output = patient(stereo_ramp(), rate);
            let first = output.next().unwrap();
            let second = output.next().unwrap();
            assert!((first + second).abs() < 1e-4, "каналы разъехались при {rate} Гц");
            if rate == 44_100 {
                assert_eq!(first, 0.0);
                assert_eq!(second, 0.0);
            } else {
                // Рампа начинается с нуля, после среза задержки sinc первые сэмплы рядом с нулём.
                assert!(first.abs() < 1e-2 && second.abs() < 1e-2, "{first} {second} при {rate} Гц");
            }

            let played: Vec<_> = output.collect();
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
        source.seek(Duration::from_millis(20)).unwrap();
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
        source.seek(Duration::from_millis(100)).unwrap();
        // Длины фильтра хватает, чтобы хвост прежней позиции затух, а скачок впереди ещё далеко.
        let settled: Vec<f32> = source.by_ref().skip(400).take(2).collect();
        assert!(settled.iter().all(|sample| sample.abs() < 1e-3), "после перемотки в тишину: {settled:?}");
        source.seek(Duration::from_millis(600)).unwrap();
        let settled: Vec<f32> = source.by_ref().skip(400).take(2).collect();
        assert!(
            settled.iter().all(|sample| (sample - 0.5).abs() < 1e-2),
            "после перемотки в сигнал: {settled:?}"
        );
    }

    #[test]
    fn resampling_a_finished_track_returns_and_seek_can_replay_it() {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let samples = rodio::buffer::SamplesBuffer::new(1, 48_000, vec![0.5f32; 16]);
            let mut src = patient(samples, 48_000);
            assert_eq!(src.by_ref().count(), 16);
            assert_eq!(src.next(), None);
            src.seek(Duration::ZERO).unwrap();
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
        let mut source = Each::new(Ahead::new(Trickle { allowed, left: 0, next: 0.0 }, 48_000, gap.clone()));
        allow.send(CHUNK).unwrap();
        while source.voice.ring.len() < CHUNK {
            thread::sleep(Duration::from_millis(1));
        }
        let heard: Vec<f32> = source.by_ref().take(CHUNK).collect();
        assert_eq!((heard[0], heard[CHUNK - 1]), (1.0, CHUNK as f32));

        // Данных нет: тишина сразу, звуковой поток не ждёт ни миллисекунды.
        let started = Instant::now();
        assert!(source.by_ref().take(4800).all(|x| x == 0.0));
        assert!(started.elapsed() < GRACE / 2, "{:?}", started.elapsed());
        assert_eq!(gap.length(), Duration::from_millis(50));

        // Срок вышел и по часам. Одной порции уже мало: иначе звук рвался бы на каждой.
        thread::sleep(GRACE);
        assert_eq!((source.next(), source.next()), (Some(0.0), Some(0.0)));
        allow.send(CHUNK).unwrap();
        thread::sleep(Duration::from_millis(30));
        assert!(source.by_ref().take(478).all(|x| x == 0.0));

        // Запас набран: музыка идёт дальше с того же сэмпла.
        allow.send(source.voice.full + CHUNK).unwrap();
        while !source.voice.refilled() {
            thread::sleep(Duration::from_millis(1));
        }
        let next: Vec<f32> = source.by_ref().take(4).collect();
        let from = CHUNK as f32;
        assert_eq!(next, [from + 1.0, from + 2.0, from + 3.0, from + 4.0]);
        assert_eq!(gap.length(), Duration::from_millis(55));
    }

    #[test]
    fn a_slightly_late_portion_goes_on_without_a_refill() {
        let (allow, allowed) = mpsc::channel();
        let gap = Arc::new(Gap::default());
        let mut source = Each::new(Ahead::new(Trickle { allowed, left: 0, next: 0.0 }, 48_000, gap.clone()));
        allow.send(CHUNK).unwrap();
        while source.voice.ring.len() < CHUNK {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(source.by_ref().take(CHUNK).last(), Some(CHUNK as f32));
        // 10 мс тишины: до GRACE ещё далеко.
        assert!(source.by_ref().take(960).all(|x| x == 0.0));
        allow.send(CHUNK).unwrap();
        while source.voice.ring.len() < CHUNK {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(source.next(), Some(CHUNK as f32 + 1.0));
        assert_eq!(gap.length(), Duration::from_millis(10));
    }

    #[test]
    fn short_tail_plays_without_waiting_for_a_full_refill() {
        let (allow, allowed) = mpsc::channel();
        let mut source = Each::new(Ahead::new(Trickle { allowed, left: 0, next: 0.0 }, 48_000, Arc::default()));
        assert_eq!(source.next(), Some(0.0));
        assert_eq!(source.next(), Some(0.0));
        allow.send(4).unwrap();
        drop(allow);
        let started = Instant::now();
        let tail: Vec<f32> = source.by_ref().skip_while(|x| *x == 0.0).collect();
        assert_eq!(tail, [1.0, 2.0, 3.0, 4.0]);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// Источник, который не умеет перематывать: как файл, где нужного места ещё нет.
    struct Unseekable(rodio::buffer::SamplesBuffer<f32>);

    impl Iterator for Unseekable {
        type Item = f32;
        fn next(&mut self) -> Option<f32> {
            self.0.next()
        }
    }

    impl Source for Unseekable {
        fn current_frame_len(&self) -> Option<usize> {
            None
        }
        fn channels(&self) -> u16 {
            2
        }
        fn sample_rate(&self) -> u32 {
            44_100
        }
        fn total_duration(&self) -> Option<Duration> {
            None
        }
        fn try_seek(&mut self, _: Duration) -> Result<(), SeekError> {
            Err(SeekError::NotSupported { underlying_source: "тест" })
        }
    }

    #[test]
    fn failed_seek_does_not_stall_the_audio_callback() {
        let long = rodio::buffer::SamplesBuffer::new(2, 44_100, vec![0.5; 4 * 2 * 44_100]);
        let mut source = Each::new(Ahead::new(Unseekable(long), 44_100, Arc::default()));
        assert_eq!(source.by_ref().take(1000).count(), 1000);
        // Декодер успевает снова наполнить кольцо.
        thread::sleep(Duration::from_millis(100));
        assert!(source.seek(Duration::from_secs(1)).is_err());
        let since = std::time::Instant::now();
        assert_eq!(source.by_ref().take(2048).count(), 2048);
        assert!(since.elapsed() < Duration::from_millis(300), "{:?}", since.elapsed());
    }

    /// Источник отдаёт короткий хвост, а при ошибке перемотки тут же заканчивается, как битый декодер.
    struct EmptyAfterFailedSeek {
        left: usize,
    }

    impl Iterator for EmptyAfterFailedSeek {
        type Item = f32;
        fn next(&mut self) -> Option<f32> {
            if self.left == 0 {
                return None;
            }
            self.left -= 1;
            Some(0.25)
        }
    }

    impl Source for EmptyAfterFailedSeek {
        fn current_frame_len(&self) -> Option<usize> {
            None
        }
        fn channels(&self) -> u16 {
            2
        }
        fn sample_rate(&self) -> u32 {
            44_100
        }
        fn total_duration(&self) -> Option<Duration> {
            None
        }
        fn try_seek(&mut self, _: Duration) -> Result<(), SeekError> {
            self.left = 0;
            Err(SeekError::NotSupported { underlying_source: "тест" })
        }
    }

    #[test]
    fn failed_seek_does_not_publish_stale_eof_under_new_generation() {
        let mut ahead = Ahead::new(EmptyAfterFailedSeek { left: 4 * 44_100 }, 44_100, Arc::default());
        let _ = ahead.next(&mut [0.0; 256]);
        assert!(ahead.seek(Duration::from_secs(2)).is_err());
        let failed_gen = ahead.shared.gen();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(ahead.shared.drained.load(Ordering::SeqCst), 0);
        assert_ne!(ahead.shared.started.load(Ordering::SeqCst), failed_gen);
    }
}
