//! Устройства Ynison для шторки плеера.

use super::*;

/// Запросить актуальный список устройств Ynison для шторки плеера.
pub fn load_devices() {
    with(|s| {
        s.devices_seq += 1;
        let seq = s.devices_seq;
        if let Some(ui) = s.ui.upgrade() {
            let now = ui.global::<Now>();
            now.set_devices_loading(true);
            now.set_devices_hint("".into());
        }
        let token = s.api.token().to_string();
        let session = Session::now();
        std::thread::spawn(move || {
            let res = api::ynison::devices(&token, &api::ynison::device_id());
            session.post(move || {
                with(|s| {
                    if s.devices_seq != seq {
                        return;
                    }
                    let Some(ui) = s.ui.upgrade() else { return };
                    let now = ui.global::<Now>();
                    now.set_devices_loading(false);
                    match res {
                        Ok(list) => {
                            let empty = list.is_empty();
                            s.set_devices(&ui, list);
                            now.set_devices_hint(
                                if empty { tr!("Другие устройства не найдены. Откройте Яндекс Музыку на другом устройстве с тем же аккаунтом") } else { "" }.into(),
                            );
                        }
                        Err(e) => {
                            log(format!("устройства ynison: {e}"));
                            s.set_devices(&ui, Vec::new());
                            now.set_devices_hint(tr!("Не удалось загрузить устройства: {why}", why = api::for_screen(&e)).into());
                        }
                    }
                });
            });
        });
    });
}

pub fn device(i: usize) -> Option<api::ynison::Device> {
    with(|s| s.devices.get(i).cloned()).flatten()
}

pub fn mark_active_device(active_id: Option<&str>) {
    with(|s| {
        for d in &mut s.devices {
            d.active = active_id == Some(d.id.as_str());
        }
        if let Some(ui) = s.ui.upgrade() {
            let list = s.devices.clone();
            s.set_devices(&ui, list);
        }
    });
}
