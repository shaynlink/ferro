//! Thread-local hook used by native runtimes to drain queued events on their UI thread.

use std::cell::RefCell;

thread_local! {
    static MAIN_FLUSHER: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

/// Installs the callback invoked when background work needs the native UI thread to drain events.
pub fn register_main_flusher(flusher: impl FnMut() + 'static) {
    MAIN_FLUSHER.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(flusher));
    });
}

/// Removes the installed flusher while the runtime terminates.
pub fn clear_main_flusher() {
    MAIN_FLUSHER.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

/// Runs the installed flusher, if any, on the native UI thread.
pub fn invoke_main_flusher() {
    MAIN_FLUSHER.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(flusher) = guard.as_mut()
        {
            flusher();
        }
    });
}
