//! Per-OS physics constants used by the scroll, drag, and press primitives.
//!
//! Values sourced from `NSScrollView` (macOS) and `IInertiaProcessor`
//! (Windows). Each is chosen per target at compile time; a change to one
//! names its new source here.

/// Inertia decay (1/s), applied to `ScrollVelocity` each frame as
/// `velocity *= (-INERTIA_DECAY * dt).exp()`. Higher stops faster.
///
/// macOS: an `NSScrollView` momentum phase ends about 700 ms after a fling,
/// and `e^(-6.0 * 0.7)` is about 0.015. Windows: the default deceleration of
/// `IInertiaProcessor` brings a typical flick near zero in about 500 ms.
/// Linux matches Windows; X11 and Wayland define no inertia.
#[allow(clippy::if_same_then_else)]
pub const INERTIA_DECAY: f32 = if cfg!(target_os = "macos") {
    6.0
} else if cfg!(target_os = "windows") {
    8.0
} else {
    8.0
};

/// Rubber-band stiffness applied when scroll position exceeds bounds, once
/// per tick after layout: `offset = bound + overflow / (1 + k * overflow)`.
/// The pullback only approaches the bound, so the offset lands on it once
/// the overshoot is under half a pixel. Higher = stiffer pullback; 0 clamps
/// at the edge on the first tick. macOS rubber-bands like `NSScrollView`'s
/// elasticity; Windows and Linux clamp.
pub const RUBBER_BAND_STIFFNESS: f32 = if cfg!(target_os = "macos") { 0.55 } else { 0.0 };

/// Lines-per-wheel-detent -> pixels conversion (used by the winit bridge to
/// normalize `MouseScrollDelta::LineDelta`). GTK scrolls 3 lines a notch,
/// about 43 px at an 11pt UI font; 32 feels responsive without overshooting
/// on high-DPI displays. Apps tune it per container with
/// `Scroll::sensitivity`.
pub const LINE_HEIGHT_PX: f32 = 32.0;
