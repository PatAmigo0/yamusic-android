//! Дорожки и микшер: из них складывается то, что уходит в звуковую карту.
//!
//! Звуковой поток никого не ждёт. Пока плеер меняет или перематывает трек, его дорожка молчит.

use rodio::source::SeekError;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

use super::output::BUFFER;

/// За сколько громкость проходит от тишины до полной: быстрее слышен щелчок.
const RAMP: Duration = Duration::from_millis(5);

/// Звук порциями. Частота у него уже та, что у выхода.
pub trait Voice: Send {
    /// Заполнить `out` целыми кадрами и вернуть, сколько сэмплов вышло. Меньше, чем просили: конец.
    fn read(&mut self, out: &mut [f32]) -> usize;
    fn seek(&mut self, pos: Duration) -> Result<(), SeekError>;
    fn channels(&self) -> u16;
    fn rate(&self) -> u32;
}

struct Shared {
    voice: Mutex<Option<Box<dyn Voice>>>,
    paused: AtomicBool,
    volume: AtomicU32,
    /// Играть нечего: трека нет или он доигран.
    empty: AtomicBool,
    /// Трек только поставили: начинается сразу с полной громкости.
    fresh: AtomicBool,
    /// Дорожку выбросили.
    gone: AtomicBool,
    /// Отсчёт времени: место последней перемотки и сколько кадров сыграно после неё.
    from: AtomicU64,
    frames: AtomicU64,
    rate: AtomicU32,
}

impl Shared {
    fn voice(&self) -> MutexGuard<'_, Option<Box<dyn Voice>>> {
        self.voice.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start_from(&self, pos: Duration) {
        self.from.store(pos.as_nanos() as u64, Ordering::Relaxed);
        self.frames.store(0, Ordering::Relaxed);
    }
}

/// Пульт одной дорожки. Без него дорожка замолкает и уходит из микшера.
pub struct Deck(Arc<Shared>);

impl Deck {
    fn new() -> Self {
        Deck(Arc::new(Shared {
            voice: Mutex::new(None),
            paused: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            empty: AtomicBool::new(true),
            fresh: AtomicBool::new(true),
            gone: AtomicBool::new(false),
            from: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            rate: AtomicU32::new(1),
        }))
    }

    /// Поставить трек с начала вместо прежнего.
    pub fn load(&self, voice: impl Voice + 'static) {
        let mut place = self.0.voice();
        self.0.rate.store(voice.rate().max(1), Ordering::Relaxed);
        self.0.start_from(Duration::ZERO);
        let old = place.replace(Box::new(voice));
        self.0.fresh.store(true, Ordering::Relaxed);
        self.0.empty.store(false, Ordering::Release);
        drop(place);
        // Закрыть трек дольше, чем прочитать порцию: звуковой поток этого не ждёт.
        drop(old);
    }

    /// Убрать трек. Следующий встанет на паузе.
    pub fn clear(&self) {
        self.pause();
        let old = self.0.voice().take();
        self.0.empty.store(true, Ordering::Release);
        self.0.start_from(Duration::ZERO);
        drop(old);
    }

    pub fn play(&self) {
        self.0.paused.store(false, Ordering::Relaxed);
    }

