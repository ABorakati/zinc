//! One lock for everything that sets up a connection to the graphics card.
//!
//! The Vulkan loader keeps one list of all connections and devices in the process. `vkCreateSwapchainKHR` and the
//! functions that name objects for debuggers walk through it (`loader_get_icd_and_device`), while
//! `vkEnumeratePhysicalDevices` and `vkCreateDevice` on another connection change it under another lock. Seen with
//! loader 1.4.341: Zinc crashed at the start when the window drew while the PDF renderer was getting ready.
//!
//! So hold this lock while a connection or a device is made, and while the surface of a window is configured.

use std::sync::{Mutex, MutexGuard, PoisonError};

static SETUP: Mutex<()> = Mutex::new(());

/// Waits until no other thread sets up graphics, and keeps the others out until the guard is dropped.
///
/// It is not reentrant: a thread that holds it must not ask for it again.
#[must_use = "the lock is released when the guard is dropped"]
pub fn hold() -> MutexGuard<'static, ()> {
    // A setup that panicked leaves nothing half done here.
    SETUP.lock().unwrap_or_else(PoisonError::into_inner)
}
