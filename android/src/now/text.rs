//! Время и числа.

pub fn time(sec: f32) -> String {
    let s = sec.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}
