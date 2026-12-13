//! What a speech backend does, and what the module hands it.
//!
//! The module keeps the queue itself and gives a backend one utterance at a
//! time: [`Synth::start`] begins it, [`Synth::busy`] says whether it is still
//! being spoken, and [`Synth::cancel`] cuts it off. That is the whole
//! contract, which is why every platform's speech service fits it, and why a
//! test can stand in for one with a few lines.
//!
//! A backend lives on the module's own speech thread and never leaves it, so
//! it need not be `Send`: the platform objects behind one are often tied to
//! the thread that made them.

use std::time::Duration;

/// One utterance, with what the script asked for already in range.
#[derive(Debug, Clone, PartialEq)]
pub struct Utterance {
    /// The id the script was given for it.
    pub id: u64,
    /// The text to speak.
    pub text: String,
    /// A voice's id or name, or `None` for the system's default voice. A name
    /// no voice has speaks in the default voice.
    pub voice: Option<String>,
    /// Speaking rate: 1 is normal, 0.1 the slowest, 10 the fastest.
    pub rate: f32,
    /// Pitch: 1 is normal, 0 the lowest, 2 the highest.
    pub pitch: f32,
    /// Volume: 0 is silent, 1 full.
    pub volume: f32,
}

impl Utterance {
    /// The rate as a fraction of the way from the slowest to normal (below
    /// 0) or from normal to the fastest (above 0), on a log scale: -1 is 0.1,
    /// 0 is 1, 1 is 10. Backends whose scale is linear around a normal value
    /// map this onto it.
    #[must_use]
    pub fn rate_log(&self) -> f32 {
        self.rate.clamp(0.1, 10.0).log10()
    }
}

/// One voice a backend offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceInfo {
    /// What names it uniquely to the backend.
    pub id: String,
    /// What a person reads.
    pub name: String,
    /// Its language, as a BCP 47 tag such as `en-US`; empty when the backend
    /// does not say.
    pub lang: String,
}

/// A platform speech service, driven one utterance at a time.
pub trait Synth {
    /// Begin speaking `utterance`. Called only when nothing is being spoken.
    ///
    /// # Errors
    ///
    /// The service refused it; the utterance ends unfinished.
    fn start(&mut self, utterance: &Utterance) -> Result<(), String>;

    /// Whether the utterance [`Self::start`] began is still being spoken.
    fn busy(&mut self) -> bool;

    /// Stop speaking at once.
    fn cancel(&mut self);

    /// The voices there are.
    ///
    /// # Errors
    ///
    /// The service did not answer.
    fn voices(&mut self) -> Result<Vec<VoiceInfo>, String>;

    /// Whether the service is still there to speak to. A backend whose
    /// connection closed answers false; the module then ends what was being
    /// spoken as unfinished and opens the service afresh for the next
    /// utterance, so a service that restarted is picked up again. The default
    /// is a backend that cannot lose its service.
    fn alive(&mut self) -> bool {
        true
    }

    /// Spend up to `for_at_most` here while an utterance is being spoken,
    /// before the module asks [`Self::busy`] again, and say whether the time
    /// was spent. A service that delivers its news on the thread's run loop
    /// runs the loop here; the default spends nothing, and the module waits
    /// for its own commands instead.
    fn pump(&mut self, for_at_most: Duration) -> bool {
        let _ = for_at_most;
        false
    }
}

/// Makes the backend, on the speech thread, the first time it is needed.
pub type OpenSynth = Box<dyn Fn() -> Result<Box<dyn Synth>, String> + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rate_maps_onto_a_log_scale() {
        let at = |rate| Utterance {
            id: 1,
            text: String::new(),
            voice: None,
            rate,
            pitch: 1.0,
            volume: 1.0,
        };
        assert_eq!(at(1.0).rate_log(), 0.0);
        assert!((at(10.0).rate_log() - 1.0).abs() < 1e-6);
        assert!((at(0.1).rate_log() + 1.0).abs() < 1e-6);
        assert!((at(50.0).rate_log() - 1.0).abs() < 1e-6);
    }
}
