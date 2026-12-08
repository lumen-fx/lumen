//! GStreamer, opened at run time.
//!
//! The module links no media library. The first `<video>` that loads opens
//! the system's GStreamer through `dlopen` and looks up the few functions
//! playback needs; a machine without GStreamer gets an `error` event on the
//! element naming what is missing, and everything else in the app runs as
//! before. GStreamer's ABI is stable across the 1.x series, which is what
//! makes reading the handful of struct fields below sound: each offset is the
//! one every 1.x release lays out.
//!
//! Codecs are the system's. Which formats play depends on the GStreamer
//! plugins the machine has installed; nothing here bundles a decoder.

use libloading::Library;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::sync::OnceLock;

/// An opaque GStreamer or GLib object.
pub type Ptr = *mut c_void;

/// `GstClockTime` / `gint64` nanoseconds.
pub const SECOND: f64 = 1_000_000_000.0;

pub const STATE_NULL: c_int = 1;
pub const STATE_PAUSED: c_int = 3;
pub const STATE_PLAYING: c_int = 4;

pub const STATE_CHANGE_FAILURE: c_int = 0;

pub const FORMAT_TIME: c_int = 3;
pub const SEEK_FLAG_FLUSH: c_int = 1;
pub const SEEK_FLAG_ACCURATE: c_int = 2;
pub const SEEK_TYPE_NONE: c_int = 0;
pub const SEEK_TYPE_SET: c_int = 1;

pub const MESSAGE_EOS: c_uint = 1;
pub const MESSAGE_ERROR: c_uint = 1 << 1;
pub const MESSAGE_STATE_CHANGED: c_uint = 1 << 6;
pub const MESSAGE_DURATION_CHANGED: c_uint = 1 << 18;
pub const MESSAGE_ASYNC_DONE: c_uint = 1 << 21;

pub const BUS_DROP: c_int = 0;
pub const FLOW_OK: c_int = 0;
pub const FLOW_ERROR: c_int = -5;
pub const MAP_READ: c_int = 1;

/// Where `GstMessage::type` sits: after the 64-byte `GstMiniObject`.
const MESSAGE_TYPE_OFFSET: usize = 64;
/// Where `GstMessage::src` sits: after `type` (padded) and `timestamp`.
const MESSAGE_SRC_OFFSET: usize = 80;

/// `GstMapInfo`, as every 1.x release lays it out.
#[repr(C)]
pub struct MapInfo {
    pub memory: Ptr,
    pub flags: c_int,
    pub data: *mut u8,
    pub size: usize,
    pub maxsize: usize,
    pub user_data: [Ptr; 4],
    pub reserved: [Ptr; 4],
}

impl Default for MapInfo {
    fn default() -> Self {
        Self {
            memory: std::ptr::null_mut(),
            flags: 0,
            data: std::ptr::null_mut(),
            size: 0,
            maxsize: 0,
            user_data: [std::ptr::null_mut(); 4],
            reserved: [std::ptr::null_mut(); 4],
        }
    }
}

/// `GError`'s leading fields.
#[repr(C)]
pub struct GError {
    pub domain: u32,
    pub code: c_int,
    pub message: *const c_char,
}

/// An appsink callback.
pub type SinkFn = unsafe extern "C" fn(Ptr, Ptr) -> c_int;
/// An appsink end-of-stream callback.
pub type SinkEosFn = unsafe extern "C" fn(Ptr, Ptr);
/// A bus sync handler.
pub type BusFn = unsafe extern "C" fn(Ptr, Ptr, Ptr) -> c_int;
/// A `GDestroyNotify`.
pub type DestroyFn = unsafe extern "C" fn(Ptr);

/// `GstAppSinkCallbacks`: three callbacks a sink takes, two newer ones left
/// empty, and the padding the struct keeps.
#[repr(C)]
pub struct AppSinkCallbacks {
    pub eos: Option<SinkEosFn>,
    pub new_preroll: Option<SinkFn>,
    pub new_sample: Option<SinkFn>,
    pub new_event: Option<SinkFn>,
    pub propose_allocation: Option<SinkFn>,
    pub reserved: [Ptr; 2],
}

macro_rules! api {
    ($($lib:ident { $($name:ident : $sym:literal => $ty:ty,)* })*) => {
        /// The functions playback calls, looked up once.
        pub struct Gst {
            $($(pub $name: $ty,)*)*
            _libs: Vec<Library>,
        }

        impl Gst {
            fn open() -> Result<Self, String> {
                let mut libs = Vec::new();
                $(
                    let $lib = open_lib(stringify!($lib))?;
                    $(
                        // SAFETY: the type is the C signature of the symbol
                        // as GStreamer 1.x declares it.
                        let $name: $ty = unsafe {
                            *$lib.get::<$ty>($sym).map_err(|e| {
                                format!("GStreamer is missing {}: {e}", String::from_utf8_lossy(&$sym[..$sym.len() - 1]))
                            })?
                        };
                    )*
                    libs.push($lib);
                )*
                Ok(Self { $($($name,)*)* _libs: libs })
            }
        }
    };
}

