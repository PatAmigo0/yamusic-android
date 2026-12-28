//! Подписи: даты, длительность, склонения.

use super::*;

/// «Сегодня», «Вчера», «24 ноября», у прошлых лет с годом.
pub(super) fn episode_day(day: NaiveDate, today: NaiveDate) -> String {
    if day == today {
        return "Сегодня".into();
    }
    if today.pred_opt() == Some(day) {
        return "Вчера".into();
    }
    let text = format!("{} {}", day.day(), fmt::MONTHS[day.month0() as usize]);
    if day.year() == today.year() { text } else { format!("{text} {} г.", day.year()) }
}

/// Текст вкладки «О подкасте», «О книге», «О сказке».
pub(super) fn about_text(a: &api::Album, about: &api::AlbumAbout) -> String {
    let mut out = vec![about.description.clone()];
    let names = a.artist_list.iter().map(|x| x.name.as_str()).collect::<Vec<_>>();
    if !names.is_empty() {
        out.push(format!("{}: {}", if names.len() > 1 { "Чтецы" } else { "Чтец" }, names.join(", ")));
    }
    let labels = about.labels.iter().map(|l| l.1.as_str()).collect::<Vec<_>>();
    if !labels.is_empty() {
        let title = match (a.kind.as_str(), labels.len() > 1) {
            ("podcast", false) => "Издатель",
            ("podcast", true) => "Издатели",
            (_, false) => "Лейбл",
            (_, true) => "Лейблы",
        };
        out.push(format!("{title}: {}", labels.join(", ")));
    }
    if about.explicit {
        out.push("Возрастное ограничение: 18+".into());
    }
    out.retain(|s| !s.is_empty());
    out.join("\n\n")
}

pub fn tracks_word(n: u64) -> String {
    fmt::tracks_word(n)
}

/// «3 часа», «40 минут» — как подпись исполнителя в коллекции оригинала.
pub(super) fn listened(seconds: u64) -> String {
    let word = |n: u64, forms: [&str; 3]| {
        let (m10, m100) = (n % 10, n % 100);
        let f = if m10 == 1 && m100 != 11 {
            forms[0]
        } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
            forms[1]
        } else {
            forms[2]
        };
        format!("{n} {f}")
    };
    if seconds >= 3600 {
        word(seconds / 3600, ["час", "часа", "часов"])
    } else {
        word((seconds / 60).max(1), ["минута", "минуты", "минут"])
    }
}

pub(super) fn likes_text(n: u64) -> String {
    if n == 0 {
        String::new()
    } else {
        fmt::group_digits(n)
    }
}
