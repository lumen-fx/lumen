//! Text to speech through the voices the system offers.
//!
//! Install [`SpeechPlugin`] and the app gains the `speech` namespace, in
//! every host:
//!
//! ```text
//! speech::speak(text, options) -> string   queue text, get its id
//! speech::stop()                           stop, and drop the queue
//! speech::voices() -> map[]                each voice's id, name and lang
//! speech::is_speaking() -> bool            something is spoken or queued
//! ```
//!
//! `options` takes `voice` (a voice's id or name), `rate` (0.1 to 10, 1
//! normal), `pitch` (0 to 2, 1 normal) and `volume` (0 to 1); a key it does
//! not know raises. Utterances are spoken one after another, and each one
//! reports through two events, each with its id first:
//! `on_speech_start(id)` when it begins, and `on_speech_end(id, finished)`
//! when it is over, `finished` false when [`speech::stop`] cut it off or
//! dropped it from the queue, or the service refused it.
//!
//! The service is the platform's own: Speech Dispatcher on Linux and the
//! BSDs, AVSpeechSynthesizer on macOS, and Windows.Media.SpeechSynthesis on
//! Windows. It is opened on the module's own thread at the first call, not
//! when the app starts, and a service that is not there raises in that call.
//! The web half is the browser's SpeechSynthesis with the same surface.
//!
//! ```toml
//! [dependencies]
//! lumen-speech = { bundled = true }
//! ```
//!
//! [`speech::stop`]: SpeechPlugin

#![deny(unsafe_code)]
#![warn(missing_docs)]

pub mod backend;
mod queue;

#[cfg(target_os = "macos")]
mod apple;
#[cfg(all(unix, not(target_os = "macos")))]
mod ssip;
#[cfg(windows)]
mod winrt;

use std::collections::HashMap;
use std::sync::Arc;

use lumen_module::lumen_core::app::{App, Plugin};
use lumen_module::lumen_script::{ScriptFn, ScriptFnAppExt, ScriptFnBody, ScriptValue};

pub use backend::{OpenSynth, Synth, Utterance, VoiceInfo};
use queue::Speech;

/// The web half's descriptor, which is where this module's functions are
/// declared.
pub const DESCRIPTOR: &str = include_str!("../web/lumen-addon.toml");

/// The module's name, as an app declares it.
pub const NAME: &str = "lumen-speech";

/// Text to speech for a Lumen app: install it and the `speech` functions
/// exist.
///
/// Ships as the bundled `lumen-speech` runtime module, and works the same
/// added as an ordinary plugin in a static build.
pub struct SpeechPlugin {
    open: OpenSynth,
}

impl Default for SpeechPlugin {
    fn default() -> Self {
        Self {
            open: Box::new(platform_synth),
        }
    }
}

impl std::fmt::Debug for SpeechPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeechPlugin").finish_non_exhaustive()
    }
}

impl SpeechPlugin {
    /// Speak through the backend `open` makes rather than the platform's
    /// own: another speech engine, or a stand-in in a test that must make no
    /// sound. `open` runs on the module's speech thread, at the first call.
    #[must_use]
    pub fn with_backend(
        open: impl Fn() -> Result<Box<dyn Synth>, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            open: Box::new(open),
        }
    }
}

impl Plugin for SpeechPlugin {
    fn build(self, app: &mut App) {
        match script_fns(&Speech::new(self.open)) {
            Ok(fns) => {
                app.add_script_fns(fns);
            }
            Err(reason) => eprintln!("lumen-runtime: {reason}"),
        }
    }
}

/// The platform's speech service.
#[cfg(target_os = "macos")]
fn platform_synth() -> Result<Box<dyn Synth>, String> {
    apple::open()
}

/// The platform's speech service.
#[cfg(windows)]
fn platform_synth() -> Result<Box<dyn Synth>, String> {
    winrt::open()
}

