//! `tx-record`: records isolated `tx dev` instances with VHS, burning a color-coded keystroke bar
//! and building self-contained speed-controlled HTML review reports.

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    let arguments: Result<Vec<String>, OsString> = std::env::args_os()
        .skip(1)
        .map(OsString::into_string)
        .collect();
    let arguments = match arguments {
        Ok(arguments) => arguments,
        Err(bad) => {
            eprintln!("tx-record: argument is not UTF-8: {bad:?}");
            return ExitCode::from(2);
        }
    };
    if matches!(arguments.first().map(String::as_str), Some("--tx-probe")) {
        return ExitCode::SUCCESS;
    }
    let slice = match arguments.first().map(String::as_str) {
        Some("record") => &arguments[1..],
        _ => &arguments[..],
    };
    ExitCode::from(tx_record::run(slice))
}
