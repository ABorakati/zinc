//! Zinc's updater: the signed feed and verified download ([`updater`]), putting the download in
//! place (`update_install`), the Velopack backend and the "files are being replaced" marker.

#[cfg(not(target_arch = "wasm32"))]
pub mod update_install;
#[cfg(not(target_arch = "wasm32"))]
pub mod update_marker;
pub mod updater;
#[cfg(all(feature = "velopack", not(target_arch = "wasm32")))]
pub mod velopack_update;
