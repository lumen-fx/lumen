//! Windows.Media.SpeechSynthesis, the speech service of Windows 10 and
//! later.
//!
//! The synthesizer renders an utterance to an audio stream, and a media
//! player plays it; the player's ended and failed events are what end the
//! utterance. Both objects live on the module's speech thread, and the
//! WinRT runtime is brought up for that thread on first use.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Foundation::TypedEventHandler;
use windows::Media::Core::MediaSource;
use windows::Media::Playback::MediaPlayer;
use windows::Media::SpeechSynthesis::{SpeechSynthesizer, VoiceInformation};
use windows::core::HSTRING;

use crate::backend::{Synth, Utterance, VoiceInfo};

pub(crate) fn open() -> Result<Box<dyn Synth>, String> {
    let synth = SpeechSynthesizer::new().map_err(|e| format!("Windows speech: {e}"))?;
    Ok(Box::new(Windows {
        synth,
        playing: None,
    }))
}

struct Windows {
    synth: SpeechSynthesizer,
    /// The player of the utterance being spoken, and whether it is over.
    playing: Option<(MediaPlayer, Arc<AtomicBool>)>,
}

/// The installed voice whose id or display name is `wanted`.
fn find_voice(wanted: &str) -> windows::core::Result<Option<VoiceInformation>> {
    for voice in SpeechSynthesizer::AllVoices()? {
        if voice.Id()? == wanted || voice.DisplayName()? == wanted {
            return Ok(Some(voice));
        }
    }
    Ok(None)
}

impl Windows {
    fn speak(&mut self, utterance: &Utterance) -> windows::core::Result<()> {
        let options = self.synth.Options()?;
        // SpeakingRate runs 0.5 to 6 around 1, AudioPitch 0 to 2 around 1,
        // AudioVolume 0 to 1.
        options.SetSpeakingRate(f64::from(utterance.rate).clamp(0.5, 6.0))?;
        options.SetAudioPitch(f64::from(utterance.pitch))?;
        options.SetAudioVolume(f64::from(utterance.volume))?;
        let voice = match utterance.voice.as_deref() {
            Some(wanted) => find_voice(wanted)?,
            None => None,
        };
        // A name no voice has, and none at all, speak in the default voice.
        let voice = match voice {
            Some(voice) => voice,
            None => SpeechSynthesizer::DefaultVoice()?,
        };
        self.synth.SetVoice(&voice)?;
        let stream = self
            .synth
            .SynthesizeTextToStreamAsync(&HSTRING::from(utterance.text.as_str()))?
            .join()?;
        let source = MediaSource::CreateFromStream(&stream, &stream.ContentType()?)?;
        let player = MediaPlayer::new()?;
        player.SetAutoPlay(false)?;
        let over = Arc::new(AtomicBool::new(false));
        let ended = Arc::clone(&over);
        player.MediaEnded(&TypedEventHandler::new(move |_, _| {
            ended.store(true, Ordering::Release);
            Ok(())
        }))?;
        let failed = Arc::clone(&over);
        player.MediaFailed(&TypedEventHandler::new(move |_, _| {
            failed.store(true, Ordering::Release);
            Ok(())
        }))?;
        player.SetSource(&source)?;
        player.Play()?;
        self.playing = Some((player, over));
        Ok(())
    }
}

impl Synth for Windows {
    fn start(&mut self, utterance: &Utterance) -> Result<(), String> {
        self.speak(utterance)
            .map_err(|e| format!("Windows speech: {e}"))
    }

    fn busy(&mut self) -> bool {
        self.playing
            .as_ref()
            .is_some_and(|(_, over)| !over.load(Ordering::Acquire))
    }

    fn cancel(&mut self) {
        if let Some((player, _)) = self.playing.take() {
            let _ = player.Pause();
            let _ = player.Close();
        }
    }

    fn voices(&mut self) -> Result<Vec<VoiceInfo>, String> {
        let list = || -> windows::core::Result<Vec<VoiceInfo>> {
            let mut out = Vec::new();
            for voice in SpeechSynthesizer::AllVoices()? {
                out.push(VoiceInfo {
                    id: voice.Id()?.to_string(),
                    name: voice.DisplayName()?.to_string(),
                    lang: voice.Language()?.to_string(),
                });
            }
            Ok(out)
        };
        list().map_err(|e| format!("Windows speech: {e}"))
    }
}
