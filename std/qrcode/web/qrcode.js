// The web half of the `lumen-qrcode` module: a <qr-code> element showing the
// QR code of its `value` attribute as an inline SVG.
//
// The symbol is one <path> filled with `currentColor`, so CSS `color` paints
// the dark modules and the element's own `background-color` shows through
// the light ones and the quiet zone. The SVG scales to the element's content
// box and keeps its square centred in it, which is what the desktop half
// draws too. The encoder is Project Nayuki's QR Code generator, vendored in
// qrcodegen.js; it picks the same mode, version and error correction level
// the desktop half's encoder does.

import { qrcodegen } from "./qrcodegen.js";

const SVG_NS = "http://www.w3.org/2000/svg";
const LEVELS = {
  L: qrcodegen.QrCode.Ecc.LOW,
  M: qrcodegen.QrCode.Ecc.MEDIUM,
  Q: qrcodegen.QrCode.Ecc.QUARTILE,
  H: qrcodegen.QrCode.Ecc.HIGH,
};
const DEFAULT_QUIET_ZONE = 4;
const MAX_QUIET_ZONE = 64;

// What the element's markup and scripts set, by attribute name.
const state = new WeakMap();

// The error correction level `level` names, `M` when it names none.
function level(text) {
  return LEVELS[String(text ?? "").trim().toUpperCase()] ?? LEVELS.M;
}

// The quiet zone in modules: a whole number from 0, capped at 64, and 4 for
// anything else (`3px`, `2.5`, `-1`), read the way the desktop half reads it.
function quietZone(text) {
  const whole = /^\+?(\d+)$/.exec(String(text ?? "").trim());
  return whole ? Math.min(Number(whole[1]), MAX_QUIET_ZONE) : DEFAULT_QUIET_ZONE;
}

// One segment in the densest single mode the text fits, the way the desktop
// half encodes it, at the smallest version that holds it, with the level
// asked for and not raised.
function encode(text, ecl) {
  const segs = qrcodegen.QrSegment.makeSegments(text);
  return qrcodegen.QrCode.encodeSegments(segs, ecl, 1, 40, -1, false);
}

// The path drawing every dark module, a horizontal run of them as one
// rectangle, offset by the quiet zone.
function pathData(qr, quiet) {
  let d = "";
  for (let y = 0; y < qr.size; y += 1) {
    let x = 0;
    while (x < qr.size) {
      if (!qr.getModule(x, y)) {
        x += 1;
        continue;
      }
      const start = x;
      while (x < qr.size && qr.getModule(x, y)) x += 1;
      d += `M${start + quiet} ${y + quiet}h${x - start}v1h${start - x}z`;
    }
  }
  return d;
}

function render(element) {
  const attrs = state.get(element) ?? {};
  const value = attrs.value ?? "";
  element.replaceChildren();
  if (value === "") return;
  let qr;
  try {
    qr = encode(value, level(attrs["error-correction"]));
  } catch (error) {
    console.warn(`lumen-qrcode: ${error.message ?? error}`);
    return;
  }
  const quiet = quietZone(attrs["quiet-zone"]);
  const side = qr.size + quiet * 2;
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", `0 0 ${side} ${side}`);
  svg.setAttribute("shape-rendering", "crispEdges");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", value);
  const path = document.createElementNS(SVG_NS, "path");
  path.setAttribute("fill", "currentColor");
  path.setAttribute("d", pathData(qr, quiet));
  svg.append(path);
  element.append(svg);
}

export const elements = {
  "qr-code": {
    mount(element) {
      const known = state.get(element) ?? {};
      for (const name of ["value", "error-correction", "quiet-zone"]) {
        const written = element.getAttribute(`data-${name}`);
        if (written !== null && !(name in known)) known[name] = written;
      }
      state.set(element, known);
      render(element);
    },
    update(element, name, value) {
      if (name !== "value" && name !== "error-correction" && name !== "quiet-zone") return;
      const known = state.get(element) ?? {};
      known[name] = value == null ? undefined : String(value);
      state.set(element, known);
      render(element);
    },
    unmount(element) {
      state.delete(element);
    },
  },
};
