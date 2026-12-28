//! Пересчёт частоты файла в частоту устройства оконным sinc.

use rodio::source::SeekError;
use rodio::Source;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::Resampler as _;
use rubato::{Async, FixedAsync, Indexing, SincInterpolationParameters, WindowFunction};
use std::time::Duration;

/// Сколько кадров входа отдавать sinc за один вызов. Выход короче или длиннее
/// в зависимости от отношения частот.
const INPUT_CHUNK: usize = 256;

/// Оконный sinc. При совпадении частот фильтр не строится и сэмплы идут как есть.
///
/// Задержка фильтра в начале отбрасывается, в конце добирается тишиной, чтобы
/// длина совпала с отношением частот. Перемотка сбрасывает состояние фильтра.
pub(super) struct Resampler<S> {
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
    pub(super) fn new(source: S, output_rate: u32) -> Self {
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

    pub(super) fn seek(&mut self, pos: Duration) -> Result<(), SeekError> {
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
}