api! {
    glib {
        g_free: b"g_free\0" => unsafe extern "C" fn(Ptr),
        g_error_free: b"g_error_free\0" => unsafe extern "C" fn(*mut GError),
    }
    gobject {
        g_object_set: b"g_object_set\0" => unsafe extern "C" fn(Ptr, *const c_char, ...),
    }
    gstreamer {
        init_check: b"gst_init_check\0" => unsafe extern "C" fn(*mut c_int, Ptr, *mut *mut GError) -> c_int,
        element_factory_make: b"gst_element_factory_make\0" =>
            unsafe extern "C" fn(*const c_char, *const c_char) -> Ptr,
        object_ref: b"gst_object_ref\0" => unsafe extern "C" fn(Ptr) -> Ptr,
        object_ref_sink: b"gst_object_ref_sink\0" => unsafe extern "C" fn(Ptr) -> Ptr,
        object_unref: b"gst_object_unref\0" => unsafe extern "C" fn(Ptr),
        caps_from_string: b"gst_caps_from_string\0" => unsafe extern "C" fn(*const c_char) -> Ptr,
        mini_object_unref: b"gst_mini_object_unref\0" => unsafe extern "C" fn(Ptr),
        element_set_state: b"gst_element_set_state\0" => unsafe extern "C" fn(Ptr, c_int) -> c_int,
        element_get_bus: b"gst_element_get_bus\0" => unsafe extern "C" fn(Ptr) -> Ptr,
        bus_set_sync_handler: b"gst_bus_set_sync_handler\0" =>
            unsafe extern "C" fn(Ptr, Option<BusFn>, Ptr, Option<DestroyFn>),
        element_seek: b"gst_element_seek\0" =>
            unsafe extern "C" fn(Ptr, f64, c_int, c_int, c_int, i64, c_int, i64) -> c_int,
        element_query_position: b"gst_element_query_position\0" =>
            unsafe extern "C" fn(Ptr, c_int, *mut i64) -> c_int,
        element_query_duration: b"gst_element_query_duration\0" =>
            unsafe extern "C" fn(Ptr, c_int, *mut i64) -> c_int,
        sample_get_buffer: b"gst_sample_get_buffer\0" => unsafe extern "C" fn(Ptr) -> Ptr,
        sample_get_caps: b"gst_sample_get_caps\0" => unsafe extern "C" fn(Ptr) -> Ptr,
        caps_get_structure: b"gst_caps_get_structure\0" => unsafe extern "C" fn(Ptr, c_uint) -> Ptr,
        structure_get_int: b"gst_structure_get_int\0" =>
            unsafe extern "C" fn(Ptr, *const c_char, *mut c_int) -> c_int,
        buffer_map: b"gst_buffer_map\0" => unsafe extern "C" fn(Ptr, *mut MapInfo, c_int) -> c_int,
        buffer_unmap: b"gst_buffer_unmap\0" => unsafe extern "C" fn(Ptr, *mut MapInfo),
        message_parse_error: b"gst_message_parse_error\0" =>
            unsafe extern "C" fn(Ptr, *mut *mut GError, *mut *mut c_char),
        message_parse_state_changed: b"gst_message_parse_state_changed\0" =>
            unsafe extern "C" fn(Ptr, *mut c_int, *mut c_int, *mut c_int),
        filename_to_uri: b"gst_filename_to_uri\0" =>
            unsafe extern "C" fn(*const c_char, *mut *mut GError) -> *mut c_char,
    }
    gstapp {
        app_sink_set_callbacks: b"gst_app_sink_set_callbacks\0" =>
            unsafe extern "C" fn(Ptr, *const AppSinkCallbacks, Ptr, Option<DestroyFn>),
        app_sink_pull_sample: b"gst_app_sink_pull_sample\0" => unsafe extern "C" fn(Ptr) -> Ptr,
        app_sink_pull_preroll: b"gst_app_sink_pull_preroll\0" => unsafe extern "C" fn(Ptr) -> Ptr,
    }
    gstbase {
        base_sink_get_last_sample: b"gst_base_sink_get_last_sample\0" => unsafe extern "C" fn(Ptr) -> Ptr,
    }
}

/// The file names each library goes by on this platform, most specific
/// first. `None` where this module plays no video yet.
fn lib_names(lib: &str) -> Option<&'static [&'static str]> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    Some(match lib {
        "glib" => &["libglib-2.0.so.0"],
        "gobject" => &["libgobject-2.0.so.0"],
        "gstreamer" => &["libgstreamer-1.0.so.0"],
        "gstapp" => &["libgstapp-1.0.so.0"],
        "gstbase" => &["libgstbase-1.0.so.0"],
        _ => return None,
    })
}

