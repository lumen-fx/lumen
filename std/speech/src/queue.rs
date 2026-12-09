//! The speech thread: the queue, the backend, and the events.
//!
//! A script's call never waits on speech. `speak` hands the utterance to the
//! module's own thread and returns its id; the thread speaks the queue one
//! utterance at a time and reports each start and end on the plugin-event
//! bus, which wakes the app. The thread starts at the first call and holds
//! the backend for the rest of the run; the first call also waits for the
//! backend to open, so a service that is not there raises in that call
//! rather than going quiet.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumen_module::lumen_script::{PluginEvent, ScriptValue, push_plugin_event};

use crate::backend::{OpenSynth, Synth, Utterance, VoiceInfo};

/// How often the thread asks the backend whether it is still speaking.
const POLL: Duration = Duration::from_millis(20);

/// Delivers one event to the script: its name, the utterance id, the values
/// after it.
type Emit = Arc<dyn Fn(&str, u64, Vec<ScriptValue>) + Send + Sync>;

/// What a call asks of the speech thread.
enum Cmd {
    Open(Sender<Result<(), String>>),
    Speak(Utterance),
    Stop,
    Voices(Sender<Result<Vec<VoiceInfo>, String>>),
}

/// The module's handle on the speech thread, shared by every function.
#[derive(Clone)]
pub(crate) struct Speech {
    inner: Arc<Inner>,
}

struct Inner {
    open: Arc<OpenSynth>,
    emit: Emit,
    tx: Mutex<Option<Sender<Cmd>>>,
    /// Whether the backend has opened once; it then stays open.
    opened: AtomicBool,
    next: AtomicU64,
    /// The ids of utterances accepted and not yet ended.
    pending: Pending,
}

impl Speech {
    pub(crate) fn new(open: OpenSynth) -> Self {
        Self::with_emit(open, Arc::new(emit_on_bus))
    }

    fn with_emit(open: OpenSynth, emit: Emit) -> Self {
        Self {
            inner: Arc::new(Inner {
                open: Arc::new(open),
                emit,
                tx: Mutex::new(None),
                opened: AtomicBool::new(false),
                next: AtomicU64::new(1),
                pending: Pending::default(),
            }),
        }
    }

    /// The id the next utterance gets.
    pub(crate) fn next_id(&self) -> u64 {
        self.inner.next.fetch_add(1, Ordering::Relaxed)
    }

    /// Send `cmd` to the speech thread, starting it if this is the first.
    fn send(&self, cmd: Cmd) -> Result<(), String> {
        let mut tx = self.inner.tx.lock().unwrap_or_else(|e| e.into_inner());
        let sender = tx.get_or_insert_with(|| {
            let (sender, receiver) = channel();
            let open = Arc::clone(&self.inner.open);
            let emit = Arc::clone(&self.inner.emit);
            let pending = self.inner.pending.clone();
            let _ = std::thread::Builder::new()
                .name("lumen-speech".to_string())
                .spawn(move || run(&open, &receiver, &Ended { emit, pending }));
            sender
        });
        sender.send(cmd).map_err(|_| {
            *tx = None;
            "the speech thread stopped".to_string()
        })
    }

    /// Open the backend if it never has, and say why not when it cannot.
    fn ensure_open(&self) -> Result<(), String> {
        if self.inner.opened.load(Ordering::Acquire) {
            return Ok(());
        }
        let (reply, answer) = channel();
        self.send(Cmd::Open(reply))?;
        answer
            .recv()
            .map_err(|_| "the speech thread stopped".to_string())??;
        self.inner.opened.store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) fn speak(&self, utterance: Utterance) -> Result<(), String> {
        self.ensure_open()?;
        let id = utterance.id;
        self.inner.pending.add(id);
        self.send(Cmd::Speak(utterance)).inspect_err(|_| {
            self.inner.pending.remove(id);
        })
    }

    pub(crate) fn stop(&self) {
        // Nothing to stop on a thread that never started.
        let started = self
            .inner
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if started {
            // Nothing is spoken or queued from here on, which a call right
            // after this one reads before the speech thread has caught up.
            // The thread still reports each dropped utterance's end.
            self.inner.pending.clear();
            let _ = self.send(Cmd::Stop);
        }
    }

    pub(crate) fn voices(&self) -> Result<Vec<VoiceInfo>, String> {
        let (reply, answer) = channel();
        self.send(Cmd::Voices(reply))?;
        answer
            .recv()
            .map_err(|_| "the speech thread stopped".to_string())?
    }

    pub(crate) fn is_speaking(&self) -> bool {
        !self.inner.pending.is_empty()
    }
}

