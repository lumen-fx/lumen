//! The C scalars every Lumen plugin boundary is built from.
//!
//! Everything that crosses a plugin boundary is bytes and C scalars: hook
//! payloads travel as bincode buffers (see [`crate::codec`]), never as Rust
//! types, so a plugin built by any compiler works against any host built from
//! the same release tag. What differs between the plugin systems is the
//! descriptor that names the hooks; the buffer, the hook signature, and the
//! status codes below are the same in all of them.

use std::mem::ManuallyDrop;

use serde::Serialize;

use crate::codec;

/// The bytes a hook answers with, in one of two places.
///
/// A hook receives `out` either empty (`ptr` null) or holding a region the
/// caller owns: `ptr` points at `cap` initialized, writable bytes and `len`
/// is zero. An answer that fits goes into that region; the hook sets `len`
/// and leaves `ptr` and `cap` alone, and nothing is freed. An answer that
/// does not fit, or any answer to an empty `out`, replaces all three fields
/// with a buffer the plugin allocated; the caller copies it and returns it
/// through the plugin's own free function, never its own allocator. Its
/// `len` is the size the caller's region would have needed, so a caller that
/// keeps a region grows it to take the next answer in place.
///
/// A caller tells the two outcomes apart by whether `ptr` still points at its
/// region. A hook that ignores the region and always allocates is answering
/// correctly, only more slowly.
#[repr(C)]
pub struct Buf {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

impl Buf {
    /// An empty buffer: no region offered, so the hook allocates.
    pub const fn empty() -> Self {
        Buf {
            ptr: std::ptr::null_mut(),
            len: 0,
            cap: 0,
        }
    }

    /// Offer `region` for the answer. An empty region offers nothing.
    pub fn offering(region: &mut [u8]) -> Self {
        if region.is_empty() {
            return Self::empty();
        }
        Buf {
            ptr: region.as_mut_ptr(),
            len: 0,
            cap: region.len(),
        }
    }

    /// The region the caller offered, when it did and no answer has
    /// replaced it.
    ///
    /// # Safety
    /// `self` is the `out` a hook received, still unmodified or written
    /// only through this crate, so a non-null `ptr` with `len == 0` is the
    /// caller's region of `cap` initialized bytes.
    unsafe fn region(&mut self) -> Option<&mut [u8]> {
        (!self.ptr.is_null() && self.len == 0 && self.cap > 0)
            .then(|| unsafe { std::slice::from_raw_parts_mut(self.ptr, self.cap) })
    }
}

/// One hook entry point. `input`/`ctx` are borrowed for the call; on return
/// the status code says what `out` holds.
pub type HookFn = unsafe extern "C" fn(
    input: *const u8,
    input_len: usize,
    ctx: *const u8,
    ctx_len: usize,
    out: *mut Buf,
) -> i32;

/// Frees a buffer previously returned by any hook of the same plugin.
pub type FreeFn = unsafe extern "C" fn(ptr: *mut u8, len: usize, cap: usize);

/// Set in a descriptor's `flags` by a plugin built with `panic = "abort"`.
/// The host refuses such a plugin at load: the panic-to-error contract
/// depends on unwinding, and an aborting plugin would kill the host on any
/// hook panic.
pub const FLAG_PANIC_ABORT: u16 = 1;

/// `out` holds the hook's payload.
pub const OK: i32 = 0;
/// `out` holds a UTF-8 error message; the call fails with it.
pub const ERR: i32 = 1;
/// The hook panicked; `out` holds the panic message.
pub const PANICKED: i32 = 2;
/// `out` is empty; the host keeps the input unchanged.
pub const UNCHANGED: i32 = 3;

/// Answer with `bytes`: copied into the caller's region when it offered one
/// large enough, else moved across the boundary for the host to return
/// through [`free_buf`]. See [`Buf`].
///
/// # Safety
/// `out` is the `out` a hook received, so a region in it is the caller's.
pub unsafe fn fill(out: &mut Buf, bytes: Vec<u8>) {
    if let Some(region) = unsafe { out.region() }
        && let Some(dst) = region.get_mut(..bytes.len())
    {
        dst.copy_from_slice(&bytes);
        out.len = bytes.len();
        return;
    }
    let mut v = ManuallyDrop::new(bytes);
    out.ptr = v.as_mut_ptr();
    out.len = v.len();
    out.cap = v.capacity();
}

/// Answer with the encoding of `value`, written straight into the caller's
/// region when it fits, so the bytes are produced once and nothing crosses
/// back to be freed. Otherwise encoded into a buffer of the plugin's own, as
/// [`fill`] does. Fails only when `value` has no encoding.
///
/// # Safety
/// As for [`fill`].
pub unsafe fn fill_encoded<T: Serialize>(out: &mut Buf, value: &T) -> Result<(), String> {
    if let Some(region) = unsafe { out.region() }
        && let Some(n) = codec::encode_into(region, value)
    {
        out.len = n;
        return Ok(());
    }
    let bytes = codec::encode(value)?;
    unsafe { fill(out, bytes) };
    Ok(())
}

/// The `free` entry every generated descriptor carries: rebuilds the vector
/// [`fill`] leaked and drops it.
///
/// # Safety
/// `ptr`/`len`/`cap` must be exactly the triple a hook of this plugin
/// returned, unfreed.
pub unsafe extern "C" fn free_buf(ptr: *mut u8, len: usize, cap: usize) {
    if !ptr.is_null() {
        unsafe { drop(Vec::from_raw_parts(ptr, len, cap)) };
    }
}

/// The message a caught panic crosses the boundary as. `panic!` payloads are
/// `&str` or `String`; anything else has no text to report.
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filled_buffer_round_trips_through_free() {
        let mut buf = Buf::empty();
        assert!(buf.ptr.is_null());
        unsafe { fill(&mut buf, b"payload".to_vec()) };
        assert_eq!(buf.len, 7);
        let copied = unsafe { std::slice::from_raw_parts(buf.ptr, buf.len) }.to_vec();
        assert_eq!(copied, b"payload");
        unsafe { free_buf(buf.ptr, buf.len, buf.cap) };
    }

