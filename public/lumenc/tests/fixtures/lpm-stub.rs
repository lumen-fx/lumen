//! A stand-in for `lpm`, for the tests that drive the registry seam without a
//! registry. Compiled by `rustc` from this file; `LPM_BIN` points `lumenc` at
//! the result.
//!
//! It answers the two things `lumenc` asks of `lpm`:
//!
//! - `--version`, with a number no [`MIN_VERSION`] check rejects, so nothing
//!   tries to download a replacement.
//! - a resolution, printed from the file `LPM_STUB_JSON` names.
//!
//! `LPM_STUB_ARGV` names a file the argument list is written to, one argument
//! per line, so a test can assert on the command line `lumenc` built.
//! `LPM_STUB_FAIL` makes it fail with that message on stderr and that exit
//! code, for the paths where the registry says no.
//!
//! `LPM_STUB_REQUIRES` (`name@>=x.y.z`) stands for a package that requires a
//! host: like `lpm`, the stand-in refuses when no `--host name@...` was passed
//! or the one passed is older, with `lpm`'s own wording.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--version") {
        println!("lpm version 99.0.0 (stub)");
        return;
    }
    if let Ok(path) = std::env::var("LPM_STUB_ARGV") {
        std::fs::write(path, args.join("\n")).expect("write the argument list");
    }
    if let Ok(message) = std::env::var("LPM_STUB_FAIL") {
        eprintln!("{message}");
        let code = std::env::var("LPM_STUB_EXIT")
            .ok()
            .and_then(|c| c.parse::<i32>().ok())
            .unwrap_or(1);
        std::process::exit(code);
    }
    if let Ok(requires) = std::env::var("LPM_STUB_REQUIRES") {
        if let Err(message) = check_host(&args, &requires) {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
    match std::env::var("LPM_STUB_JSON") {
        Ok(path) => {
            let json = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {path}: {e}"));
            print!("{json}");
        }
        Err(_) => {
            eprintln!("lpm stub: neither LPM_STUB_JSON nor LPM_STUB_FAIL is set");
            std::process::exit(1);
        }
    }
}

/// Whether `args` pass a `--host` that meets `requires` (`name@>=x.y.z`).
fn check_host(args: &[String], requires: &str) -> Result<(), String> {
    let (name, spec) = requires.split_once('@').expect("LPM_STUB_REQUIRES is name@>=x.y.z");
    let floor = spec.strip_prefix(">=").expect("LPM_STUB_REQUIRES is name@>=x.y.z");
    let passed = args
        .windows(2)
        .filter(|pair| pair[0] == "--host")
        .find_map(|pair| pair[1].strip_prefix(&format!("{name}@")));
    match passed {
        None => Err(format!("needs {name} {spec}, and no --host {name} was passed")),
        Some(version) if numbers(version) < numbers(floor) => {
            Err(format!("needs {name} {spec}, and the host is {name} {version}"))
        }
        Some(_) => Ok(()),
    }
}

/// A version's numbers, for comparing.
fn numbers(version: &str) -> Vec<u64> {
    version
        .split(|c: char| c == '.' || c == '-' || c == '+')
        .map_while(|part| part.parse().ok())
        .collect()
}