/// The ids of the utterances accepted and not yet ended, shared between the
/// calls and the speech thread. A set rather than a count, so `stop` can
/// empty it at once without the ends it then reports taking a later
/// utterance's place off it.
#[derive(Clone, Default)]
struct Pending(Arc<Mutex<HashSet<u64>>>);

impl Pending {
    fn ids(&self) -> std::sync::MutexGuard<'_, HashSet<u64>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, id: u64) {
        self.ids().insert(id);
    }

    fn remove(&self, id: u64) {
        self.ids().remove(&id);
    }

    fn clear(&self) {
        self.ids().clear();
    }

    fn is_empty(&self) -> bool {
        self.ids().is_empty()
    }
}

/// The script's handlers, by the generic route every module event takes,
/// keyed by the utterance id.
fn emit_on_bus(event: &str, id: u64, args: Vec<ScriptValue>) {
    push_plugin_event(PluginEvent::Call {
        event: event.to_string(),
        key: id.to_string(),
        fallback: event.to_string(),
        args,
    });
}

/// Reports starts and ends, and keeps the count `is_speaking` reads.
struct Ended {
    emit: Emit,
    pending: Pending,
}

impl Ended {
    fn started(&self, id: u64) {
        (self.emit)("on_speech_start", id, Vec::new());
    }

    fn ended(&self, id: u64, finished: bool) {
        // Down first: a handler that asks `is_speaking` on the last end
        // hears false.
        self.pending.remove(id);
        (self.emit)("on_speech_end", id, vec![ScriptValue::Bool(finished)]);
    }
}

/// The backend, opened at the first need and kept.
struct Backend<'a> {
    open: &'a OpenSynth,
    synth: Option<Box<dyn Synth>>,
}

impl Backend<'_> {
    fn get(&mut self) -> Result<&mut Box<dyn Synth>, String> {
        if self.synth.is_none() {
            self.synth = Some((self.open)()?);
        }
        Ok(self.synth.as_mut().expect("opened above"))
    }
}

