//! Cross-thread event bus for plugins, modules and add-ons.
//!
//! Something outside a script call pushes events at the engine from whichever
//! thread it likes: a worker delivering what it watched for, a call body
//! handing work past its own return, a promise settling in a page. This bus is
//! where those events wait for the tick that drains them.
//!
//! A portable plugin pushes under its name, and each name holds at most
//! [`SOURCE_EVENT_CAP`] undrained events: a plugin that outruns the app loses
//! its own oldest events, with a rate-limited warning naming it, instead of
//! growing the queue without limit.
//!
//! An event arrives in one of two forms. A portable plugin lives across a
//! serialized boundary, so its event is encoded bytes. Code that shares the
//! engine's address space (a runtime module, a browser add-on) hands over the
//! value itself, and nothing is encoded or decoded on its way through.
//!
//! The core knows neither shape: the event is built from script-surface types
//! this crate does not know, and the script layer that does know them
//! registers the per-tick drain (`lumen-script`'s `collect_plugin_events`).
//! What lives here is the bus itself, mirroring the external typed-property
//! bus in [`crate::property_store`], so [`crate::tick::work_pending`] can count
//! undrained events as pending work and a parked app wakes to take them.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::Mutex;

use crate::time::{Duration, Instant};

/// How many undrained events one named source may hold. A push past it drops
/// that source's oldest event, so a plugin pushing faster than the app drains
/// costs the app its stale events rather than unbounded memory, and never
/// costs another source anything. Far above what a source delivering at frame
/// rate leaves between two ticks.
pub const SOURCE_EVENT_CAP: usize = 4096;

/// How often a source that keeps overflowing is warned about, at most. The
/// warning after a quiet stretch counts every event dropped since the last.
pub const OVERFLOW_WARN_EVERY: Duration = Duration::from_secs(5);

/// One event waiting on the bus, in the form it was pushed in.
pub enum QueuedEvent {
    /// Encoded by a plugin on the other side of a serialized boundary.
    Bytes(Vec<u8>),
    /// Handed over by code in the engine's own address space. The script
    /// layer that drains the bus knows the type to take it back as.
    Value(Box<dyn Any + Send>),
}

impl QueuedEvent {
    /// The encoded bytes, for an event pushed in that form.
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            QueuedEvent::Bytes(bytes) => Some(bytes),
            QueuedEvent::Value(_) => None,
        }
    }
}

impl std::fmt::Debug for QueuedEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QueuedEvent::Bytes(bytes) => f.debug_tuple("Bytes").field(bytes).finish(),
            QueuedEvent::Value(_) => f.write_str("Value(..)"),
        }
    }
}

/// A source that overflowed and is due a warning: who, and how many of its
/// events were dropped since it was last warned about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Overflow {
    source: String,
    dropped: u64,
}

impl std::fmt::Display for Overflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "lumen: plugin '{}' pushes events faster than the app takes them; dropped its {} \
             oldest (each plugin holds at most {} undrained)",
            self.source, self.dropped, SOURCE_EVENT_CAP
        )
    }
}

/// What the bus knows about one named source.
struct Source {
    name: String,
    /// Its events on the queue right now.
    queued: usize,
    /// Its events dropped since it was last warned about.
    dropped: u64,
    /// When it was last warned about.
    warned_at: Option<Instant>,
}

/// One queued event and the index of the source that pushed it, when one
/// did. In-process code pushes unnamed and is not bounded.
struct Entry {
    source: Option<usize>,
    event: QueuedEvent,
}

/// The queue every push lands in and every tick drains, in arrival order.
struct Bus {
    queue: VecDeque<Entry>,
    sources: Vec<Source>,
    cap: usize,
    warn_every: Duration,
}

impl Bus {
    const fn new(cap: usize, warn_every: Duration) -> Self {
        Self {
            queue: VecDeque::new(),
            sources: Vec::new(),
            cap,
            warn_every,
        }
    }

