//! Подписи: даты, длительность, склонения.

use super::*;

/// «Сегодня», «Вчера», «24 ноября», у прошлых лет с годом.
pub(super) fn episode_day(day: NaiveDate, today: NaiveDate) -> String {
    if day == today {
        return tr!("Сегодня").into();
    }
    if today.pred_opt() == Some(day) {
        return tr!("Вчера").into();
    }
    fmt::day_and_month(day.day(), day.month(), (day.year() != today.year()).then_some(day.year()))
}

/// Текст вкладки «О подкасте», «О книге», «О сказке».
pub(super) fn about_text(a: &api::Album, about: &api::AlbumAbout) -> String {
    let mut out = vec![about.description.clone()];
    let names = a.artist_list.iter().map(|x| x.name.as_str()).collect::<Vec<_>>();
    if !names.is_empty() {
        out.push(format!("{}: {}", if names.len() > 1 { tr!("Чтецы") } else { tr!("Чтец") }, names.join(", ")));
    }
    let labels = about.labels.iter().map(|l| l.1.as_str()).collect::<Vec<_>>();
    if !labels.is_empty() {
        let title = match (a.kind.as_str(), labels.len() > 1) {
            ("podcast", false) => tr!("Издатель"),
            ("podcast", true) => tr!("Издатели"),
            (_, false) => tr!("Лейбл"),
            (_, true) => tr!("Лейблы"),
        };
        out.push(format!("{title}: {}", labels.join(", ")));
    }
    if about.explicit {
        out.push(tr!("Возрастное ограничение: 18+").into());
    }
    out.retain(|s| !s.is_empty());
    out.join("\n\n")
}

/// «3 часа», «40 минут»: как подпись исполнителя в коллекции оригинала.
pub(super) fn listened(seconds: u64) -> String {
    if seconds >= 3600 {
        fmt::hours(seconds / 3600)
    } else {
        fmt::minutes((seconds / 60).max(1))
    }
}

pub(super) fn likes_text(n: u64) -> String {
    if n == 0 {
        String::new()
    } else {
        fmt::group_digits(n)
    }
}
