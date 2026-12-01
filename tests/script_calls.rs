//! `lumen_call` from C reaches a module's script functions once the app that
//! declares the module has been built: here `lumen-storage`, linked into this
//! test binary, answers `storage::session_set_item` and `storage::session_keys`.

use std::ffi::CString;
use std::path::PathBuf;
use std::ptr;

use lumen::{
    LumenKind, LumenStatus, LumenValue, LumenValueData, lumen_app_new, lumen_app_run_headless,
    lumen_call, lumen_value_free,
};

// Leaves `lumen-storage`'s install entry where the module loader looks for a
// bundled module.
use lumen_storage as _;

fn fixture() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumen_script_calls_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("lumen.toml"),
        "[app]\nentry = \"main.lmn\"\n\n[mcp]\nport = 0\n\n\
         [dependencies]\nlumen-storage = { bundled = true }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src").join("main.lmn"),
        "<root><label text=\"hi\"/></root>\n",
    )
    .unwrap();
    dir
}

fn string(s: &CString) -> LumenValue {
    LumenValue {
        kind: LumenKind::String,
        as_: LumenValueData { string: s.as_ptr() },
    }
}

fn nil() -> LumenValue {
    LumenValue {
        kind: LumenKind::Nil,
        as_: LumenValueData { integer: 0 },
    }
}

#[test]
fn a_module_function_answers_a_call_from_c() {
    let dir = fixture();
    let path = CString::new(dir.to_str().unwrap()).unwrap();
    let app = unsafe { lumen_app_new(path.as_ptr()) };
    assert!(!app.is_null());
    assert_eq!(unsafe { lumen_app_run_headless(app, 2) }, LumenStatus::Ok);

    let ns = CString::new("storage").unwrap();
    let set_item = CString::new("session_set_item").unwrap();
    for key in ["b", "a"] {
        let key = CString::new(key).unwrap();
        let value = CString::new("1").unwrap();
        let args = [string(&key), string(&value)];
        let mut out = nil();
        let status =
            unsafe { lumen_call(ns.as_ptr(), set_item.as_ptr(), 2, args.as_ptr(), &mut out) };
        assert_eq!(status, LumenStatus::Ok);
        assert_eq!(out.kind, LumenKind::Bool);
        assert_ne!(unsafe { out.as_.boolean }, 0, "the item is stored");
        unsafe { lumen_value_free(&mut out) };
    }

    let keys = CString::new("session_keys").unwrap();
    let mut out = nil();
    let status = unsafe { lumen_call(ns.as_ptr(), keys.as_ptr(), 0, ptr::null(), &mut out) };
    assert_eq!(status, LumenStatus::Ok);
    assert_eq!(out.kind, LumenKind::Array);
    let names: Vec<String> = unsafe {
        let view = out.as_.array;
        std::slice::from_raw_parts(view.items, view.len)
            .iter()
            .map(|v| {
                std::ffi::CStr::from_ptr(v.as_.string)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    };
    assert_eq!(names, ["a", "b"]);
    unsafe { lumen_value_free(&mut out) };

    let status = unsafe {
        lumen_call(
            ns.as_ptr(),
            set_item.as_ptr(),
            0,
            ptr::null(),
            ptr::null_mut(),
        )
    };
    assert_eq!(
        status,
        LumenStatus::ErrBadArg,
        "set_item takes a key and a value"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
