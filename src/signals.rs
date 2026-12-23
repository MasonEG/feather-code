//! SIGTERM, SIGINT and SIGHUP (logout, `kill`, a closed terminal) end the app the same way closing its window does,
//! so tabs are saved and agents stopped. The handler only writes a byte to a socket; a thread does the rest.

use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::{
    io::Read, os::fd::IntoRawFd, os::unix::net::UnixStream, sync::atomic::AtomicI32, time::Duration,
};

#[cfg(unix)]
const SIGHUP: i32 = 1;
#[cfg(unix)]
const SIGINT: i32 = 2;
#[cfg(unix)]
const SIGTERM: i32 = 15;
#[cfg(unix)]
const SIG_IGN: usize = 1;

#[cfg(unix)]
static WAKE: AtomicI32 = AtomicI32::new(-1);
static RECEIVED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
    fn write(fd: i32, buf: *const std::ffi::c_void, n: usize) -> isize;
}

#[cfg(unix)]
extern "C" fn on_signal(_: i32) {
    // The socket is non-blocking and one byte is enough, so a failed write needs no handling.
    unsafe { write(WAKE.load(Ordering::Relaxed), (&1u8 as *const u8).cast(), 1) };
}

#[cfg(unix)]
/// Runs `then` once, on its own thread, when one of `signals` arrives. Later ones are swallowed.
fn on_signals(signals: &[i32], then: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    let (mut rx, tx) = UnixStream::pair()?;
    tx.set_nonblocking(true)?;
    WAKE.store(tx.into_raw_fd(), Ordering::Relaxed);
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            if rx.read_exact(&mut [0]).is_ok() {
                then();
            }
            std::mem::forget(rx); // keep the socket open for later signals
        })?;
    for &sig in signals {
        unsafe {
            // Started with nohup: stay ignored.
            if signal(sig, on_signal as extern "C" fn(i32) as usize) == SIG_IGN {
                signal(sig, SIG_IGN);
            }
        }
    }
    Ok(())
}

/// Whether the app is ending because of a signal, so nothing may wait for the person any more.
pub fn received() -> bool {
    RECEIVED.load(Ordering::Acquire)
}

#[cfg(unix)]
/// Call once from the GUI thread, after the main window exists.
pub fn quit_cleanly() {
    let _ = on_signals(&[SIGHUP, SIGINT, SIGTERM], || {
        RECEIVED.store(true, Ordering::Release);
        // Closing every window ends any dialog's own event loop too, and then the main one.
        fltk::app::awake_callback(|| {
            use fltk::prelude::WidgetExt;
            for mut w in fltk::app::windows().unwrap_or_default() {
                w.hide();
            }
        });
        // The GUI thread is stuck (a system file dialog, say): at least do not leave the agents behind.
        std::thread::sleep(Duration::from_secs(10));
        crate::backends::stop_all_and_wait(Duration::from_millis(1500));
        std::process::exit(1);
    });
}

/// Windows has no such signals: it closes the windows itself when the person logs out.
#[cfg(windows)]
pub fn quit_cleanly() {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_signal_runs_the_callback_instead_of_ending_the_process() {
        extern "C" {
            fn raise(sig: i32) -> i32;
        }
        const SIGUSR1: i32 = 10;
        let (tx, rx) = std::sync::mpsc::channel();
        on_signals(&[SIGUSR1], move || tx.send(()).unwrap()).unwrap();
        unsafe {
            raise(SIGUSR1);
            raise(SIGUSR1);
        }
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}