/// The platform's speech service.
#[cfg(all(unix, not(target_os = "macos")))]
fn platform_synth() -> Result<Box<dyn Synth>, String> {
    ssip::open()
}

/// The options a script handed `speak`, checked and put in range.
fn utterance(id: u64, text: String, options: &ScriptValue) -> Result<Utterance, String> {
    let mut utterance = Utterance {
        id,
        text,
        voice: None,
        rate: 1.0,
        pitch: 1.0,
        volume: 1.0,
    };
    let empty = HashMap::new();
    let options = match options {
        ScriptValue::Map(map) => map,
        ScriptValue::Unit => &empty,
        other => {
            return Err(format!(
                "speech::speak: the options are {}, not a map",
                kind_of(other)
            ));
        }
    };
    // A number, or a number written as text: a candela map literal holds
    // one value type, so a map that names a voice carries its numbers as
    // text.
    let number = |key: &str, value: &ScriptValue| {
        let n = match value {
            ScriptValue::I64(n) => Some(*n as f64),
            ScriptValue::F64(n) => Some(*n),
            ScriptValue::Str(text) => text.trim().parse::<f64>().ok(),
            _ => None,
        };
        n.filter(|n| n.is_finite())
            .map(|n| n as f32)
            .ok_or_else(|| format!("speech::speak: `{key}` is not a number"))
    };
    for (key, value) in options {
        match key.as_str() {
            "voice" => match value {
                ScriptValue::Str(name) if !name.is_empty() => utterance.voice = Some(name.clone()),
                ScriptValue::Str(_) | ScriptValue::Unit => {}
                _ => return Err("speech::speak: `voice` is not text".to_string()),
            },
            "rate" => utterance.rate = number(key, value)?.clamp(0.1, 10.0),
            "pitch" => utterance.pitch = number(key, value)?.clamp(0.0, 2.0),
            "volume" => utterance.volume = number(key, value)?.clamp(0.0, 1.0),
            other => {
                return Err(format!(
                    "speech::speak: no option `{other}`; the options are voice, rate, pitch and \
                     volume"
                ));
            }
        }
    }
    Ok(utterance)
}

/// What a script value is, as an error message names it.
fn kind_of(value: &ScriptValue) -> &'static str {
    match value {
        ScriptValue::Unit => "null",
        ScriptValue::Bool(_) => "a bool",
        ScriptValue::I64(_) => "an int",
        ScriptValue::F64(_) => "a float",
        ScriptValue::Str(_) => "a string",
        ScriptValue::Array(_) => "a list",
        ScriptValue::Map(_) => "a map",
    }
}

/// The four functions, bound to `speech`.
fn script_fns(speech: &Speech) -> Result<Vec<ScriptFn>, String> {
    let speak: ScriptFnBody = {
        let speech = speech.clone();
        Arc::new(move |cx| {
            let id = speech.next_id();
            let utterance = utterance(id, cx.str_arg(0), &cx.arg(1))?;
            speech
                .speak(utterance)
                .map(|()| ScriptValue::Str(id.to_string()))
                .map_err(|e| format!("speech::speak: {e}"))
        })
    };
    let stop: ScriptFnBody = {
        let speech = speech.clone();
        Arc::new(move |_| {
            speech.stop();
            Ok(ScriptValue::Unit)
        })
    };
    let voices: ScriptFnBody = {
        let speech = speech.clone();
        Arc::new(move |_| {
            let voices = speech
                .voices()
                .map_err(|e| format!("speech::voices: {e}"))?;
            Ok(ScriptValue::Array(
                voices
                    .into_iter()
                    .map(|v| {
                        ScriptValue::Map(HashMap::from([
                            ("id".to_string(), ScriptValue::Str(v.id)),
                            ("name".to_string(), ScriptValue::Str(v.name)),
                            ("lang".to_string(), ScriptValue::Str(v.lang)),
                        ]))
                    })
                    .collect(),
            ))
        })
    };
    let is_speaking: ScriptFnBody = {
        let speech = speech.clone();
        Arc::new(move |_| Ok(ScriptValue::Bool(speech.is_speaking())))
    };
    lumen_module::web_half_fns(
        NAME,
        DESCRIPTOR,
        vec![
            ("speak".into(), speak),
            ("stop".into(), stop),
            ("voices".into(), voices),
            ("is_speaking".into(), is_speaking),
        ],
    )
}

