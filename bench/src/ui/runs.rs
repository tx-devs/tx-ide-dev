//! The saved runs: one JSON report per name under `$TX_PLUGIN_DATA_DIR/runs/`, the same format
//! `--output` writes and `--compare` reads.

use std::cmp::Reverse;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::live_audit::resolve_live_data_dir;
use crate::report::Report;

pub struct SavedRun {
    pub name: String,
    pub report: Report,
}

impl SavedRun {
    pub fn read(path: &Path) -> Result<Self, String> {
        let name = path
            .file_stem()
            .ok_or_else(|| format!("{} names no file", path.display()))?
            .to_string_lossy()
            .into_owned();
        Ok(Self {
            name,
            report: Report::read_json(path)?,
        })
    }
}

/// Where the runs are saved: the plugin's data directory as `tx` names it, else the same
/// directory under the live data directory (the binary run by hand).
pub fn directory() -> Result<PathBuf, String> {
    match std::env::var_os("TX_PLUGIN_DATA_DIR").filter(|value| !value.is_empty()) {
        Some(plugin_data) => Ok(PathBuf::from(plugin_data).join("runs")),
        None => Ok(resolve_live_data_dir()?.join("plugins/bench/runs")),
    }
}

/// Every saved run that reads as a report, newest first.
pub fn list(directory: &Path) -> Vec<SavedRun> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut saved: Vec<SavedRun> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .filter_map(|path| SavedRun::read(&path).ok())
        .collect();
    saved.sort_by_key(|run| Reverse(run.report.metadata.timestamp_unix));
    saved
}

/// `stem`, or `stem-2`, `stem-3`…: the first that no saved run has.
pub fn free_name(directory: &Path, stem: &str) -> String {
    (1..)
        .map(|attempt| match attempt {
            1 => stem.to_owned(),
            _ => format!("{stem}-{attempt}"),
        })
        .find(|name| !file(directory, name).exists())
        .expect("an unbounded range has a free name")
}

pub fn save(directory: &Path, name: &str, report: &Report) -> io::Result<PathBuf> {
    let path = file(directory, name);
    report.write_json(&path)?;
    Ok(path)
}

fn file(directory: &Path, name: &str) -> PathBuf {
    directory.join(format!("{name}.json"))
}
