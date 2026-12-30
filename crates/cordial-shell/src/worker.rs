//! Work off the GTK thread, with the answer handed back on it: a widget is not
//! `Send`, so a timer on the main loop collects it.

use libadwaita::glib;
use std::sync::mpsc;
use std::time::Duration;

/// How often the main loop polls a worker's channel. A GTK widget is not
/// `Send`, so the answer is collected on its thread.
const POLL: Duration = Duration::from_millis(100);

/// [`on_worker`] for work with progress to report. Progress and result are
/// drained by one timer, so they cannot arrive out of order.
pub(crate) fn on_worker_reporting<T: Send + 'static, P: Send + 'static>(
    work: impl FnOnce(&dyn Fn(P)) -> T + Send + 'static,
    progress: impl Fn(P) + 'static,
    then: impl FnOnce(T) + 'static,
) {
    let (ptx, prx) = mpsc::channel::<P>();
    let (tx, rx) = mpsc::channel::<T>();
    std::thread::spawn(move || {
        let value = work(&|update| {
            // Nobody is owed this if the window has gone.
            let _ = ptx.send(update);
        });
        let _ = tx.send(value);
    });

    let mut then = Some(then);
    glib::timeout_add_local(POLL, move || {
        // Progress first and all of it, so the last line before a result is
        // the one shown rather than one the result raced past.
        while let Ok(update) = prx.try_recv() {
            progress(update);
        }
        match rx.try_recv() {
            Ok(value) => {
                if let Some(then) = then.take() {
                    then(value);
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        }
    });
}

/// Run `work` on a thread and hand its answer to `then` on the GTK thread. `metered::query` is a blocking D-Bus call, so settings
/// pages must not wait on it either.
pub(crate) fn on_worker<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, then: impl Fn(T) + 'static) {
    let (tx, rx) = mpsc::channel::<T>();
    std::thread::spawn(move || {
        // The window may already be closed; nobody is owed this answer.
        let _ = tx.send(work());
    });

    glib::timeout_add_local(POLL, move || match rx.try_recv() {
        Ok(checked) => {
            then(checked);
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        // Only reachable if the worker panicked. Left as a Break rather than
        // spinning forever on a channel nothing will ever send to.
        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
    });
}
