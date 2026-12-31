//! Аудиовыход движка: устройство, громкость, кроссфейд, зависания и восстановление.

use std::sync::Arc;
use std::time::{Duration, Instant};

use rodio::Source as _;

use crate::audio::ahead::Ahead;
use crate::audio::deck::Deck;
use crate::audio::decode::Decoded;
use crate::audio::output::Output;
use crate::audio::track::Track;
use crate::config::log;
use crate::player::{Loudness, Repeat};

use super::{Engine, End};

/// Имя выхода Windows по умолчанию.
#[cfg(windows)]
fn default_output_name() -> Option<String> {
    use rodio::cpal::traits::HostTrait;
    use rodio::DeviceTrait;
    rodio::cpal::default_host().default_output_device()?.name().ok()
}

/// Многоканальные выходы Windows (виртуальные 7.1 у гарнитур) искажают f32, а i32 играют чисто: cpal#892.
#[cfg(windows)]
fn open_surround() -> Option<Output> {
    use rodio::cpal::traits::HostTrait;
    use rodio::cpal::SampleFormat;
    use rodio::DeviceTrait;
    let dev = rodio::cpal::default_host().default_output_device()?;
    let def = dev.default_output_config().ok()?;
    if def.channels() <= 2 || def.sample_format() == SampleFormat::I32 {
        return None;
    }
    let rate = def.sample_rate();
    let cfg = dev
        .supported_output_configs()
        .ok()?
        .find(|c| {
            c.sample_format() == SampleFormat::I32
                && c.channels() == def.channels()
                && c.min_sample_rate() <= rate
                && rate <= c.max_sample_rate()
        })?
        .with_sample_rate(rate);
    let out = Output::open_with(&dev, cfg).ok()?;
    log(format!("аудиовыход: {} каналов, i32", def.channels()));
    Some(out)
}

