//! Platform-neutral runtime infrastructure shared by Ferro target adapters.
//!
//! Target adapters own native windows, menus, lifecycle and OS capabilities. This crate only
//! contains the pieces that every adapter needs but that must stay free of target SDKs: the
//! thread-safe event queue backing [`ferro_sdk::AppEventProxy`], a main-thread event sender for
//! native controls, external-URL validation, and the `DevTools` HUD report formatter.

mod devtools;
mod events;
mod flusher;
mod url;

pub use devtools::format_devtools_report;
pub use events::{EventQueue, MainThreadSender, create_event_proxy};
pub use flusher::{clear_main_flusher, invoke_main_flusher, register_main_flusher};
pub use url::validate_external_url;

/// Returns the final segment of a fully-qualified Rust type name.
///
/// Native runtimes use this to produce readable `DevTools` labels when an application host does
/// not provide a custom description.
#[must_use]
pub fn short_type_name(full: &str) -> String {
    full.rsplit("::").next().unwrap_or(full).to_owned()
}
