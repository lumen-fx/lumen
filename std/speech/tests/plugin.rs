//! The compiled-in shape: [`SpeechPlugin`] installed on a headless app, the
//! way `lumenc run` installs a declared module, driven from candela.
//!
//! The backend is a stand-in that makes no sound: it records what it was
//! asked to say, and an utterance lasts until the test ends it. What this
//! proves is the script's side end to end: the options reach the backend,
//! the id `speak` returns is the key the events carry, and `stop` ends what
//! was queued.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_candela_dev as _;
use lumen_core::app::App as EcsApp;
use lumen_core::property_store::{PropertyKey, PropertyStore, PropertyValue};
use lumen_ir::artifact::{self, CompiledApp, CompiledScript};
use lumen_ir::layout_ir::{Element, LayoutIR};
use lumen_runtime::{RunOptions, build_headless_app};
use lumen_speech::{SpeechPlugin, Synth, Utterance, VoiceInfo};

/// The app directory, the DOM snapshot, and the property store are
/// process-global, so the headless apps here run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

/// What the stand-in was asked, and whether its utterance is over.
#[derive(Default)]
struct Said {
    utterances: Vec<Utterance>,
    over: bool,
}

struct Silent(Arc<Mutex<Said>>);

impl Synth for Silent {
    fn start(&mut self, utterance: &Utterance) -> Result<(), String> {
        let mut said = self.0.lock().unwrap_or_else(|e| e.into_inner());
        said.utterances.push(utterance.clone());
        said.over = false;
        Ok(())
    }

    fn busy(&mut self) -> bool {
        !self.0.lock().unwrap_or_else(|e| e.into_inner()).over
    }

    fn cancel(&mut self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).over = true;
    }

    fn voices(&mut self) -> Result<Vec<VoiceInfo>, String> {
        Ok(vec![VoiceInfo {
            id: "com.example.alex".into(),
            name: "Alex".into(),
            lang: "en-US".into(),
        }])
    }
}

fn app(name: &str, plugin: SpeechPlugin, source: &str) -> EcsApp {
    let dir =
        std::env::temp_dir().join(format!("lumen-speech-plugin-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp app dir");
    std::fs::write(dir.join("lumen.toml"), "[mcp]\nport = 0\n").expect("lumen.toml");
    let bytes = artifact::serialize(&CompiledApp {
        ir: LayoutIR {
            root: Element {
                tag: "root".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        scripts: vec![CompiledScript {
            engine: "candela".to_string(),
            module: "lumen-candela-dev".to_string(),
            source: source.to_string(),
            bytecode: None,
            source_map: Default::default(),
        }],
        ..Default::default()
    })
    .expect("serialize artifact");
    let mut opts = RunOptions::new(&dir)
        .with_artifact_bytes(bytes)
        .with_plugin(plugin);
    opts.bounded = true;
    let (mut app, _window) = build_headless_app(opts).expect("build headless app");
    app.tick();
    app
}

fn signal(app: &EcsApp, name: &str) -> Option<String> {
    match app
        .world
        .resource::<PropertyStore>()
        .get(&PropertyKey::global(name))
    {
        Some(PropertyValue::Str(s)) => Some(s.to_string()),
        other => other.map(|v| format!("{v:?}")),
    }
}

/// Tick until `name` holds `want`, or give up after a few seconds.
fn wait_for(app: &mut EcsApp, name: &str, want: &str) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.tick();
        let seen = signal(app, name);
        if seen.as_deref() == Some(want) || Instant::now() > deadline {
            return seen;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

const SCRIPT: &str = r#"import "lumen.cdl";

fn on_start() {
    let first = speech::speak("Hello there", {"voice": "Alex", "rate": "1.5", "pitch": "0.5", "volume": "0.8"});
    let second = speech::speak("Second", {"rate": 0.9, "volume": 1.0});
    lumen::signal_set("ids", string(first) + "," + string(second));
    lumen::signal_set_bool("speaking", speech::is_speaking());
    let voices = speech::voices();
    let voice = voices[0] as {string: any};
    lumen::signal_set("voice", string(voice["name"]) + " " + string(voice["lang"]) + " " + string(voice["id"]));
}

fn on_speech_start(id: string) {
    lumen::signal_set("started", id);
    if id == "2" {
        speech::stop();
    }
}

fn on_speech_end(id: string, finished: bool) {
    lumen::signal_set("ended", id + " " + string(finished));
    lumen::signal_set_bool("speaking_after", speech::is_speaking());
    if id == "1" {
        lumen::signal_set("ended_first", string(finished));
    }
    if speech::is_speaking() == false {
        lumen::signal_set_bool("reading", false);
    }
}

fn main() {}
"#;

#[test]
fn speak_queues_reports_start_and_end_and_stop_ends_the_rest() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let said = Arc::new(Mutex::new(Said::default()));
    let backend = Arc::clone(&said);
    let mut app = app(
        "events",
        SpeechPlugin::with_backend(move || {
            Ok(Box::new(Silent(Arc::clone(&backend))) as Box<dyn Synth>)
        }),
        SCRIPT,
    );
    assert_eq!(signal(&app, "ids").as_deref(), Some("1,2"));
    assert_eq!(signal(&app, "speaking").as_deref(), Some("true"));
    assert_eq!(
        signal(&app, "voice").as_deref(),
        Some("Alex en-US com.example.alex")
    );
    assert_eq!(wait_for(&mut app, "started", "1").as_deref(), Some("1"));
    {
        let said = said.lock().unwrap();
        let first = &said.utterances[0];
        assert_eq!(first.text, "Hello there");
        assert_eq!(first.voice.as_deref(), Some("Alex"));
        assert_eq!((first.rate, first.pitch, first.volume), (1.5, 0.5, 0.8));
    }

    // The first finishes on its own; the second starts, and the script's
    // start handler stops it.
    said.lock().unwrap().over = true;
    assert_eq!(
        wait_for(&mut app, "ended", "2 false").as_deref(),
        Some("2 false")
    );
    assert_eq!(signal(&app, "started").as_deref(), Some("2"));
    assert_eq!(signal(&app, "ended_first").as_deref(), Some("true"));
    assert_eq!(said.lock().unwrap().utterances[1].text, "Second");
    assert_eq!(said.lock().unwrap().utterances[1].rate, 0.9);
    assert_eq!(signal(&app, "speaking_after").as_deref(), Some("false"));
    assert_eq!(signal(&app, "reading").as_deref(), Some("false"));
}

#[test]
fn a_missing_speech_service_raises_in_the_call() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let app = app(
        "missing",
        SpeechPlugin::with_backend(|| Err("Speech Dispatcher is not installed".to_string())),
        r#"import "lumen.cdl";

fn on_start() {
    lumen::signal_set("before", "ran");
    speech::speak("hi", {});
    lumen::signal_set("after", "ran");
}

fn main() {}
"#,
    );
    assert_eq!(signal(&app, "before").as_deref(), Some("ran"));
    assert_eq!(signal(&app, "after"), None, "the raise ends the handler");
}
