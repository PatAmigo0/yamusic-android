//! Язык приложения: выбор в настройках, язык телефона и смена на ходу. Сами слова и список языков
//! лежат в `yamusic_core::lang`.

use super::*;
use yamusic_core::lang::LANGUAGES;

/// Первая строка выбора: «Как в телефоне». Остальные идут по порядку [`LANGUAGES`].
const AS_PHONE: usize = 0;

/// До первой надписи: дальше всё говорит на этом языке.
pub fn init(chosen: &str) {
    lang::set(resolve(chosen));
}

fn resolve(chosen: &str) -> usize {
    lang::pick(chosen, &sys::languages().unwrap_or_default())
}

/// Надписи, которые живут в разметке и в списках настроек.
pub fn show(ui: &App, chosen: &str) {
    let source = &LANGUAGES[0];
    let code = lang::current().code;
    // Язык, на котором написана разметка, у Slint без имени.
    if let Err(e) = slint::select_bundled_translation(if code == source.code { "" } else { code }) {
        log(format!("язык {code}: {e}"));
    }
    let as_phone = ChoiceText { title: tr!("Как в телефоне").into(), text: LANGUAGES[resolve("")].name.into() };
    let own = LANGUAGES.iter().map(|l| ChoiceText { title: l.name.into(), text: l.translated_name().unwrap_or_default().into() });
    let p = ui.global::<Prof>();
    p.set_languages(ModelRc::new(VecModel::from_iter(std::iter::once(as_phone).chain(own))));
    p.set_language(LANGUAGES.iter().position(|l| l.code == chosen).map_or(AS_PHONE, |at| at + 1) as i32);
    profile::show_eq_presets(ui);
}

/// Выбрали язык в настройках. Музыка играет дальше, а страницы и волну сервер присылает заново.
pub fn change(ui: &App, player: &Player, choice: i32) {
    let chosen = usize::try_from(choice).ok().and_then(|i| i.checked_sub(1)).and_then(|at| LANGUAGES.get(at)).map_or("", |l| l.code);
    profile::save_config_async(move |c| c.lang = chosen.into());
    let before = lang::current().code;
    init(chosen);
    show(ui, chosen);
    if lang::current().code == before {
        return;
    }
    now::clear(ui);
    home::clear(ui);
    pages::clear();
    match Config::load().token {
        Some(token) => {
            logged_in(ui, &token, player);
            pages::reopen(ui);
        }
        None => start_login(ui, player.clone()),
    }
    media::relabel();
    ui.invoke_refresh();
}
