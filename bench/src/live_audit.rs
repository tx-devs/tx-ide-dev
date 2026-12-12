//! Read-only live health audit of the operator's real `$TX_DATA_DIR` and running tx processes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tx_core::store::AgentStore;
use tx_core::{Directories, LlmEngineState};

use crate::report::format_bytes;
use crate::sandbox::directory_disk_bytes;

/// What the audit found: the disk use of the data directory's parts, the agent records, and the
/// tx processes that are running.
#[derive(Clone, Debug)]
pub struct LiveAudit {
    pub data_directory: PathBuf,
    /// `worktrees/`, `agents/`, `shipped/`, `plugins/` and `log.jsonl`, with their disk bytes.
    pub storage: [(&'static str, u64); 5],
    pub live_agents: usize,
    pub ended_agents: usize,
    /// `nvim --embed` processes whose parent is gone (PPID 1).
    pub orphan_nvim_count: usize,
    pub orphan_nvim_rss_kilobytes: u64,
    /// The resident TUI plugins: home, graph, timeline, board.
    pub resident_tui_count: usize,
    pub resident_tui_rss_kilobytes: u64,
}

pub fn run_live_audit() -> Result<(), String> {
    let audit = collect()?;
    println!("tx-bench --live-audit (read-only)");
    println!("TX_DATA_DIR: {}", audit.data_directory.display());
    println!();

    println!("[Storage]");
    for (label, bytes) in audit.storage {
        let size = format_bytes(bytes as f64);
        if label == "agents/" {
            println!(
                "  {label:<16} {size:>12}  ({} total: {} live, {} ended)",
                audit.live_agents + audit.ended_agents,
                audit.live_agents,
                audit.ended_agents
            );
        } else {
            println!("  {label:<16} {size:>12}");
        }
    }
    println!();

    println!("[Live Processes]");
    println!(
        "  orphaned nvim --embed (PPID=1): {} ({})",
        audit.orphan_nvim_count,
        format_bytes(audit.orphan_nvim_rss_kilobytes as f64 * 1024.0)
    );
    println!(
        "  resident TUI plugins:           {} ({})",
        audit.resident_tui_count,
        format_bytes(audit.resident_tui_rss_kilobytes as f64 * 1024.0)
    );

    Ok(())
}

/// Reads the operator's live data directory and process table. Nothing is written.
pub fn collect() -> Result<LiveAudit, String> {
    let data_directory = resolve_live_data_dir()?;

    // 1. Disk breakdown of top-level subdirectories.
    let agents_directory = data_directory.join("agents");
    let storage = [
        (
            "worktrees/",
            directory_disk_bytes(&data_directory.join("worktrees")),
        ),
        ("agents/", directory_disk_bytes(&agents_directory)),
        (
            "shipped/",
            directory_disk_bytes(&data_directory.join("shipped")),
        ),
        (
            "plugins/",
            directory_disk_bytes(&data_directory.join("plugins")),
        ),
        (
            "log.jsonl",
            fs::metadata(data_directory.join("log.jsonl"))
                .map(|metadata| metadata.len())
                .unwrap_or(0),
        ),
    ];

    let agents = AgentStore::new(&agents_directory).all().unwrap_or_default();
    let live_agents = agents
        .iter()
        .filter(|agent| agent.state != LlmEngineState::Ended)
        .count();
    let ended_agents = agents.len() - live_agents;

    // 2. Process audit: orphaned `nvim --embed` (PPID=1) and tx-related RSS summary.
    let output = Command::new("ps")
        .args(["-eo", "pid=,ppid=,rss=,pcpu=,command="])
        .output()
        .map_err(|error| format!("run ps: {error}"))?;
    let text = String::from_utf8_lossy(&output.stdout);

    let mut orphan_nvim_count = 0usize;
    let mut orphan_nvim_rss_kilobytes = 0u64;
    let mut resident_tui_count = 0usize;
    let mut resident_tui_rss_kilobytes = 0u64;

    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(_pid), Some(ppid), Some(rss), Some(_cpu)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let command: String = fields.collect::<Vec<_>>().join(" ");
        let rss_kilobytes: u64 = rss.parse().unwrap_or(0);
        if ppid == "1" && command.contains("nvim --embed") {
            orphan_nvim_count += 1;
            orphan_nvim_rss_kilobytes += rss_kilobytes;
        }
        if command.contains("tx-home")
            || command.contains("tx-graph")
            || command.contains("tx-timeline")
            || command.contains("tx-board")
        {
            resident_tui_count += 1;
            resident_tui_rss_kilobytes += rss_kilobytes;
        }
    }

    Ok(LiveAudit {
        data_directory,
        storage,
        live_agents,
        ended_agents,
        orphan_nvim_count,
        orphan_nvim_rss_kilobytes,
        resident_tui_count,
        resident_tui_rss_kilobytes,
    })
}

pub fn resolve_live_data_dir() -> Result<PathBuf, String> {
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
