//! Мягкий потолок громкости: до колена сэмпл идёт как есть, дальше кривая плавно подходит к единице.

/// Производная в колене равна единице, поэтому излома на слух нет.
pub(super) fn soft_limit(sample: f32, knee: f32) -> f32 {
    let magnitude = sample.abs();
    if magnitude <= knee {
        return sample;
    }
    let rise = (1.0 - knee) * ((magnitude - knee) / (1.0 - knee)).tanh();
    (knee + rise).copysign(sample)
}