    pub fn pause(&self) {
        self.0.paused.store(true, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.0.paused.load(Ordering::Relaxed)
    }

    pub fn set_volume(&self, volume: f32) {
        self.0.volume.store(volume.to_bits(), Ordering::Relaxed);
    }

    /// Нет трека или он доигран.
    pub fn is_empty(&self) -> bool {
        self.0.empty.load(Ordering::Acquire)
    }

    /// Доигранному треку перематывать нечего: это не ошибка.
    pub fn seek(&self, pos: Duration) -> Result<(), SeekError> {
        let mut place = self.0.voice();
        let Some(voice) = place.as_mut().filter(|_| !self.is_empty()) else { return Ok(()) };
        voice.seek(pos)?;
        self.0.start_from(pos);
        Ok(())
    }

    /// Сколько трека отдано в звуковую карту.
    pub fn position(&self) -> Duration {
        let (from, frames) = (self.0.from.load(Ordering::Relaxed), self.0.frames.load(Ordering::Relaxed));
        let rate = u64::from(self.0.rate.load(Ordering::Relaxed));
        Duration::from_nanos(from) + Duration::from_nanos((u128::from(frames) * 1_000_000_000 / u128::from(rate)) as u64)
    }
}

impl Drop for Deck {
    fn drop(&mut self) {
        self.0.gone.store(true, Ordering::Relaxed);
        let old = self.0.voice().take();
        drop(old);
    }
}

/// Дорожка со стороны звукового потока.
struct Slot {
    deck: Arc<Shared>,
    gain: f32,
}

/// Новые дорожки по дороге в звуковой поток.
#[derive(Clone, Default)]
pub struct Entrance(Arc<Mutex<Vec<Slot>>>);

impl Entrance {
    pub fn deck(&self) -> Deck {
        let deck = Deck::new();
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(Slot { deck: deck.0.clone(), gain: 0.0 });
        deck
    }
}

/// Складывает дорожки. Живёт в звуковом потоке.
pub struct Mixer {
    entrance: Entrance,
    slots: Vec<Slot>,
    channels: usize,
    /// На сколько громкость меняется за кадр.
    step: f32,
    part: Vec<f32>,
}

pub fn mixer(channels: u16, rate: u32) -> (Entrance, Mixer) {
    let entrance = Entrance::default();
    let mixer = Mixer {
        entrance: entrance.clone(),
        slots: Vec::with_capacity(8),
        channels: usize::from(channels.max(1)),
        step: 1.0 / (RAMP.as_secs_f32() * rate as f32).round().max(1.0),
        part: Vec::with_capacity(BUFFER),
    };
    (entrance, mixer)
}

impl Mixer {
    /// Следующая порция для карты: `out` из целых кадров.
    pub fn mix(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        if let Ok(mut new) = self.entrance.0.try_lock() {
            self.slots.append(&mut new);
        }
        self.slots.retain(|slot| !slot.deck.gone.load(Ordering::Relaxed));
        for slot in &mut self.slots {
            slot.add_to(out, self.channels, self.step, &mut self.part);
        }
    }
}

impl Slot {
    fn add_to(&mut self, out: &mut [f32], channels: usize, step: f32, part: &mut Vec<f32>) {
        let deck = &*self.deck;
        let paused = deck.paused.load(Ordering::Relaxed);
        let target = if paused { 0.0 } else { f32::from_bits(deck.volume.load(Ordering::Relaxed)) };
        if paused && (self.gain == 0.0 || deck.fresh.load(Ordering::Relaxed)) || deck.empty.load(Ordering::Acquire) {
            self.gain = 0.0;
            return;
        }
        let mut place = match deck.voice.try_lock() {
            Ok(place) => place,
            Err(TryLockError::Poisoned(place)) => place.into_inner(),
            // Плеер перематывает или меняет трек.
            Err(TryLockError::WouldBlock) => return,
        };
        let Some(voice) = place.as_mut() else { return };
        if deck.fresh.swap(false, Ordering::Relaxed) {
            self.gain = target;
        }
        let from = usize::from(voice.channels().max(1));
        let mut frames = out.len() / channels;
        if paused {
            // Сколько ещё звучать, чтобы сойти на нет: дальше трек стоит.
            frames = frames.min((self.gain / step - 0.01).ceil() as usize);
        }
        part.resize(frames * from, 0.0);
        let read = voice.read(part);
        let played = read / from;
        let sound = &part[..played * from];
        if self.gain == target && (from, channels) == (2, 2) {
            // Почти всегда так и играет. Сплошной проход компилятор сам считает векторами.
            out.iter_mut().zip(sound).for_each(|(to, x)| *to += x * target);
        } else {
            for (to, sound) in out.chunks_exact_mut(channels).zip(sound.chunks_exact(from)) {
                self.gain = step_towards(self.gain, target, step);
                add_frame(to, sound, self.gain);
            }
        }
        deck.frames.fetch_add(played as u64, Ordering::Relaxed);
        if read < part.len() {
            deck.empty.store(true, Ordering::Release);
        }
    }
}

/// Громкость на следующем кадре.
fn step_towards(gain: f32, target: f32, step: f32) -> f32 {
    let left = target - gain;
    // С запасом на округление, иначе до цели оставался бы ещё один ничтожный шаг.
    if left.abs() < step * 1.01 { target } else { gain + step.copysign(left) }
}

/// Моно звучит в обеих колонках. Лишние каналы карты молчат, лишние каналы трека пропадают.
#[inline]
fn add_frame(to: &mut [f32], sound: &[f32], gain: f32) {
    match (to, sound) {
        ([left, right], [l, r]) => {
            *left += l * gain;
            *right += r * gain;
        }
        (to, [mono]) => to.iter_mut().take(2).for_each(|to| *to += mono * gain),
        (to, sound) => to.iter_mut().zip(sound).for_each(|(to, x)| *to += x * gain),
    }
}

/// Готовые сэмплы вместо трека.
#[cfg(test)]
pub(crate) struct Samples {
    pub channels: u16,
    pub rate: u32,
    pub data: Vec<f32>,
    pub at: usize,
}

#[cfg(test)]
impl Samples {
    pub fn new(channels: u16, rate: u32, data: Vec<f32>) -> Self {
        Samples { channels, rate, data, at: 0 }
    }
}

#[cfg(test)]
impl Voice for Samples {
    fn read(&mut self, out: &mut [f32]) -> usize {
        let count = out.len().min(self.data.len() - self.at);
        out[..count].copy_from_slice(&self.data[self.at..][..count]);
        self.at += count;
        count
    }