lumen_module::lumen_module!("lumen-speech", |_config: lumen_module::ModuleConfig| {
    SpeechPlugin::default()
});

#[cfg(test)]
mod tests {
    use super::*;

    fn options(pairs: &[(&str, ScriptValue)]) -> ScriptValue {
        ScriptValue::Map(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.clone()))
                .collect(),
        )
    }

    #[test]
    fn the_desktop_half_answers_every_function_the_web_half_declares() {
        let speech = Speech::new(Box::new(|| Err("no backend in this test".to_string())));
        let fns = script_fns(&speech).expect("every function has a body");
        let declared =
            lumen_module::describe_web_half(NAME, DESCRIPTOR).expect("the descriptor reads");
        let names: Vec<&str> = fns.iter().map(|f| f.name.as_str()).collect();
        let expected: Vec<&str> = declared.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn options_default_to_normal_and_are_clamped_into_range() {
        let plain = utterance(1, "hi".into(), &ScriptValue::Unit).unwrap();
        assert_eq!(
            (
                plain.voice.as_deref(),
                plain.rate,
                plain.pitch,
                plain.volume
            ),
            (None, 1.0, 1.0, 1.0)
        );
        let wild = utterance(
            2,
            "hi".into(),
            &options(&[
                ("voice", ScriptValue::Str("Alex".into())),
                ("rate", ScriptValue::F64(40.0)),
                ("pitch", ScriptValue::I64(-3)),
                ("volume", ScriptValue::F64(0.25)),
            ]),
        )
        .unwrap();
        assert_eq!(
            (wild.voice.as_deref(), wild.rate, wild.pitch, wild.volume),
            (Some("Alex"), 10.0, 0.0, 0.25)
        );
        let as_text = utterance(
            3,
            "hi".into(),
            &options(&[
                ("voice", ScriptValue::Str("Alex".into())),
                ("rate", ScriptValue::Str(" 1.5 ".into())),
            ]),
        )
        .unwrap();
        assert_eq!(
            (as_text.voice.as_deref(), as_text.rate),
            (Some("Alex"), 1.5)
        );
        let empty_voice = utterance(
            3,
            "hi".into(),
            &options(&[("voice", ScriptValue::Str(String::new()))]),
        )
        .unwrap();
        assert_eq!(empty_voice.voice, None);
    }

    #[test]
    fn an_option_that_is_not_one_raises() {
        let error =
            utterance(1, "hi".into(), &options(&[("speed", ScriptValue::I64(2))])).unwrap_err();
        assert!(error.contains("no option `speed`"), "{error}");
        let error = utterance(
            1,
            "hi".into(),
            &options(&[("rate", ScriptValue::Str("fast".into()))]),
        )
        .unwrap_err();
        assert!(error.contains("`rate` is not a number"), "{error}");
        let error = utterance(
            1,
            "hi".into(),
            &options(&[("pitch", ScriptValue::Bool(true))]),
        )
        .unwrap_err();
        assert!(error.contains("`pitch` is not a number"), "{error}");
        let error =
            utterance(1, "hi".into(), &options(&[("voice", ScriptValue::I64(1))])).unwrap_err();
        assert!(error.contains("`voice` is not text"), "{error}");
        let error = utterance(1, "hi".into(), &ScriptValue::I64(1)).unwrap_err();
        assert_eq!(error, "speech::speak: the options are an int, not a map");
        let error = utterance(1, "hi".into(), &ScriptValue::Str("fast".into())).unwrap_err();
        assert_eq!(error, "speech::speak: the options are a string, not a map");
    }
}
