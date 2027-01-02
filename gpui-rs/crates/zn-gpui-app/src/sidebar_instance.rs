//! One Citation Manager at the side of the screen per library while Zinc is closed. Another start
//! has the one that is there slide out.

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use zn_base::wake_signal::WakeSignal;

use crate::single_instance::{self, Claim, Instance};

/// Held until this process ends.
static CLAIM: Mutex<Option<Instance>> = Mutex::new(None);
static NEWS: OnceLock<Arc<WakeSignal>> = OnceLock::new();
static ASKED: AtomicBool = AtomicBool::new(false);

/// Whether this process may show the sidebar of `library`. If another one does already, that one
/// is asked to slide out.
pub fn claim(dir: PathBuf, library: &str) -> bool {
    let call = |port| {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
    };
    match single_instance::claim(dir, library, Duration::from_secs(2), call) {
        Ok(Claim::Owned(mut instance)) => {
            if let Err(err) = listen(&mut instance, library) {
                log::warn!("zinc-gpui: a second start cannot reach this sidebar: {err}");
            }
            *CLAIM.lock().unwrap_or_else(|e| e.into_inner()) = Some(instance);
            true
        }
        Ok(Claim::Raised | Claim::NotResponding) => false,
        Err(err) => {
            log::warn!("zinc-gpui: could not check for another sidebar: {err}");
            true
        }
    }
}

/// A connection is the whole message: slide out.
fn listen(instance: &mut Instance, library: &str) -> std::io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    std::thread::Builder::new()
        .name("zn-sidebar-calls".into())
        .spawn(move || {
            for _ in listener.incoming().flatten() {
                ask_to_open();
            }
        })?;
    instance.follow(library, port)?;
    Ok(())
}

/// Have the sidebar of this process slide out.
pub fn ask_to_open() {
    ASKED.store(true, Ordering::SeqCst);
    if let Some(news) = NEWS.get() {
        news.raise();
    }
}

/// Whether the sidebar was asked to slide out since the last call.
pub fn take_asked() -> bool {
    ASKED.swap(false, Ordering::SeqCst)
}

/// Raise `news` when a call comes.
pub fn tell(news: Arc<WakeSignal>) {
    let _ = NEWS.set(news);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_has_the_first_sidebar_slide_out() {
        let dir = std::env::temp_dir().join(format!("zn-sidebar-{}", std::process::id()));
        let news = Arc::new(WakeSignal::default());
        tell(news.clone());
        assert!(claim(dir.clone(), "/library.sqlite"));
        assert!(!take_asked(), "the first one opens as it was told to");

        let before = news.seen();
        assert!(
            !claim(dir.clone(), "/library.sqlite"),
            "one sidebar per library"
        );
        let started = std::time::Instant::now();
        while !take_asked() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the call did not arrive"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_ne!(before, news.seen(), "the call wakes the app");
        let _ = std::fs::remove_dir_all(dir);
    }
}
