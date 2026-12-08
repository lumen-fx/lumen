// The web half of the `lumen-video` module: `<video>` is the browser's own
// element.
//
// The page writes the markup's attributes as `data-` attributes; mount and
// update copy the ones HTML's video reads onto the element itself, so the
// browser loads, decodes and draws it, controls included. Each function
// answers from the element's HTMLMediaElement properties, named by the
// element's id, and the element's events go to the same handlers the
// desktop calls, `on_video_play(id)` and the rest. `timeupdate` is held to
// the desktop's pace, at most every 250 milliseconds.

const TIMEUPDATE_EVERY_MS = 250;
const RATE_RANGE = [0.0625, 16];
// The attributes the markup gives that HTML's video reads, and whether each
// is a boolean.
const ATTRIBUTES = {
  src: false,
  poster: false,
  controls: true,
  autoplay: true,
  loop: true,
  muted: true,
};

let host = null;

export function install(given) {
  host = given;
}

function emit(event, element, ...values) {
  if (host) host.emit(event, element.id || "", ...values);
}

function find(id) {
  const element = document.getElementById(id);
  return element instanceof HTMLMediaElement ? element : null;
}

function apply(element, name, value) {
  if (!(name in ATTRIBUTES)) return;
  if (ATTRIBUTES[name]) {
    const on = value !== null && value !== undefined && value !== "false";
    element.toggleAttribute(name, on);
    if (name === "muted") element.muted = on;
  } else if (value === null || value === undefined || value === "") {
    element.removeAttribute(name);
  } else {
    element.setAttribute(name, value);
  }
}

function listen(element) {
  let last = 0;
  element.addEventListener("play", () => emit("on_video_play", element));
  element.addEventListener("pause", () => emit("on_video_pause", element));
  element.addEventListener("ended", () => emit("on_video_ended", element));
  element.addEventListener("timeupdate", () => {
    const now = performance.now();
    if (now - last < TIMEUPDATE_EVERY_MS && !element.paused) return;
    last = now;
    emit("on_video_timeupdate", element, element.currentTime);
  });
  element.addEventListener("loadedmetadata", () =>
    emit(
      "on_video_loadedmetadata",
      element,
      Number.isFinite(element.duration) ? element.duration : 0,
      element.videoWidth,
      element.videoHeight,
    ),
  );
  element.addEventListener("error", () =>
    emit("on_video_error", element, error(element) || "the video could not be loaded"),
  );
}

function error(element) {
  const e = element.error;
  if (!e) return "";
  return e.message || `the video could not be played (MediaError ${e.code})`;
}

export const elements = {
  video: {
    mount(element) {
      for (const name of Object.keys(ATTRIBUTES)) {
        const value = element.getAttribute(`data-${name}`);
        if (value !== null) apply(element, name, value);
      }
      listen(element);
    },
    update(element, name, value) {
      apply(element, name, value);
    },
  },
};

export function play(id) {
  const v = find(id);
  if (v) v.play().catch((e) => emit("on_video_error", v, String(e && e.message ? e.message : e)));
}

export function pause(id) {
  find(id)?.pause();
}

export function paused(id) {
  return find(id)?.paused ?? true;
}

export function ended(id) {
  return find(id)?.ended ?? false;
}

export function current_time(id) {
  return find(id)?.currentTime ?? 0;
}

export function set_current_time(id, seconds) {
  const v = find(id);
  if (!v) return;
  const d = Number.isFinite(v.duration) ? v.duration : Infinity;
  v.currentTime = Math.min(Math.max(Number(seconds) || 0, 0), d);
}

export function duration(id) {
  const d = find(id)?.duration;
  return Number.isFinite(d) ? d : 0;
}

export function volume(id) {
  return find(id)?.volume ?? 0;
}

export function set_volume(id, level) {
  const v = find(id);
  if (v) v.volume = Math.min(Math.max(Number(level) || 0, 0), 1);
}

export function muted(id) {
  return find(id)?.muted ?? false;
}

export function set_muted(id, on) {
  const v = find(id);
  if (v) v.muted = Boolean(on);
}

export function playback_rate(id) {
  return find(id)?.playbackRate ?? 0;
}

export function set_playback_rate(id, rate) {
  const v = find(id);
  if (!v) return;
  const r = Number(rate);
  v.playbackRate = Number.isFinite(r) ? Math.min(Math.max(r, RATE_RANGE[0]), RATE_RANGE[1]) : 1;
}

export function video_width(id) {
  return find(id)?.videoWidth ?? 0;
}

export function video_height(id) {
  return find(id)?.videoHeight ?? 0;
}

// Named `error` in the descriptor; the module's own helper is above.
export { errorOf as error };

function errorOf(id) {
  const v = find(id);
  return v ? error(v) : "";
}
