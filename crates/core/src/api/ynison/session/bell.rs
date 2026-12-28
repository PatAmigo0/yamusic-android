//! Поток сессии спит на сокете. Звонок будит его, когда у плеера есть что отправить.

use std::net::TcpStream;
use std::time::Duration;

/// Закрытый звонок тоже будит: сессию бросили, потоку пора уходить.
pub(super) struct Bell(#[cfg(unix)] std::os::unix::net::UnixStream);

pub(super) struct Sleeper(#[cfg(unix)] std::os::unix::net::UnixStream);

#[cfg(unix)]
pub(super) fn pair() -> std::io::Result<(Bell, Sleeper)> {
    let (bell, sleeper) = std::os::unix::net::UnixStream::pair()?;
    bell.set_nonblocking(true)?;
    sleeper.set_nonblocking(true)?;
    Ok((Bell(bell), Sleeper(sleeper)))
}

#[cfg(unix)]
impl Bell {
    pub fn ring(&self) {
        // Полный канал значит, что звонок уже ждёт.
        let _ = std::io::Write::write(&mut &self.0, &[1]);
    }
}

#[cfg(unix)]
impl Sleeper {
    /// Спит, пока в сокете нет данных, не звонят и не вышло время.
    pub fn sleep(&self, tcp: &TcpStream, limit: Duration) {
        use std::os::fd::AsRawFd;
        let on = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut fds = [on(tcp.as_raw_fd()), on(self.0.as_raw_fd())];
        let limit = limit.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: `fds` живёт весь вызов, его длина передана верно, оба дескриптора открыты.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, limit) };
        let mut rings = [0; 64];
        while std::io::Read::read(&mut &self.0, &mut rings).is_ok_and(|n| n == rings.len()) {}
    }
}

#[cfg(not(unix))]
pub(super) fn pair() -> std::io::Result<(Bell, Sleeper)> {
    Ok((Bell(), Sleeper()))
}

#[cfg(not(unix))]
impl Bell {
    pub fn ring(&self) {}
}

#[cfg(not(unix))]
impl Sleeper {
    pub fn sleep(&self, _: &TcpStream, limit: Duration) {
        std::thread::sleep(limit.min(Duration::from_millis(80)));
    }
}
