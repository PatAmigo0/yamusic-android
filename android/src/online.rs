//! Повтор неудавшихся запросов: первые минуты по таймеру, дальше только когда вернётся сеть.

use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// Около десяти минут.
const TRIES: u64 = 30;
/// Дольше этого между попытками не ждём, в секундах.
const PAUSE: u64 = 30;

/// Сколько раз появлялась сеть: кто её ждёт, ждёт смены числа.
static RETURNS: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

/// Появилась сеть.
pub fn returned() {
    *RETURNS.0.lock().unwrap() += 1;
    RETURNS.1.notify_all();
}

/// Повторять `attempt`, пока не вернёт `true`. Держит поток: звать только из фонового.
pub fn retry(mut attempt: impl FnMut(u64) -> bool) {
    for number in 1.. {
        let seen = *RETURNS.0.lock().unwrap();
        if attempt(number) {
            return;
        }
        let count = RETURNS.0.lock().unwrap();
        if number < TRIES {
            let pause = Duration::from_secs((2 * number).min(PAUSE));
            drop(RETURNS.1.wait_timeout_while(count, pause, |now| *now == seen));
        } else {
            drop(RETURNS.1.wait_while(count, |now| *now == seen));
        }
    }
}