    /// Queue one event. A named source at its cap loses its oldest event
    /// first, and the answer is the warning to print when one is due.
    fn push(&mut self, source: Option<&str>, event: QueuedEvent, now: Instant) -> Option<Overflow> {
        let Some(name) = source else {
            self.queue.push_back(Entry {
                source: None,
                event,
            });
            return None;
        };
        let index = match self.sources.iter().position(|s| s.name == name) {
            Some(index) => index,
            None => {
                self.sources.push(Source {
                    name: name.to_string(),
                    queued: 0,
                    dropped: 0,
                    warned_at: None,
                });
                self.sources.len() - 1
            }
        };
        let mut overflow = None;
        if self.sources[index].queued >= self.cap {
            if let Some(oldest) = self.queue.iter().position(|e| e.source == Some(index)) {
                self.queue.remove(oldest);
                self.sources[index].queued -= 1;
            }
            let src = &mut self.sources[index];
            src.dropped += 1;
            let due = src
                .warned_at
                .is_none_or(|at| now.saturating_duration_since(at) >= self.warn_every);
            if due {
                src.warned_at = Some(now);
                overflow = Some(Overflow {
                    source: src.name.clone(),
                    dropped: std::mem::take(&mut src.dropped),
                });
            }
        }
        self.sources[index].queued += 1;
        self.queue.push_back(Entry {
            source: Some(index),
            event,
        });
        overflow
    }

    /// Take every queued event, in arrival order.
    fn drain(&mut self) -> Vec<QueuedEvent> {
        for source in &mut self.sources {
            source.queued = 0;
        }
        std::mem::take(&mut self.queue)
            .into_iter()
            .map(|e| e.event)
            .collect()
    }
}

static BUS: Mutex<Bus> = Mutex::new(Bus::new(SOURCE_EVENT_CAP, OVERFLOW_WARN_EVERY));
static PLUGIN_EVENT_WAKER: Mutex<Option<crate::app::EventLoopWaker>> = Mutex::new(None);

/// Install the waker a push nudges, so an event arriving while the app sits
/// parked in its event loop's `Wait` state triggers the tick that drains it
/// instead of waiting for an unrelated wake. The backends install it beside
/// the [`crate::app::EventLoopWaker`] resource; a later install replaces the
/// earlier one, because a process can run apps in sequence and the bus
/// belongs to whichever loop is live.
pub fn set_plugin_event_waker(waker: crate::app::EventLoopWaker) {
    if let Ok(mut slot) = PLUGIN_EVENT_WAKER.lock() {
        *slot = Some(waker);
    }
}

/// Queue one encoded event from the plugin named `source`, from any thread.
/// Picked up on the next tick by the script layer's drain; a parked event
/// loop is woken to run that tick when a waker is installed
/// ([`set_plugin_event_waker`]).
///
/// A source holds at most [`SOURCE_EVENT_CAP`] undrained events. Past that
/// its oldest is dropped to make room, and a warning naming it goes to
/// stderr, at most once per [`OVERFLOW_WARN_EVERY`].
///
/// Returns `false` when the bus is unusable (its lock is poisoned).
pub fn push_plugin_event(source: &str, bytes: Vec<u8>) -> bool {
    push(Some(source), QueuedEvent::Bytes(bytes))
}

/// Queue one event as the value itself, from any thread, for code that shares
/// the engine's address space. Delivered and woken for exactly like
/// [`push_plugin_event`]; the drain takes it back as the type it was pushed
/// as. Not bounded: the pusher is the engine's own code.
///
/// Returns `false` when the bus is unusable (its lock is poisoned).
pub fn push_plugin_value(value: Box<dyn Any + Send>) -> bool {
    push(None, QueuedEvent::Value(value))
}

fn push(source: Option<&str>, event: QueuedEvent) -> bool {
    let overflow = match BUS.lock() {
        Ok(mut bus) => bus.push(source, event, Instant::now()),
        Err(_) => return false,
    };
    // Said outside the lock: a listener on the output may be slow.
    if let Some(overflow) = overflow {
        crate::warn_line!("{overflow}");
    }
    if let Ok(slot) = PLUGIN_EVENT_WAKER.lock()
        && let Some(waker) = slot.as_ref()
    {
        waker.wake();
    }
    true
}

/// Take every queued event, in arrival order. Returns the empty vector when
/// the bus is empty or its lock is poisoned.
pub fn drain_plugin_events() -> Vec<QueuedEvent> {
    BUS.lock().map(|mut bus| bus.drain()).unwrap_or_default()
}

/// Whether the bus currently holds undrained events.
///
/// Non-destructive; one of [`crate::tick::work_pending`]'s sources, so a
/// driver that only wakes on events schedules another tick while an event a
/// worker thread pushed is still sitting here.
pub fn plugin_events_pending() -> bool {
    BUS.lock().map(|bus| !bus.queue.is_empty()).unwrap_or(false)
}

