//! Общие форматтеры: разряды чисел, форматы времени и дат.

use crate::lang;

/// Названия месяцев в родительном падеже.
const MONTHS: [&str; 12] = [
    tr_later!("января"), tr_later!("февраля"), tr_later!("марта"), tr_later!("апреля"), tr_later!("мая"), tr_later!("июня"),
    tr_later!("июля"), tr_later!("августа"), tr_later!("сентября"), tr_later!("октября"), tr_later!("ноября"), tr_later!("декабря"),
];

/// «16 ноября» или «16 ноября 2025»; `month` с единицы.
pub fn day_and_month(day: u32, month: u32, year: Option<i32>) -> String {
    let month = lang::tr(MONTHS[month as usize - 1]);
    match year {
        Some(year) => tr!("{day} {month} {year}", day, month, year),
        None => tr!("{day} {month}", day, month),
    }
}

/// «6 441 232»: разряды через пунктуационный пробел U+2008.
pub fn group_digits(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::with_capacity(d.len() + d.len() / 3 * 3);
    for (i, ch) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push('\u{2008}');
        }
        out.push(ch);
    }
    out
}

/// «1 334 трека» или «Нет треков».
pub fn tracks_word(n: u64) -> String {
    if n == 0 {
        return tr!("Нет треков").into();
    }
    format!("{} {}", group_digits(n), plural!(n, "трек", "трека", "треков"))
}

/// «45 минут».
pub fn minutes(n: u64) -> String {
    format!("{n} {}", plural!(n, "минута", "минуты", "минут"))
}

/// «3 часа».
pub fn hours(n: u64) -> String {
    format!("{n} {}", plural!(n, "час", "часа", "часов"))
}

/// Форматировать секунды как `MM:SS`.
pub fn mmss(secs: f32) -> String {
    let s = secs.max(0.0) as u64;
    format!("{:02}:{:02}", s / 60, s % 60)
}

/// Форматировать миллисекунды как `MM:SS` с округлением.
pub fn mm_ss(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    format!("{:02}:{:02}", s / 60, s % 60)
}

/// Дата релиза по Москве: «13 октября 2026 г.».
pub fn release_date(iso: &str) -> String {
    let n = |r: std::ops::Range<usize>| iso.get(r).and_then(|s| s.parse::<u32>().ok());
    let (Some(mut y), Some(mut m), Some(mut d)) = (n(0..4), n(5..7), n(8..10)) else { return String::new() };
    if !(1..=12).contains(&m) {
        return String::new();
    }
    if n(11..13).unwrap_or(0) + 3 >= 24 {
        let days = match m {
            2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        d += 1;
        if d > days {
            d = 1;
            m += 1;
            if m > 12 {
                m = 1;
                y += 1;
            }
        }
    }
    tr!("{day} {month} {year} г.", day = d, month = lang::tr(MONTHS[m as usize - 1]), year = y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(tracks_word(1), "1 трек");
        assert_eq!(tracks_word(3), "3 трека");
        assert_eq!(tracks_word(1_964_082), "1\u{2008}964\u{2008}082 трека");
        assert_eq!((minutes(21).as_str(), hours(11).as_str()), ("21 минута", "11 часов"));
        assert_eq!(day_and_month(13, 10, Some(2025)), "13 октября 2025");
    }

    #[test]
    fn durations() {
        assert_eq!(mm_ss(0), "00:00");
        assert_eq!(mm_ss(65_400), "01:05");
        assert_eq!(mm_ss(65_600), "01:06");
        assert_eq!(mmss(125.9), "02:05");
        assert_eq!(mmss(-3.0), "00:00");
    }
}