    fn seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let at = (pos.as_secs_f64() * f64::from(self.rate)) as usize * usize::from(self.channels);
        self.at = at.min(self.data.len());
        Ok(())
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn rate(&self) -> u32 {
        self.rate
    }
}

/// Читает дорожку по одному сэмплу.
#[cfg(test)]
pub(crate) struct Each<V> {
    pub voice: V,
    frame: Vec<f32>,
    at: usize,
}

#[cfg(test)]
impl<V: Voice> Each<V> {
    pub fn new(voice: V) -> Self {
        Each { voice, frame: Vec::new(), at: 0 }
    }

    pub fn seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        self.frame.clear();
        self.at = 0;
        self.voice.seek(pos)
    }
}

#[cfg(test)]
impl<V: Voice> Iterator for Each<V> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.at == self.frame.len() {
            self.frame.resize(usize::from(self.voice.channels()), 0.0);
            let count = self.voice.read(&mut self.frame);
            self.frame.truncate(count);
            self.at = 0;
        }
        self.at += 1;
        self.frame.get(self.at - 1).copied()
    }
}

#[cfg(test)]
impl Mixer {
    /// Дорожка и микшер без звуковой карты, моно.
    pub(crate) fn alone(rate: u32) -> (Deck, Mixer) {
        let (entrance, mixer) = mixer(1, rate);
        (entrance.deck(), mixer)
    }

    /// Сыграть столько кадров порциями, как это делает карта.
    pub(crate) fn play(&mut self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * self.channels];
        out.chunks_mut(256 * self.channels).for_each(|part| self.mix(part));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(n: usize) -> Vec<f32> {
        (1..=n).map(|i| i as f32).collect()
    }

    #[test]
    fn a_track_plays_exactly_and_ends() {
        let (deck, mut mixer) = Mixer::alone(1000);
        assert!(deck.is_empty());
        deck.load(Samples::new(1, 1000, ramp(600)));
        assert!(!deck.is_empty());
        assert_eq!(mixer.play(300), ramp(600)[..300]);
        assert_eq!(deck.position(), Duration::from_millis(300));
        let tail = mixer.play(400);
        assert_eq!(tail[..300], ramp(600)[300..]);
        assert!(tail[300..].iter().all(|x| *x == 0.0));
        assert!(deck.is_empty());
        assert_eq!(deck.position(), Duration::from_millis(600));
        deck.seek(Duration::ZERO).unwrap();
        assert!(deck.is_empty(), "доигранный трек не оживает");
    }

