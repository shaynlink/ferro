//! Thread-safe event injection and main-thread control senders for native runtimes.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ferro_sdk::{AppEventProxy, EventSink, FerroError, FerroErrorKind};

type Wake = Arc<dyn Fn() + Send + Sync>;

/// Thread-safe queue of application events waiting for the native UI thread.
///
/// The queue coalesces wake-ups: the supplied `wake` callback runs at most once while events are
/// pending, even when many worker threads push concurrently. A target adapter supplies a `wake`
/// implementation that schedules [`EventQueue::drain`] on its own main loop.
pub struct EventQueue<E> {
    events: Mutex<VecDeque<E>>,
    alive: AtomicBool,
    wakeup_scheduled: AtomicBool,
    wake: Wake,
}

impl<E> EventQueue<E> {
    /// Creates a queue and stores the callback used to wake the native UI thread.
    #[must_use]
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(VecDeque::new()),
            alive: AtomicBool::new(true),
            wakeup_scheduled: AtomicBool::new(false),
            wake: Arc::new(wake),
        })
    }

    /// Stops accepting new events. The runtime calls this while terminating.
    pub fn shutdown(&self) {
        self.alive.store(false, Ordering::Release);
    }

    /// Removes and returns every queued event, re-arming the next wake-up.
    #[must_use]
    pub fn drain(&self) -> Vec<E> {
        self.wakeup_scheduled.store(false, Ordering::Release);
        self.events
            .lock()
            .map_or_default(|mut queue| queue.drain(..).collect())
    }

    /// Enqueues `event`, waking the UI thread when this is the first pending event.
    ///
    /// # Errors
    ///
    /// Returns [`FerroError`] with [`FerroErrorKind::Runtime`] once the queue has shut down or if
    /// the internal lock was poisoned.
    pub fn push(&self, event: E) -> Result<(), FerroError> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(FerroError::new(
                FerroErrorKind::Runtime,
                "native runtime has terminated",
            ));
        }
        let mut queue = self
            .events
            .lock()
            .map_err(|_| FerroError::new(FerroErrorKind::Runtime, "event queue lock poisoned"))?;
        queue.push_back(event);
        drop(queue);
        if !self.wakeup_scheduled.swap(true, Ordering::AcqRel) {
            (self.wake)();
        }
        Ok(())
    }
}

struct RuntimeEventSink<E> {
    queue: Arc<EventQueue<E>>,
}

impl<E: Send + Sync + 'static> EventSink<E> for RuntimeEventSink<E> {
    fn send(&self, event: E) -> Result<(), FerroError> {
        self.queue.push(event)
    }
}

/// Wraps an [`EventQueue`] in the SDK's cloneable, thread-safe [`AppEventProxy`].
#[must_use]
pub fn create_event_proxy<E: Send + Sync + 'static>(
    queue: &Arc<EventQueue<E>>,
) -> AppEventProxy<E> {
    AppEventProxy::new(Arc::new(RuntimeEventSink {
        queue: Arc::clone(queue),
    }))
}

/// Cloneable sender used by native controls to dispatch events on the UI thread.
pub struct MainThreadSender<E>(Rc<dyn Fn(E)>);

impl<E> Clone for MainThreadSender<E> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<E> MainThreadSender<E> {
    /// Creates a sender backed by `dispatch`, which must run on the native UI thread.
    pub fn new(dispatch: impl Fn(E) + 'static) -> Self {
        Self(Rc::new(dispatch))
    }

    /// Dispatches `event` through the runtime's reducer.
    pub fn dispatch(&self, event: E) {
        (self.0)(event);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{EventQueue, MainThreadSender, create_event_proxy};

    #[test]
    fn coalesces_wakeups_until_drained() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let queue = EventQueue::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        queue.push(1).expect("first event");
        queue.push(2).expect("second event");
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(queue.drain(), vec![1, 2]);
        queue.push(3).expect("third event");
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn rejects_events_after_shutdown() {
        let queue = EventQueue::<i32>::new(|| {});
        queue.shutdown();
        assert!(queue.push(10).is_err());
    }

    #[test]
    fn proxy_delivers_queued_events() {
        let queue = EventQueue::<&'static str>::new(|| {});
        let proxy = create_event_proxy(&queue);
        proxy.send("background").expect("send");
        assert_eq!(queue.drain(), vec!["background"]);
    }

    #[test]
    fn main_thread_sender_forwards_events() {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = std::rc::Rc::clone(&seen);
        let sender = MainThreadSender::new(move |event| sink.borrow_mut().push(event));
        sender.dispatch(7);
        assert_eq!(*seen.borrow(), vec![7]);
    }
}
