//! The candela runtime's own event queue, run from the app's tick.
//!
//! candela's standard library does slow work away from the script: an HTTP
//! transfer, a child process, an archive extraction each run on a thread of
//! their own and post their results to a queue inside candela-vm, and the
//! handler a script gave the call runs when the embedder dispatches that queue.
//! Lumen owns the thread the program runs on, so the host does the
//! dispatching, once a tick, and the queue's waker wakes a parked app the same
//! way a plugin's event does: by putting an event on Lumen's plugin-event bus.
//! The event carries no commands; its whole job is to make the next tick run.
//!
//! Relative paths follow the same rule: candela resolves a path a script hands
//! `std/fs`, or a native library on its own thread, against the base directory
//! its embedder names, and the host names the app's directory, which is what
//! every Lumen path has always been relative to.

use std::sync::Arc;

use lumen_core::app_paths;
use lumen_script::{PluginEvent, push_plugin_event};

/// How many queued events one call to the runtime runs. A tick keeps asking
/// while the queue answers with a full batch, up to [`ROUNDS_PER_TICK`] times.
pub const EVENTS_PER_BATCH: u32 = 64;

/// How many full batches one tick runs before it leaves the rest to the next
/// tick, so a source that floods the queue costs frames, not a frozen app.
pub const ROUNDS_PER_TICK: u32 = 16;

/// Point candela at this app: relative paths resolve against the app's
/// directory, and a post to the runtime's queue wakes the app to run it.
///
/// Both settings are the process's, as the app directory is, so the host calls
/// this before every load; a second app in the same process takes them over.
pub fn bind_to_app() {
    candela_vm::set_base_dir(Some(app_paths::app_dir()));
    candela_vm::set_event_waker(Some(Arc::new(wake)));
}

/// Make the app tick: an event with nothing in it, which counts as pending work
/// and wakes a parked event loop.
pub fn wake() {
    push_plugin_event(PluginEvent::Commands(Vec::new()));
}

/// Run the queue in batches through `dispatch`, which answers how many events
/// one batch ran. Stops at the first error, which it hands back, and wakes the
/// app again when the tick's rounds ran out with the queue still answering
/// full batches.
pub fn drain<E>(mut dispatch: impl FnMut(u32) -> Result<usize, E>) -> Result<(), E> {
    for _ in 0..ROUNDS_PER_TICK {
        if dispatch(EVENTS_PER_BATCH)? < EVENTS_PER_BATCH as usize {
            return Ok(());
        }
    }
    wake();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_batch_ends_the_drain() {
        let mut calls = 0;
        let result: Result<(), ()> = drain(|budget| {
            calls += 1;
            Ok(if calls < 3 { budget as usize } else { 1 })
        });
        assert!(result.is_ok());
        assert_eq!(calls, 3);
    }

    #[test]
    fn an_error_stops_the_drain_and_comes_back() {
        let mut calls = 0;
        let result = drain(|_| {
            calls += 1;
            Err("raised")
        });
        assert_eq!(result, Err("raised"));
        assert_eq!(calls, 1);
    }

    #[test]
    fn a_flooded_queue_leaves_the_rest_to_the_next_tick() {
        let mut calls = 0;
        let result: Result<(), ()> = drain(|budget| {
            calls += 1;
            Ok(budget as usize)
        });
        assert!(result.is_ok());
        assert_eq!(calls, ROUNDS_PER_TICK);
    }
}