    #[test]
    fn an_answer_that_fits_lands_in_the_callers_region() {
        let mut region = [0_u8; 16];
        let mut buf = Buf::offering(&mut region);
        let ptr = buf.ptr;
        unsafe { fill(&mut buf, b"payload".to_vec()) };
        assert_eq!((buf.ptr, buf.len, buf.cap), (ptr, 7, 16));
        assert_eq!(&region[..7], b"payload");

        let mut region = [0_u8; 16];
        let mut buf = Buf::offering(&mut region);
        let ptr = buf.ptr;
        unsafe { fill_encoded(&mut buf, &7_u32) }.unwrap();
        assert_eq!(buf.ptr, ptr);
        assert_eq!(&region[..buf.len], &codec::encode(&7_u32).unwrap()[..]);
    }

    #[test]
    fn an_answer_too_big_for_the_region_is_allocated_with_its_size() {
        let mut region = [0_u8; 4];
        let mut buf = Buf::offering(&mut region);
        let offered = buf.ptr;
        unsafe { fill(&mut buf, b"payload".to_vec()) };
        assert_ne!(buf.ptr, offered);
        assert_eq!(buf.len, 7, "the size the region would have needed");
        unsafe { free_buf(buf.ptr, buf.len, buf.cap) };

        let value = String::from("longer than four bytes");
        let mut region = [0_u8; 4];
        let mut buf = Buf::offering(&mut region);
        unsafe { fill_encoded(&mut buf, &value) }.unwrap();
        let bytes = unsafe { std::slice::from_raw_parts(buf.ptr, buf.len) }.to_vec();
        assert_eq!(bytes, codec::encode(&value).unwrap());
        unsafe { free_buf(buf.ptr, buf.len, buf.cap) };

        assert!(Buf::offering(&mut []).ptr.is_null());
    }

    #[test]
    fn freeing_a_null_buffer_is_a_no_op() {
        unsafe { free_buf(std::ptr::null_mut(), 0, 0) };
    }

    #[test]
    fn panic_payloads_report_their_text_or_say_they_have_none() {
        let str_payload = std::panic::catch_unwind(|| panic!("literal")).unwrap_err();
        assert_eq!(panic_message(str_payload.as_ref()), "literal");

        let owned = std::panic::catch_unwind(|| panic!("{}", "formatted")).unwrap_err();
        assert_eq!(panic_message(owned.as_ref()), "formatted");

        let other = std::panic::catch_unwind(|| std::panic::panic_any(42usize)).unwrap_err();
        assert_eq!(panic_message(other.as_ref()), "non-string panic payload");
    }
}
