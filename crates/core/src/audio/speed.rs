//! Сколько процессора стоит секунда музыки. Замер, а не проверка:
//! `YM_SOUND=трек.mp3 cargo test --release audio_speed -- --ignored --nocapture`.

use super::{ahead::Ahead, decode::Decoded, eq, fade::Fade, resample::Resampler};
use rodio::Source;
use std::hint::black_box;
use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};

const RATE: u32 = 48_000;

/// Микросекунд на секунду звука, лучший из пяти проходов.
fn cost(name: &str, mut run: impl FnMut() -> usize, rate: u32) {
    let best = (0..5).map(|_| {
        let started = Instant::now();
        let samples = run();
        started.elapsed().as_secs_f64() * 1e6 / (samples as f64 / 2.0 / f64::from(rate))
    });
    println!("{name}: {:.0} мкс", best.fold(f64::MAX, f64::min));
}

#[test]
#[ignore]
fn audio_speed() {
    let file = std::fs::read(std::env::var("YM_SOUND").expect("путь к треку в YM_SOUND")).unwrap();
    let decoded = || Decoded::open(Cursor::new(file.clone())).unwrap();
    let source_rate = decoded().sample_rate();
    cost("разбор файла", || decoded().map(|x| { black_box(x); }).count(), source_rate);
    let samples: Vec<f32> = decoded().take(source_rate as usize * 2 * 20).collect();
    let buffer = || rodio::buffer::SamplesBuffer::new(2, source_rate, samples.clone());
    cost("пересчёт частоты", || Resampler::new(buffer(), RATE).map(|x| { black_box(x); }).count(), RATE);

    // Звуковой поток: запас уже набран, меряем только то, что делает колбэк.
    for (name, on) in [("звуковой поток", false), ("он же с эквалайзером", true)] {
        let params = Arc::new(eq::EqParams::default());
        params.set(on, 0.0, &[3.0; 10]);
        let best = (0..5).map(|_| {
            let ready = Ahead::new(buffer(), RATE, Arc::default());
            let chain = Fade::new(eq::Eq::new(ready, params.clone()), Duration::ZERO, Arc::default());
            let (controller, mut mixer) = rodio::dynamic_mixer::mixer::<f32>(2, RATE);
            let (sink, queue) = rodio::Sink::new_idle();
            sink.append(chain);
            controller.add(queue);
            std::thread::sleep(Duration::from_millis(300));
            let mut data = vec![0i16; 960];
            let started = Instant::now();
            // Полторы секунды: меньше запаса, декодер в это время спит.
            for _ in 0..150 {
                super::output::fill(&mut data, &mut mixer, 2);
                black_box(&data);
            }
            started.elapsed().as_secs_f64() * 1e6 / 1.5
        });
        println!("{name}: {:.0} мкс", best.fold(f64::MAX, f64::min));
    }
}