/// Только выход по умолчанию: `try_default` при неудаче молча берёт любое другое устройство (#53).
/// Кроме него — выходы сервера звука, карты (`hw:…`) не берём.
fn open_output() -> Result<Output, rodio::StreamError> {
    use rodio::cpal::traits::HostTrait;
    #[cfg(windows)]
    if let Some(out) = open_surround() {
        return Ok(out);
    }
    let host = rodio::cpal::default_host();
    let mut last = None;
    if let Some(dev) = host.default_output_device() {
        match Output::open(&dev) {
            Ok(out) => return Ok(out),
            Err(e) => last = Some(e),
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(out) = open_server_output(&host) {
        return Ok(out);
    }
    Err(last.unwrap_or(rodio::StreamError::NoDevice))
}

/// ALSA-«default» на системе с PipeWire или PulseAudio смотрит на карту, которую сервер звука
/// уже занял, и открыть её нельзя. Тогда звук идёт через сам сервер: плагином pipewire или
/// pulse. Сырые карты (`hw:…`) не берём: это тот самый HDMI, из-за которого звук открывают
/// только по умолчанию (#53).
#[cfg(target_os = "linux")]
fn open_server_output(host: &rodio::cpal::Host) -> Option<Output> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    let mut pulse = None;
    for dev in host.devices().ok()? {
        let Ok(name) = dev.name() else { continue };
        if name != "pipewire" && name != "pulse" {
            continue;
        }
        match Output::open(&dev) {
            Ok(out) => {
                log(format!("аудиовыход: {name}"));
                if name == "pipewire" {
                    return Some(out);
                }
                pulse = Some(out);
            }
            Err(e) => log(format!("аудиовыход {name}: {e}")),
        }
    }
    pulse
}

/// Что сказать, когда звуковой выход не открылся.
#[cfg(windows)]
pub(super) const NO_OUTPUT: &str = tr_later!("Не найдено аудиоустройство");
#[cfg(target_os = "linux")]
pub(super) const NO_OUTPUT: &str = tr_later!("Не открылся ни один звуковой выход. Для PipeWire нужен pipewire-alsa");
#[cfg(not(any(windows, target_os = "linux")))]
pub(super) const NO_OUTPUT: &str = tr_later!("Не найдено аудиоустройство");

/// Сколько позиция может стоять на месте у играющего скачанного трека.
const STALL_LIMIT: Duration = Duration::from_secs(3);

/// Если выход снова сломался быстрее этого, не переоткрываем его, а ставим паузу до Play.
const BROKEN_AGAIN: Duration = Duration::from_secs(30);

impl Engine {
    pub(super) fn deck(&self) -> Option<&Deck> {
        self.audio.as_ref().map(|(_, deck)| deck)
    }

    /// Дорожка для следующего трека: пустая и на паузе.
    pub(super) fn free_deck(&self) -> Option<&Deck> {
        let deck = self.deck()?;
        deck.clear();
        deck.set_volume(self.gain());
        Some(deck)
    }

    pub(super) fn ensure_audio(&mut self) -> bool {
        if self.audio.is_none() {
            match open_output() {
                Ok(out) => {
                    let deck = out.deck();
                    self.audio = Some((out, deck));
                    // Позиция могла не меняться всю паузу: отсчёт зависания начинаем с этого выхода.
                    self.stall = (0.0, Instant::now());
                    #[cfg(windows)]
                    {
                        self.out_name = default_output_name();
                    }
                }
                Err(e) => log(format!("audio device: {e}")),
            }
        }
        self.audio.is_some()
    }

    pub(super) fn gain(&self) -> f32 {
        let v = self.volume;
        match self.loudness {
            Loudness::Square => v * v,
            Loudness::Decibels if v <= 0.0 => 0.0,
            Loudness::Decibels => 10f32.powf((v - 1.0) * 50.0 / 20.0),
        }
    }

    pub(super) fn apply_volume(&self) {
        let gain = self.gain();
        for deck in self.deck().into_iter().chain(&self.fading) {
            deck.set_volume(gain);
        }
    }

    /// Источник для звука: декодирование наперёд, эквалайзер и затухание для кроссфейда.
    pub(super) fn source(&mut self, src: Decoded, fade_in: Duration) -> Track<Decoded> {
        self.fade_out = Arc::default();
        self.gap = Arc::default();
        let rate = self.audio.as_ref().map_or_else(|| src.sample_rate(), |(out, _)| out.sample_rate());
        let interrupt = src.interrupt();
        let ready = Ahead::new(src, rate, self.gap.clone()).with_interrupt(interrupt);
        Track::new(ready, self.eq.clone(), fade_in, self.fade_out.clone())
    }

    pub(super) fn crossfade_due(&self) -> bool {
        // С таймером сна следующий трек звучать не должен.
        if self.sh().stop_after_track {
            return false;
        }
        if self.crossfade.is_zero() || !self.loaded || self.paused || self.fading.is_some() || self.q.repeat == Repeat::One {
            return false;
        }
        if self.current_buf.as_ref().is_some_and(|buf| !buf.done() || buf.error().is_some()) {
            return false;
        }
        let next_ready = match (self.q.queue.front(), &self.prefetch) {
            (Some(next), Some((key, audio))) => key.matches(&next.id) && !super::loading::too_heavy(key, audio),
            _ => false,
        };
        let fade = self.crossfade.as_secs_f32();
        let duration = self.sh().duration;
        next_ready && duration > 3.0 * fade && duration - self.pos() <= fade
    }

    pub(super) fn start_crossfade(&mut self) {
        let Some((out, deck)) = &mut self.audio else { return };
        let old = std::mem::replace(deck, out.deck());
        self.fade_out.start(self.crossfade);
        self.fade_in = self.crossfade;
        // advance() глушит затухающий поток через stop_audio(), поэтому он отдаётся после.
        self.advance(End::Finished);
        self.fading = Some(old);
    }

    pub(super) fn pos(&self) -> f32 {
        if let Some(wait) = self.seek_wait {
            return wait.sec;
        }
        match self.deck() {
            Some(deck) => deck.position().saturating_sub(self.gap.length()).as_secs_f32(),
            None => self.held_pos.unwrap_or(0.0),
        }
    }

    #[cfg(windows)]
    pub(super) fn check_output(&mut self) {
        if self.audio.is_none() || self.out_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.out_checked = Instant::now();
        let now = default_output_name();
        if now == self.out_name {
            return;
        }
        log(format!("аудиовыход: {} → {}", self.out_name.as_deref().unwrap_or("нет"), now.as_deref().unwrap_or("нет")));
        let pos = self.pos();
        self.reopen_output(pos, now.is_some());
    }

    pub(super) fn check_stall(&mut self) {
        // Время самого выхода: тишина, пока набирается запас, это не зависшая карта.
        let pos = self.deck().map_or(0.0, |deck| deck.position().as_secs_f32());
        let playing = self.loaded
            && !self.paused
            && self.seek_wait.is_none()
            && self.current_buf.as_ref().is_some_and(|b| b.done())
            && self.deck().is_some_and(|deck| !deck.is_empty());
        if !playing || pos != self.stall.0 {
            self.stall = (pos, Instant::now());
            return;
        }
        if self.stall.1.elapsed() < STALL_LIMIT {
            return;
        }
        log(format!("звук встал на {pos:.1} с, выход переоткрывается"));
        self.stall = (pos, Instant::now());
        self.reopen_output(self.pos(), true);
    }

    pub(super) fn check_broken(&mut self) {
        if !self.audio.as_ref().is_some_and(|(out, _)| out.broken()) {
            return;
        }
        let again = self.broke_at.is_some_and(|at| at.elapsed() < BROKEN_AGAIN);
        self.broke_at = Some(Instant::now());
        let pos = self.pos();
        log(if again { "выход сломался снова, пауза до Play" } else { "выход сломался, переоткрывается" });
        self.reopen_output(pos, !again);
    }

    fn reopen_output(&mut self, pos: f32, available: bool) {
        self.audio = None;
        self.seek_wait = None;
        self.fading = None;
        #[cfg(windows)]
        {
            self.out_name = None;
        }
        if !self.loaded {
            return;
        }
        if !available || !self.restore_at(pos) {
            self.held_pos = Some(pos);
            if !self.paused {
                self.paused = true;
                self.publish_status();
                if let Some(l) = &mut self.wave.listen {
                    l.stop();
                    l.pause = true;
                }
            }
            (self.notify)();
        }
    }

    pub(super) fn restore_at(&mut self, pos: f32) -> bool {
        let Some(buf) = self.current_buf.clone() else { return false };
        // Сначала файл: выход без источника сошёл бы за доигравший трек.
        let Ok(src) = Decoded::of(&buf, false) else { return false };
        if !self.ensure_audio() {
            return false;
        }
        let src = self.source(src, Duration::ZERO);
        let Some(deck) = self.free_deck() else { return false };
        deck.load(src);
        if !self.paused {
            deck.play();
        }
        self.held_pos = None;
        self.seek_or_wait(pos);
        true
    }

    pub(super) fn stop_audio(&mut self) {
        if let Some(deck) = self.deck() {
            deck.clear();
        }
        // Тишина прослушиванием не считается.
        if let Some(l) = &mut self.wave.listen {
            l.stop();
        }
        self.fading = None;
        self.loaded = false;
        self.held_pos = None;
        self.seek_wait = None;
    }

    /// Закрыть звуковую карту. Пока поток cpal жив, колбэк пишет нули: на чистом ALSA
    /// устройство занято монопольно, в PipeWire граф остаётся на частоте этого выхода.
    /// Позицию играющего трека запоминаем, чтобы продолжение открыло карту заново.
    pub(super) fn release_output(&mut self) {
        if self.loaded && self.audio.is_some() {
            self.held_pos = Some(self.pos());
        }
        self.seek_wait = None;
        self.audio = None;
        self.fading = None;
    }
}
