//! Read-only live health audit of the operator's real `$TX_DATA_DIR` and running tx processes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tx_core::store::AgentStore;
use tx_core::{Directories, LlmEngineState};

use crate::report::format_bytes;
use crate::sandbox::directory_disk_bytes;

pub fn run_live_audit() -> Result<(), String> {
    let data_dir = resolve_live_data_dir()?;
    println!("tx-bench --live-audit (read-only)");
    println!("TX_DATA_DIR: {}", data_dir.display());
    println!();

    // 1. Disk breakdown of top-level subdirectories.
    let worktrees_dir = data_dir.join("worktrees");
    let agents_dir = data_dir.join("agents");
    let shipped_dir = data_dir.join("shipped");
    let plugins_dir = data_dir.join("plugins");
    let log_file = data_dir.join("log.jsonl");

    let worktrees_bytes = directory_disk_bytes(&worktrees_dir);
    let agents_bytes = directory_disk_bytes(&agents_dir);
    let shipped_bytes = directory_disk_bytes(&shipped_dir);
    let plugins_bytes = directory_disk_bytes(&plugins_dir);
    let log_bytes = fs::metadata(&log_file).map(|meta| meta.len()).unwrap_or(0);

    let store = AgentStore::new(&agents_dir);
    let agents = store.all().unwrap_or_default();
    let live_count = agents
        .iter()
        .filter(|agent| agent.state != LlmEngineState::Ended)
        .count();
    let ended_count = agents.len() - live_count;

    println!("[Storage]");
    println!(
        "  worktrees/       {:>12}",
        format_bytes(worktrees_bytes as f64)
    );
    println!(
        "  agents/          {:>12}  ({} total: {} live, {} ended)",
        format_bytes(agents_bytes as f64),
        agents.len(),
        live_count,
        ended_count
    );
    println!(
        "  shipped/         {:>12}",
        format_bytes(shipped_bytes as f64)
    );
    println!(
        "  plugins/         {:>12}",
        format_bytes(plugins_bytes as f64)
    );
    println!("  log.jsonl        {:>12}", format_bytes(log_bytes as f64));
    println!();

    // 2. Process audit: orphaned `nvim --embed` (PPID=1) and tx-related RSS summary.
    let output = Command::new("ps")
        .args(["-eo", "pid=,ppid=,rss=,pcpu=,command="])
        .output()
        .map_err(|error| format!("run ps: {error}"))?;
    let text = String::from_utf8_lossy(&output.stdout);

    let mut orphan_nvim_count = 0usize;
    let mut orphan_nvim_rss_kb = 0u64;
    let mut tx_plugin_count = 0usize;
    let mut tx_plugin_rss_kb = 0u64;

    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(_pid), Some(ppid), Some(rss), Some(_cpu)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let command: String = fields.collect::<Vec<_>>().join(" ");
        let rss_kb: u64 = rss.parse().unwrap_or(0);
        if ppid == "1" && command.contains("nvim --embed") {
            orphan_nvim_count += 1;
            orphan_nvim_rss_kb += rss_kb;
        }
        if command.contains("tx-home")
            || command.contains("tx-graph")
            || command.contains("tx-timeline")
            || command.contains("tx-board")
        {
            tx_plugin_count += 1;
            tx_plugin_rss_kb += rss_kb;
        }
    }

    println!("[Live Processes]");
    println!(
        "  orphaned nvim --embed (PPID=1): {} ({})",
        orphan_nvim_count,
        format_bytes(orphan_nvim_rss_kb as f64 * 1024.0)
    );
    println!(
        "  resident TUI plugins:           {} ({})",
        tx_plugin_count,
        format_bytes(tx_plugin_rss_kb as f64 * 1024.0)
    );

    Ok(())
}

fn resolve_live_data_dir() -> Result<PathBuf, String> {
    if let Some(explicit) = std::env::var_os("TX_DATA_DIR").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(explicit));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".to_owned())?;
    let default_data = home.join(".local/share/tx-ide");
    if Path::new(&default_data).exists() {
        Ok(default_data)
    } else {
        Ok(Directories::under(home).data)
    }
}
