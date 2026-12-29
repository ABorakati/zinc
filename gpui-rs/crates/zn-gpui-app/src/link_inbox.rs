//! `zinc://` links on their way to the main window. The operating system can hand one over before
//! the library is open: it waits here.

use std::future::poll_fn;
use std::sync::{Mutex, PoisonError};

use zn_base::wake_signal::WakeSignal;

#[derive(Default)]
pub struct LinkInbox {
    links: Mutex<Vec<String>>,
    news: WakeSignal,
}

impl LinkInbox {
    pub fn put(&self, links: impl IntoIterator<Item = String>) {
        self.links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(links);
        self.news.raise();
    }

    /// Takes the links that are there, or waits for some. Only one task can wait at a time.
    pub async fn take(&self) -> Vec<String> {
        loop {
            let seen = self.news.seen();
            let links =
                std::mem::take(&mut *self.links.lock().unwrap_or_else(PoisonError::into_inner));
            if !links.is_empty() {
                return links;
            }
            poll_fn(|cx| self.news.poll_since(seen, cx)).await;
        }
    }
}
