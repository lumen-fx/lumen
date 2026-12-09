//! AVSpeechSynthesizer, the speech service of macOS.
//!
//! The synthesizer lives on the module's speech thread. Whether it is still
//! speaking is read from `isSpeaking` rather than from a delegate, so no
//! Objective-C class is defined; the thread's run loop is run while an
//! utterance is spoken, which is where the synthesizer does its work when it
//! is driven from a thread other than the main one.
//!
//! The framework's calls are Objective-C message sends the compiler cannot
//! check, so this file is the one place the crate allows `unsafe`. Each one
//! goes to an object this file made or the framework handed it, with
//! arguments of the types the framework declares, from the one thread that
//! owns the synthesizer.

#![allow(unsafe_code)]

use std::time::Duration;

use objc2::rc::Retained;
use objc2_avf_audio::{
    AVSpeechBoundary, AVSpeechSynthesisVoice, AVSpeechSynthesizer, AVSpeechUtterance,
};
use objc2_foundation::{NSDate, NSRunLoop, NSString};

use crate::backend::{Synth, Utterance, VoiceInfo};

/// The rate AVSpeechUtterance speaks at normally, on its scale of 0 to 1
/// (`AVSpeechUtteranceDefaultSpeechRate`).
const NORMAL_RATE: f32 = 0.5;

pub(crate) fn open() -> Result<Box<dyn Synth>, String> {
    // SAFETY: a plain allocation of a framework class, on the thread that
    // keeps it.
    let synth = unsafe { AVSpeechSynthesizer::new() };
    Ok(Box::new(Apple { synth }))
}

struct Apple {
    synth: Retained<AVSpeechSynthesizer>,
}

/// A voice by identifier, else by name.
fn find_voice(wanted: &str) -> Option<Retained<AVSpeechSynthesisVoice>> {
    // SAFETY: class methods and property reads returning framework objects.
    unsafe {
        AVSpeechSynthesisVoice::voiceWithIdentifier(&NSString::from_str(wanted)).or_else(|| {
            AVSpeechSynthesisVoice::speechVoices()
                .iter()
                .find(|v| v.name().to_string() == wanted)
        })
    }
}

/// The module's rate, 0.1 to 10 around 1, on AVSpeechUtterance's 0 to 1
/// around 0.5: a tenth is the slowest, ten times the fastest.
fn av_rate(utterance: &Utterance) -> f32 {
    (NORMAL_RATE + utterance.rate_log() * NORMAL_RATE).clamp(0.0, 1.0)
}

impl Synth for Apple {
    fn start(&mut self, utterance: &Utterance) -> Result<(), String> {
        let text = NSString::from_str(&utterance.text);
        let voice = utterance.voice.as_deref().and_then(find_voice);
        // SAFETY: an utterance made here, set to values in the ranges the
        // framework documents, then handed to the synthesizer.
        unsafe {
            let said = AVSpeechUtterance::speechUtteranceWithString(&text);
            said.setRate(av_rate(utterance));
            said.setPitchMultiplier(utterance.pitch.clamp(0.5, 2.0));
            said.setVolume(utterance.volume);
            if let Some(voice) = &voice {
                said.setVoice(Some(voice));
            }
            self.synth.speakUtterance(&said);
        }
        Ok(())
    }

    fn busy(&mut self) -> bool {
        // SAFETY: a property read on the synthesizer.
        unsafe { self.synth.isSpeaking() }
    }

    fn cancel(&mut self) {
        // SAFETY: stopping the synthesizer this file made.
        unsafe {
            self.synth
                .stopSpeakingAtBoundary(AVSpeechBoundary::Immediate);
        }
    }

    fn voices(&mut self) -> Result<Vec<VoiceInfo>, String> {
        // SAFETY: a class method and property reads on the voices it returns.
        unsafe {
            Ok(AVSpeechSynthesisVoice::speechVoices()
                .iter()
                .map(|v| VoiceInfo {
                    id: v.identifier().to_string(),
                    name: v.name().to_string(),
                    lang: v.language().to_string(),
                })
                .collect())
        }
    }

    fn pump(&mut self, for_at_most: Duration) -> bool {
        let until = NSDate::dateWithTimeIntervalSinceNow(for_at_most.as_secs_f64());
        NSRunLoop::currentRunLoop().runUntilDate(&until);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rate_maps_onto_the_framework_scale() {
        let at = |rate| Utterance {
            id: 1,
            text: String::new(),
            voice: None,
            rate,
            pitch: 1.0,
            volume: 1.0,
        };
        assert_eq!(av_rate(&at(1.0)), 0.5);
        assert!((av_rate(&at(10.0)) - 1.0).abs() < 1e-6);
        assert!(av_rate(&at(0.1)).abs() < 1e-6);
    }
}