/// The speech thread's loop, until every handle on it is gone.
fn run(open: &OpenSynth, commands: &Receiver<Cmd>, events: &Ended) {
    let mut backend = Backend { open, synth: None };
    let mut queue: VecDeque<Utterance> = VecDeque::new();
    let mut current: Option<u64> = None;
    loop {
        let cmd = if current.is_some() {
            let pumped = backend.synth.as_mut().is_some_and(|s| s.pump(POLL));
            if pumped {
                match commands.try_recv() {
                    Ok(cmd) => Some(cmd),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => break,
                }
            } else {
                match commands.recv_timeout(POLL) {
                    Ok(cmd) => Some(cmd),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        } else {
            match commands.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };
        match cmd {
            None => {}
            Some(Cmd::Open(reply)) => {
                let _ = reply.send(backend.get().map(|_| ()));
            }
            Some(Cmd::Speak(utterance)) => queue.push_back(utterance),
            Some(Cmd::Stop) => {
                if let Some(id) = current.take() {
                    if let Some(synth) = backend.synth.as_mut() {
                        synth.cancel();
                    }
                    events.ended(id, false);
                }
                for dropped in queue.drain(..) {
                    events.ended(dropped.id, false);
                }
            }
            Some(Cmd::Voices(reply)) => {
                let _ = reply.send(backend.get().and_then(|s| s.voices()));
            }
        }
        if let Some(id) = current
            && !backend.synth.as_mut().is_some_and(|s| s.busy())
        {
            current = None;
            // A service that went away mid-utterance did not finish it.
            let finished = backend.synth.as_mut().is_some_and(|s| s.alive());
            events.ended(id, finished);
        }
        while current.is_none() {
            let Some(next) = queue.pop_front() else {
                break;
            };
            // A service that went away is opened again, so one that
            // restarted speaks the rest.
            if backend.synth.as_mut().is_some_and(|s| !s.alive()) {
                backend.synth = None;
            }
            match backend.get().and_then(|s| s.start(&next)) {
                Ok(()) => {
                    current = Some(next.id);
                    events.started(next.id);
                }
                Err(reason) => {
                    lumen_module::lumen_core::warn_line!("lumen-speech: {reason}");
                    events.ended(next.id, false);
                }
            }
        }
    }
    if current.is_some()
        && let Some(synth) = backend.synth.as_mut()
    {
        synth.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use super::*;

    /// A backend that speaks nothing: an utterance lasts until the test says
    /// it is over.
    #[derive(Default)]
    struct Script {
        started: Vec<Utterance>,
        done: bool,
        cancels: usize,
        refuse: bool,
    }

    struct Fake(Arc<Mutex<Script>>);

    impl Synth for Fake {
        fn start(&mut self, utterance: &Utterance) -> Result<(), String> {
            let mut s = self.0.lock().unwrap();
            if s.refuse {
                return Err("the synthesizer refused".to_string());
            }
            s.started.push(utterance.clone());
            s.done = false;
            Ok(())
        }
        fn busy(&mut self) -> bool {
            !self.0.lock().unwrap().done
        }
        fn cancel(&mut self) {
            let mut s = self.0.lock().unwrap();
            s.cancels += 1;
            s.done = true;
        }
        fn voices(&mut self) -> Result<Vec<VoiceInfo>, String> {
            Ok(vec![VoiceInfo {
                id: "fake".into(),
                name: "Fake".into(),
                lang: "en-US".into(),
            }])
        }
    }

    type Log = Arc<Mutex<Vec<(String, u64, Vec<ScriptValue>)>>>;

    fn speech(script: &Arc<Mutex<Script>>) -> (Speech, Log) {
        let log: Log = Arc::default();
        let script = Arc::clone(script);
        let sink = Arc::clone(&log);
        let speech = Speech::with_emit(
            Box::new(move || Ok(Box::new(Fake(Arc::clone(&script))) as Box<dyn Synth>)),
            Arc::new(move |event, id, args| {
                sink.lock().unwrap().push((event.to_string(), id, args));
            }),
        );
        (speech, log)
    }

    fn utterance(speech: &Speech, text: &str) -> Utterance {
        Utterance {
            id: speech.next_id(),
            text: text.to_string(),
            voice: None,
            rate: 1.0,
            pitch: 1.0,
            volume: 1.0,
        }
    }

    fn wait_for(log: &Log, count: usize) -> Vec<(String, u64, Vec<ScriptValue>)> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let seen = log.lock().unwrap().clone();
            if seen.len() >= count || Instant::now() > deadline {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn event(name: &str, id: u64, args: Vec<ScriptValue>) -> (String, u64, Vec<ScriptValue>) {
        (name.to_string(), id, args)
    }

    #[test]
    fn utterances_are_spoken_in_turn_and_each_starts_and_ends() {
        let script = Arc::new(Mutex::new(Script::default()));
        let (speech, log) = speech(&script);
        assert!(!speech.is_speaking());
        let one = utterance(&speech, "one");
        let two = utterance(&speech, "two");
        speech.speak(one.clone()).unwrap();
        speech.speak(two.clone()).unwrap();
        assert!(speech.is_speaking());
        assert_eq!(
            wait_for(&log, 1),
            vec![event("on_speech_start", one.id, vec![])]
        );
        // The second waits for the first.
        std::thread::sleep(POLL * 3);
        assert_eq!(script.lock().unwrap().started, vec![one.clone()]);
        script.lock().unwrap().done = true;
        assert_eq!(
            wait_for(&log, 3),
            vec![
                event("on_speech_start", one.id, vec![]),
                event("on_speech_end", one.id, vec![ScriptValue::Bool(true)]),
                event("on_speech_start", two.id, vec![]),
            ]
        );
        script.lock().unwrap().done = true;
        assert_eq!(wait_for(&log, 4).len(), 4);
        assert!(!speech.is_speaking());
        assert_eq!(script.lock().unwrap().started, vec![one, two]);
    }

    #[test]
    fn stop_cuts_off_the_current_one_and_drops_the_queue() {
        let script = Arc::new(Mutex::new(Script::default()));
        let (speech, log) = speech(&script);
        let one = utterance(&speech, "one");
        let two = utterance(&speech, "two");
        speech.speak(one.clone()).unwrap();
        speech.speak(two.clone()).unwrap();
        wait_for(&log, 1);
        speech.stop();
        assert_eq!(
            wait_for(&log, 3),
            vec![
                event("on_speech_start", one.id, vec![]),
                event("on_speech_end", one.id, vec![ScriptValue::Bool(false)]),
                event("on_speech_end", two.id, vec![ScriptValue::Bool(false)]),
            ]
        );
        assert_eq!(script.lock().unwrap().cancels, 1);
        assert!(!speech.is_speaking());
    }

    /// A backend whose cancel waits until the test lets it go, so the test
    /// can look at the module while the speech thread is still stopping.
    struct SlowCancel(Arc<Mutex<Receiver<()>>>);

    impl Synth for SlowCancel {
        fn start(&mut self, _: &Utterance) -> Result<(), String> {
            Ok(())
        }
        fn busy(&mut self) -> bool {
            true
        }
        fn cancel(&mut self) {
            let _ = self.0.lock().unwrap().recv_timeout(Duration::from_secs(5));
        }
        fn voices(&mut self) -> Result<Vec<VoiceInfo>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn nothing_is_speaking_the_moment_stop_returns() {
        let (release, gate) = channel();
        let gate = Arc::new(Mutex::new(gate));
        let log: Log = Arc::default();
        let sink = Arc::clone(&log);
        let speech = Speech::with_emit(
            Box::new(move || Ok(Box::new(SlowCancel(Arc::clone(&gate))) as Box<dyn Synth>)),
            Arc::new(move |event, id, args| {
                sink.lock().unwrap().push((event.to_string(), id, args));
            }),
        );
        let one = utterance(&speech, "one");
        let two = utterance(&speech, "two");
        speech.speak(one.clone()).unwrap();
        speech.speak(two.clone()).unwrap();
        wait_for(&log, 1);
        speech.stop();
        // The speech thread is still inside the backend's cancel.
        assert!(!speech.is_speaking());
        // One queued after the stop is speaking, and the ends the stop
        // reports do not take it off.
        let three = utterance(&speech, "three");
        speech.speak(three.clone()).unwrap();
        release.send(()).unwrap();
        assert_eq!(
            wait_for(&log, 4),
            vec![
                event("on_speech_start", one.id, vec![]),
                event("on_speech_end", one.id, vec![ScriptValue::Bool(false)]),
                event("on_speech_end", two.id, vec![ScriptValue::Bool(false)]),
                event("on_speech_start", three.id, vec![]),
            ]
        );
        assert!(speech.is_speaking());
    }

    /// A backend whose service goes away while it speaks: busy and alive
    /// both turn false once `gone` is set.
    struct Lost(Arc<AtomicBool>);

    impl Synth for Lost {
        fn start(&mut self, _: &Utterance) -> Result<(), String> {
            Ok(())
        }
        fn busy(&mut self) -> bool {
            !self.0.load(Ordering::Acquire)
        }
        fn alive(&mut self) -> bool {
            !self.0.load(Ordering::Acquire)
        }
        fn cancel(&mut self) {}
        fn voices(&mut self) -> Result<Vec<VoiceInfo>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn a_service_that_goes_away_ends_the_utterance_unfinished_and_is_opened_again() {
        let opens = Arc::new(AtomicUsize::new(0));
        let gone = Arc::new(AtomicBool::new(false));
        let log: Log = Arc::default();
        let sink = Arc::clone(&log);
        let (counted, flag) = (Arc::clone(&opens), Arc::clone(&gone));
        let speech = Speech::with_emit(
            Box::new(move || {
                counted.fetch_add(1, Ordering::Relaxed);
                // The service restarted: the new connection is alive.
                flag.store(false, Ordering::Release);
                Ok(Box::new(Lost(Arc::clone(&flag))) as Box<dyn Synth>)
            }),
            Arc::new(move |event, id, args| {
                sink.lock().unwrap().push((event.to_string(), id, args));
            }),
        );
        let one = utterance(&speech, "one");
        speech.speak(one.clone()).unwrap();
        wait_for(&log, 1);
        gone.store(true, Ordering::Release);
        let two = utterance(&speech, "two");
        speech.speak(two.clone()).unwrap();
        assert_eq!(
            wait_for(&log, 3),
            vec![
                event("on_speech_start", one.id, vec![]),
                event("on_speech_end", one.id, vec![ScriptValue::Bool(false)]),
                event("on_speech_start", two.id, vec![]),
            ]
        );
        assert_eq!(opens.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_refused_utterance_ends_unfinished() {
        let script = Arc::new(Mutex::new(Script {
            refuse: true,
            ..Script::default()
        }));
        let (speech, log) = speech(&script);
        let one = utterance(&speech, "one");
        speech.speak(one.clone()).unwrap();
        assert_eq!(
            wait_for(&log, 1),
            vec![event(
                "on_speech_end",
                one.id,
                vec![ScriptValue::Bool(false)]
            )]
        );
        assert!(!speech.is_speaking());
    }

    #[test]
    fn a_backend_that_does_not_open_raises_in_the_call_and_is_tried_again() {
        let tries = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&tries);
        let speech = Speech::with_emit(
            Box::new(move || {
                counted.fetch_add(1, Ordering::Relaxed);
                Err("speech-dispatcher is not running".to_string())
            }),
            Arc::new(|_, _, _| {}),
        );
        let one = utterance(&speech, "one");
        assert_eq!(
            speech.speak(one.clone()),
            Err("speech-dispatcher is not running".to_string())
        );
        assert!(!speech.is_speaking());
        assert_eq!(
            speech.voices(),
            Err("speech-dispatcher is not running".to_string())
        );
        assert!(speech.speak(one).is_err());
        assert_eq!(tries.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn voices_come_from_the_backend_and_stop_before_any_call_is_nothing() {
        let script = Arc::new(Mutex::new(Script::default()));
        let (speech, _log) = speech(&script);
        speech.stop();
        assert_eq!(speech.voices().unwrap()[0].lang, "en-US");
    }
}