/// Empties the bus, throwing away whatever it holds.
///
/// One bus per process, so a caller that runs several apps in sequence
/// calls this between them, beside
/// [`crate::property_store::discard_external_properties`].
pub fn discard_plugin_events() {
    if let Ok(mut bus) = BUS.lock() {
        bus.drain();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bus is one process-global channel, so its tests hold this to keep
    /// from draining each other's pushes.
    static SERIAL: Mutex<()> = Mutex::new(());

    /// The encoded events of a drain, in order.
    fn bytes_of(events: Vec<QueuedEvent>) -> Vec<Vec<u8>> {
        events
            .iter()
            .filter_map(|event| event.bytes().map(<[u8]>::to_vec))
            .collect()
    }

    #[test]
    fn an_event_says_which_form_it_travels_in() {
        let bytes = QueuedEvent::Bytes(vec![7, 8]);
        let value = QueuedEvent::Value(Box::new(3_u32));
        assert_eq!(bytes.bytes(), Some(&[7, 8][..]));
        assert_eq!(value.bytes(), None);
        assert_eq!(format!("{bytes:?}"), "Bytes([7, 8])");
        assert_eq!(format!("{value:?}"), "Value(..)");
    }

    #[test]
    fn a_value_travels_as_itself_beside_the_bytes() {
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        discard_plugin_events();
        assert!(push_plugin_event("test", vec![1]));
        assert!(push_plugin_value(Box::new(String::from("typed"))));
        assert!(plugin_events_pending());
        let mut drained = drain_plugin_events().into_iter();
        assert_eq!(
            drained.next().and_then(|e| e.bytes().map(<[u8]>::to_vec)),
            Some(vec![1])
        );
        match drained.next() {
            Some(QueuedEvent::Value(value)) => {
                assert_eq!(
                    value
                        .downcast::<String>()
                        .ok()
                        .as_deref()
                        .map(String::as_str),
                    Some("typed")
                );
            }
            other => panic!("expected the value back, got {other:?}"),
        }
        assert!(drained.next().is_none());
    }

    /// A bus with a small cap, so overflow takes a handful of pushes.
    fn small_bus() -> Bus {
        Bus::new(3, Duration::from_secs(5))
    }

    fn byte_events(bus: &mut Bus) -> Vec<Vec<u8>> {
        bytes_of(bus.drain())
    }

    #[test]
    fn a_source_at_its_cap_loses_its_oldest_event() {
        let mut bus = small_bus();
        let now = Instant::now();
        for i in 0..5_u8 {
            bus.push(Some("noisy"), QueuedEvent::Bytes(vec![i]), now);
        }
        assert_eq!(byte_events(&mut bus), vec![vec![2], vec![3], vec![4]]);
        // A drain empties the source's count, so it fills from zero again.
        for i in 0..3_u8 {
            assert!(
                bus.push(Some("noisy"), QueuedEvent::Bytes(vec![i]), now)
                    .is_none()
            );
        }
    }

    #[test]
    fn an_overflowing_source_costs_no_other_source_an_event() {
        let mut bus = small_bus();
        let now = Instant::now();
        bus.push(Some("quiet"), QueuedEvent::Bytes(vec![100]), now);
        bus.push(None, QueuedEvent::Value(Box::new(1_u8)), now);
        for i in 0..6_u8 {
            bus.push(Some("noisy"), QueuedEvent::Bytes(vec![i]), now);
        }
        bus.push(Some("quiet"), QueuedEvent::Bytes(vec![101]), now);
        let drained = bus.drain();
        assert!(matches!(drained[1], QueuedEvent::Value(_)), "{drained:?}");
        assert_eq!(
            bytes_of(drained),
            vec![vec![100], vec![3], vec![4], vec![5], vec![101]]
        );
    }

    #[test]
    fn overflow_warns_once_per_window_and_names_the_plugin() {
        let mut bus = small_bus();
        let start = Instant::now();
        let mut push_at = |at: Instant| bus.push(Some("noisy"), QueuedEvent::Bytes(vec![0]), at);
        for _ in 0..3 {
            assert!(push_at(start).is_none(), "under the cap is not an overflow");
        }
        let first = push_at(start).expect("the first overflow warns");
        assert_eq!(
            first,
            Overflow {
                source: "noisy".to_string(),
                dropped: 1
            }
        );
        let line = first.to_string();
        assert!(line.contains("plugin 'noisy'"), "{line}");
        assert!(line.contains("dropped its 1 oldest"), "{line}");

        // Inside the window the drops are counted, not said.
        for _ in 0..4 {
            assert!(push_at(start + Duration::from_secs(1)).is_none());
        }
        let later = push_at(start + Duration::from_secs(5)).expect("a new window warns again");
        assert_eq!(later.dropped, 5, "the four held back plus this one");
    }

    #[test]
    fn a_push_past_the_cap_on_the_process_bus_drops_and_warns() {
        static HEARD: Mutex<Vec<String>> = Mutex::new(Vec::new());
        fn hear(line: &str) {
            HEARD
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(line.to_string());
        }
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        discard_plugin_events();
        crate::output::add_listener(hear);
        for i in 0..SOURCE_EVENT_CAP + 2 {
            assert!(push_plugin_event(
                "runaway",
                (i as u32).to_le_bytes().to_vec()
            ));
        }
        let drained = bytes_of(drain_plugin_events());
        assert_eq!(drained.len(), SOURCE_EVENT_CAP);
        assert_eq!(
            drained[0],
            2_u32.to_le_bytes().to_vec(),
            "the two oldest went"
        );
        let heard = HEARD.lock().unwrap_or_else(|e| e.into_inner());
        let warnings: Vec<_> = heard
            .iter()
            .filter(|l| l.contains("plugin 'runaway'"))
            .collect();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn events_queue_report_pending_and_drain_in_order() {
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        discard_plugin_events();
        assert!(!plugin_events_pending());
        assert!(push_plugin_event("test", vec![1]));
        assert!(push_plugin_event("test", vec![2, 3]));
        assert!(plugin_events_pending());
        assert_eq!(bytes_of(drain_plugin_events()), vec![vec![1], vec![2, 3]]);
        assert!(!plugin_events_pending());
        assert!(drain_plugin_events().is_empty());
    }

    #[test]
    fn discard_empties_the_bus() {
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        discard_plugin_events();
        assert!(push_plugin_event("test", vec![9]));
        discard_plugin_events();
        assert!(!plugin_events_pending());
        assert!(drain_plugin_events().is_empty());
    }

    #[test]
    fn a_push_wakes_a_parked_loop() {
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        discard_plugin_events();
        // Stand-in for a backend's parked `Wait` state: a thread blocks on a
        // condvar until the waker fires, then drains the bus - the same
        // wake-then-tick sequence the real loops run.
        let parked = std::sync::Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let waker_side = std::sync::Arc::clone(&parked);
        set_plugin_event_waker(crate::app::EventLoopWaker(std::sync::Arc::new(move || {
            let (flag, cv) = &*waker_side;
            *flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        })));

        let loop_side = std::sync::Arc::clone(&parked);
        let parked_loop = std::thread::spawn(move || {
            let (flag, cv) = &*loop_side;
            let mut woken = flag.lock().unwrap_or_else(|e| e.into_inner());
            while !*woken {
                let (g, timed_out) = cv
                    .wait_timeout(woken, std::time::Duration::from_secs(10))
                    .unwrap_or_else(|e| e.into_inner());
                woken = g;
                assert!(!timed_out.timed_out(), "the push never woke the loop");
            }
            drain_plugin_events()
        });

        assert!(push_plugin_event("test", vec![5]));
        let delivered = parked_loop.join().expect("parked loop");
        assert_eq!(bytes_of(delivered), vec![vec![5]]);

        // Put the slot back so later tests see the uninstalled state.
        if let Ok(mut slot) = PLUGIN_EVENT_WAKER.lock() {
            *slot = None;
        }
    }

    #[test]
    fn an_undrained_event_counts_as_pending_work() {
        let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        discard_plugin_events();
        // A bare world carries no animation or frame-dirty resources, so with
        // an event queued the bus is what `work_pending` reports. Only the
        // monotonic direction is asserted against `work_pending` itself: the
        // sibling external-property bus is process-global too, and a parallel
        // test may hold a write in it while this one runs.
        let world = bevy_ecs::world::World::new();
        assert!(push_plugin_event("test", vec![7]));
        assert!(
            crate::tick::work_pending(&world),
            "a queued plugin event must report pending so a parked driver schedules a tick"
        );
        discard_plugin_events();
        assert!(!plugin_events_pending());
    }
}