    #[test]
    fn pause_fades_out_keeps_the_place_and_goes_on_from_it() {
        let (deck, mut mixer) = Mixer::alone(1000);
        deck.load(Samples::new(1, 1000, vec![1.0; 5000]));
        assert!(mixer.play(100).iter().all(|x| *x == 1.0), "начало трека не приглушено");
        deck.pause();
        let out = mixer.play(1000);
        // 5 мс при 1000 Гц: пять ступеней вниз.
        assert!(out[..5].windows(2).all(|pair| pair[1] < pair[0]) && out[5..].iter().all(|x| *x == 0.0), "{:?}", &out[..8]);
        assert_eq!(deck.position(), Duration::from_millis(105), "на паузе время стоит");
        deck.play();
        let out = mixer.play(20);
        assert!(out[0] > 0.0 && out[0] < 1.0 && out[5..].iter().all(|x| *x == 1.0), "{out:?}");
        assert_eq!(deck.position(), Duration::from_millis(125));
    }

    #[test]
    fn a_track_put_on_pause_waits_from_its_first_sample() {
        let (deck, mut mixer) = Mixer::alone(1000);
        deck.clear();
        deck.load(Samples::new(1, 1000, ramp(100)));
        assert!(deck.is_paused() && mixer.play(300).iter().all(|x| *x == 0.0));
        assert_eq!(deck.position(), Duration::ZERO);
        deck.play();
        assert_eq!(mixer.play(100), ramp(100));
    }

    #[test]
    fn volume_moves_without_a_step() {
        let (deck, mut mixer) = Mixer::alone(1000);
        deck.set_volume(0.5);
        deck.load(Samples::new(1, 1000, vec![1.0; 500]));
        assert!(mixer.play(50).iter().all(|x| *x == 0.5));
        deck.set_volume(1.0);
        let out = mixer.play(50);
        assert!(out.windows(2).all(|pair| (0.0..=0.21).contains(&(pair[1] - pair[0]))), "{out:?}");
        assert_eq!(out[49], 1.0);
    }

    #[test]
    fn two_decks_add_up_and_a_dropped_one_falls_silent() {
        let (entrance, mut mixer) = mixer(2, 1000);
        let (old, new) = (entrance.deck(), entrance.deck());
        old.load(Samples::new(2, 1000, vec![0.25; 2000]));
        new.load(Samples::new(1, 1000, vec![0.5; 1000]));
        assert!(mixer.play(100).iter().all(|x| *x == 0.75), "моно слышно в обоих каналах");
        drop(old);
        assert!(mixer.play(100).iter().all(|x| *x == 0.5));
        assert_eq!(mixer.slots.len(), 1);
    }

    #[test]
    fn seek_moves_the_place_and_the_clock() {
        let (deck, mut mixer) = Mixer::alone(1000);
        deck.load(Samples::new(1, 1000, ramp(1000)));
        mixer.play(10);
        deck.seek(Duration::from_millis(500)).unwrap();
        assert_eq!(deck.position(), Duration::from_millis(500));
        assert_eq!(mixer.play(3), [501.0, 502.0, 503.0]);
        assert_eq!(deck.position(), Duration::from_millis(503));
    }

    #[test]
    fn the_sound_thread_does_not_wait_for_a_long_seek() {
        struct Slow;
        impl Voice for Slow {
            fn read(&mut self, out: &mut [f32]) -> usize {
                out.fill(1.0);
                out.len()
            }
            fn seek(&mut self, _: Duration) -> Result<(), SeekError> {
                std::thread::sleep(Duration::from_millis(300));
                Ok(())
            }
            fn channels(&self) -> u16 { 1 }
            fn rate(&self) -> u32 { 1000 }
        }
        let (deck, mut mixer) = Mixer::alone(1000);
        deck.load(Slow);
        std::thread::scope(|sc| {
            sc.spawn(|| deck.seek(Duration::from_secs(1)));
            std::thread::sleep(Duration::from_millis(50));
            let started = std::time::Instant::now();
            assert!(mixer.play(1000).iter().all(|x| *x == 0.0));
            assert!(started.elapsed() < Duration::from_millis(100), "{:?}", started.elapsed());
        });
        assert_eq!(mixer.play(100).last(), Some(&1.0));
    }
}
