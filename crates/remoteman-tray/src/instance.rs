//! One Remoteman Host a user. The first holds a lock in the runtime folder and listens on a socket
//! beside it; a second start finds the lock taken, says on the socket which page to show (or, from
//! sign-in, nothing), and ends. GTK's application did this over D-Bus before; this needs no bus.
//!
//! The lock is the kernel's, so it goes with the process however it ends, and a socket left by a
//! process that died is replaced by the next first one. (Guesthouse's Linux app does the same.)

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Where the lock and the socket are: beside the host's socket when a test names one, so a test's
/// Remoteman Host is apart from the everyday one.
pub fn place() -> PathBuf {
    if let Some(socket) = std::env::var_os("REMOTEMAN_HOST_SOCKET") {
        let mut place = socket;
        place.push(".app");
        return place.into();
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    runtime.join("remoteman-host-app")
}

/// The first process's hold on being the app.
pub struct Instance {
    _lock: File,
    listener: UnixListener,
    socket: PathBuf,
}

pub enum Claim {
    First(Instance),
    /// Another process is the app.
    Running,
}

/// Takes being the app at `place`, or finds that another process has.
pub fn claim(place: &Path) -> io::Result<Claim> {
    let lock = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(place.with_extension("lock"))?;
    // SAFETY: a plain call on a file this function holds open.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(Claim::Running);
    }
    let socket = place.with_extension("sock");
    // One left by a process that ended without taking it away.
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    Ok(Claim::First(Instance { _lock: lock, listener, socket }))
}

/// Tells the app that runs what this start was for: a page's name, or `window` for the window as
/// it was. The first may still be starting, so this tries for a few seconds.
pub fn send(place: &Path, line: &str) -> io::Result<()> {
    let socket = place.with_extension("sock");
    let until = Instant::now() + Duration::from_secs(3);
    let mut stream = loop {
        match UnixStream::connect(&socket) {
            Ok(stream) => break stream,
            Err(error) if Instant::now() >= until => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    stream.write_all(format!("{line}\n").as_bytes())
}

impl Instance {
    /// Hears each second start on a thread of its own, for as long as the process runs.
    pub fn listen(self, heard: impl Fn(String) + Send + 'static) {
        let spawned = std::thread::Builder::new().name("instance".into()).spawn(move || {
            for stream in self.listener.incoming().flatten() {
                let mut line = String::new();
                // A line is a word: far less than this.
                if BufReader::new(stream.take(256)).read_line(&mut line).is_ok() {
                    heard(line.trim().to_owned());
                }
            }
        });
        if let Err(e) = spawned {
            crate::system::say_err(format_args!("remoteman-tray: another start can't reach this one ({e})"));
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_second_claim_finds_the_first_and_is_heard_by_it() {
        let place = std::env::temp_dir().join(format!("remoteman-tray-instance-{}", std::process::id()));
        let Claim::First(first) = claim(&place).unwrap() else { panic!("the first claim is the app") };
        assert!(matches!(claim(&place).unwrap(), Claim::Running));
        let (heard, hears) = mpsc::channel();
        first.listen(move |line| heard.send(line).unwrap());
        send(&place, "devices").unwrap();
        assert_eq!(hears.recv_timeout(Duration::from_secs(5)).unwrap(), "devices");
        let _ = std::fs::remove_file(place.with_extension("lock"));
        let _ = std::fs::remove_file(place.with_extension("sock"));
    }
}