fn open_lib(lib: &str) -> Result<Library, String> {
    let names = lib_names(lib).ok_or_else(unsupported)?;
    let mut last = String::new();
    for name in names {
        // SAFETY: opening a system library runs its initializers, which for
        // GLib and GStreamer register types and nothing else.
        match unsafe { Library::new(*name) } {
            Ok(lib) => return Ok(lib),
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!(
        "video playback needs GStreamer 1.x and its base plugins, which this machine does not \
         have ({last}); install them from the system's package manager (gstreamer1.0-plugins-base \
         on Debian and Ubuntu, gst-plugins-base on Arch and Fedora)"
    ))
}

/// What a platform with no video backend yet answers.
pub fn unsupported() -> String {
    format!(
        "video playback is not supported on {} yet",
        match std::env::consts::OS {
            "macos" => "macOS",
            "windows" => "Windows",
            other => other,
        }
    )
}

/// GStreamer, opened and initialized once per process; the reason it could
/// not be otherwise.
pub fn get() -> Result<&'static Gst, String> {
    static GST: OnceLock<Result<Gst, String>> = OnceLock::new();
    GST.get_or_init(|| {
        let gst = Gst::open()?;
        let mut err: *mut GError = std::ptr::null_mut();
        // SAFETY: no arguments to parse; the error is ours to free.
        let ok = unsafe { (gst.init_check)(std::ptr::null_mut(), std::ptr::null_mut(), &mut err) };
        if ok == 0 {
            // SAFETY: a failed init hands back an error or none.
            let why = unsafe { gst.take_error(err) };
            return Err(format!("GStreamer did not start: {why}"));
        }
        Ok(gst)
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// A NUL-terminated copy of `s`, with any interior NUL dropped.
pub fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

impl Gst {
    /// The message of `err`, freeing it.
    ///
    /// # Safety
    ///
    /// `err` is null or a `GError` this code owns.
    pub unsafe fn take_error(&self, err: *mut GError) -> String {
        if err.is_null() {
            return "no reason given".into();
        }
        // SAFETY: a live GError's message is a C string or null.
        let text = unsafe {
            let m = (*err).message;
            if m.is_null() {
                String::new()
            } else {
                CStr::from_ptr(m).to_string_lossy().into_owned()
            }
        };
        // SAFETY: ours to free, once.
        unsafe { (self.g_error_free)(err) };
        text
    }

    /// A message's type flag.
    ///
    /// # Safety
    ///
    /// `msg` is a live `GstMessage`.
    pub unsafe fn message_type(msg: Ptr) -> c_uint {
        // SAFETY: the field sits at this offset in every 1.x release.
        unsafe { *(msg.cast::<u8>().add(MESSAGE_TYPE_OFFSET).cast::<c_uint>()) }
    }

    /// The object a message came from.
    ///
    /// # Safety
    ///
    /// `msg` is a live `GstMessage`.
    pub unsafe fn message_src(msg: Ptr) -> Ptr {
        // SAFETY: the field sits at this offset in every 1.x release.
        unsafe { *(msg.cast::<u8>().add(MESSAGE_SRC_OFFSET).cast::<Ptr>()) }
    }

    /// An error message's text, with GStreamer's debug detail after it.
    ///
    /// # Safety
    ///
    /// `msg` is a live error message.
    pub unsafe fn error_text(&self, msg: Ptr) -> String {
        let mut err: *mut GError = std::ptr::null_mut();
        let mut debug: *mut c_char = std::ptr::null_mut();
        // SAFETY: both out-pointers are ours to free.
        unsafe { (self.message_parse_error)(msg, &mut err, &mut debug) };
        // SAFETY: as parsed.
        let text = unsafe { self.take_error(err) };
        if !debug.is_null() {
            // SAFETY: a C string GLib allocated.
            unsafe { (self.g_free)(debug.cast()) };
        }
        text
    }

    /// The `file://` URI for a path, or `None` when GStreamer cannot make
    /// one of it.
    pub fn file_uri(&self, path: &std::path::Path) -> Option<String> {
        let c = cstr(&path.to_string_lossy());
        let mut err: *mut GError = std::ptr::null_mut();
        // SAFETY: a C string in, a GLib string or null out.
        let uri = unsafe { (self.filename_to_uri)(c.as_ptr(), &mut err) };
        if uri.is_null() {
            // SAFETY: the error is ours.
            unsafe { self.take_error(err) };
            return None;
        }
        // SAFETY: a C string GLib allocated, freed after the copy.
        let s = unsafe { CStr::from_ptr(uri).to_string_lossy().into_owned() };
        // SAFETY: as above.
        unsafe { (self.g_free)(uri.cast()) };
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The struct layouts match what the C headers of every 1.x release
    /// declare on a 64-bit target.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn the_struct_layouts_match_the_headers() {
        assert_eq!(std::mem::size_of::<MapInfo>(), 104);
        assert_eq!(std::mem::offset_of!(MapInfo, data), 16);
        assert_eq!(std::mem::offset_of!(MapInfo, size), 24);
        assert_eq!(std::mem::size_of::<AppSinkCallbacks>(), 56);
        assert_eq!(std::mem::offset_of!(GError, message), 8);
    }

    /// Text with a NUL in it still makes a C string.
    #[test]
    fn interior_nuls_are_dropped() {
        assert_eq!(cstr("a\0b").as_bytes(), b"ab");
    }

    /// A platform without a backend says so by name.
    #[test]
    fn unsupported_names_the_platform() {
        assert!(unsupported().starts_with("video playback is not supported on "));
    }
}
