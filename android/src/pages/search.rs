//! Поиск по мере набора.

use super::*;

pub(super) fn search_edited(text: String, delay: Duration) {
    with(|s| {
        s.search_seq += 1;
        let seq = s.search_seq;
        let text = text.trim().to_string();
        if text.is_empty() {
            s.search_timer.stop();
            if let Some(e) = s.stack.last_mut().filter(|e| e.key == Key::Search) {
                e.data = s.cache.get(&Key::Search);
                e.found.clear();
                e.error.clear();
                // Подсказок в памяти нет: не пришли сразу или уже забылись.
                let missing = e.data.is_none().then_some(e.id);
                s.show();
                if let Some(id) = missing {
                    s.request(id, Key::Search, true);
                }
            }
            return;
        }
        let (api, session) = (s.api.clone(), s.session);
        let run = move || {
            let (api, text) = (api.clone(), text.clone());
            std::thread::spawn(move || {
                let res = fetch(&api, "", &Key::Results(text.clone()), &|_| {});
                let _ = slint::invoke_from_event_loop(move || {
                    with_session(session, |s| {
                        if s.search_seq != seq {
                            return;
                        }
                        let Some(e) = s.stack.last_mut().filter(|e| e.key == Key::Search) else { return };
                        match res {
                            Ok(d) => {
                                e.data = Some(Rc::new(d));
                                e.found = text;
                                e.error.clear();
                            }
                            Err(err) => {
                                log(format!("поиск: {err}"));
                                e.data = None;
                                e.error = tr!("Поиск не удался: {why}", why = api::for_screen(&err));
                            }
                        }
                        e.scroll = 0.0;
                        s.show();
                    });
                });
            });
        };
        if delay.is_zero() {
            s.search_timer.stop();
            run();
        } else {
            s.search_timer.start(slint::TimerMode::SingleShot, delay, run);
        }
    });
}
