// The web half of the `lumen-speech` module: the browser's SpeechSynthesis,
// with the surface the desktop half has.
//
// `speak` queues an utterance and returns its id at once, as text. The
// browser speaks the queue in turn; each utterance reports
// `on_speech_start(id)` when it begins and `on_speech_end(id, finished)` when
// it is over, `finished` false when `stop` cut it off or the browser could
// not speak it.

let host;
let next = 1;
// Utterances queued and not yet ended, by id. Holding them also keeps a
// browser from collecting one before its events fire.
const live = new Map();

export function install(given) {
  host = given;
}

function synth() {
  if (typeof window === "undefined" || !window.speechSynthesis) {
    throw new Error("this browser has no speech synthesis");
  }
  return window.speechSynthesis;
}

const RANGES = {
  rate: [0.1, 10],
  pitch: [0, 2],
  volume: [0, 1],
};

function clamp(value, [low, high]) {
  return Math.min(high, Math.max(low, value));
}

// The utterance `text` and `options` ask for, checked the way the desktop
// half checks them.
function utterance(text, options) {
  const said = new SpeechSynthesisUtterance(text);
  const opts = options ?? {};
  if (typeof opts !== "object" || Array.isArray(opts)) {
    throw new Error("speech::speak: the options are not a map");
  }
  for (const [key, value] of Object.entries(opts)) {
    if (key === "voice") {
      if (value === null || value === "") continue;
      if (typeof value !== "string") throw new Error("speech::speak: `voice` is not text");
      // A name no voice has speaks in the default voice.
      const voice = synth()
        .getVoices()
        .find((v) => v.voiceURI === value || v.name === value);
      if (voice) said.voice = voice;
    } else if (key in RANGES) {
      // A number, or one written as text, as a candela map literal that
      // names a voice carries it.
      const n = typeof value === "string" && value.trim() !== "" ? Number(value) : value;
      if (typeof n !== "number" || !Number.isFinite(n)) {
        throw new Error(`speech::speak: \`${key}\` is not a number`);
      }
      said[key] = clamp(n, RANGES[key]);
    } else {
      throw new Error(
        `speech::speak: no option \`${key}\`; the options are voice, rate, pitch and volume`,
      );
    }
  }
  return said;
}

export function speak(text, options) {
  const speaker = synth();
  const id = String(next);
  next += 1;
  const said = utterance(text, options);
  let ended = false;
  const end = (finished) => {
    if (ended) return;
    ended = true;
    live.delete(id);
    host.emit("on_speech_end", id, finished);
  };
  said.addEventListener("start", () => host.emit("on_speech_start", id));
  said.addEventListener("end", () => end(true));
  said.addEventListener("error", () => end(false));
  live.set(id, end);
  speaker.speak(said);
  return id;
}

export function stop() {
  if (typeof window === "undefined" || !window.speechSynthesis) return;
  // Ended here rather than by the browser's events, which differ between
  // browsers for an utterance that never started.
  const ending = [...live.values()];
  live.clear();
  window.speechSynthesis.cancel();
  for (const end of ending) end(false);
}

export function voices() {
  return synth()
    .getVoices()
    .map((v) => ({ id: v.voiceURI, name: v.name, lang: v.lang }));
}

export function is_speaking() {
  return live.size > 0;
}
