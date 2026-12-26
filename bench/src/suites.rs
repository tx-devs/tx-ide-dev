//! Benchmark suites covering CLI latency, hook pipeline, 1 Hz idle overhead,
//! interactive smoothness, storage footprint, and memory/leak checks.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tx_client::tmux::Ui;
use tx_client::views::{self, ViewKind, ViewRequest};
use tx_core::mirror;
use tx_core::store::AgentStore;

use crate::report::{Metric, Unit};
use crate::sandbox::{Sandbox, directory_disk_bytes};

pub const ALL_SUITES: &[&str] = &["cli", "hooks", "idle", "interactive", "storage", "memory"];

#[derive(Clone, Copy)]
pub struct RunOptions {
    pub iterations: usize,
    pub warmup: usize,
}

pub fn run_suite(
    suite: &str,
    sandbox: &Sandbox,
    options: &RunOptions,
) -> Result<Vec<Metric>, String> {
    match suite {
        "cli" => suite_cli(sandbox, options),
        "hooks" => suite_hooks(sandbox, options),
        "idle" => suite_idle(sandbox, options),
        "interactive" => suite_interactive(sandbox, options),
        "storage" => suite_storage(sandbox),
        "memory" => suite_memory(sandbox),
        other => Err(format!(
            "unknown suite {other:?} (available: {})",
            ALL_SUITES.join(", ")
        )),
    }
}

fn measure_milliseconds(
    warmup: usize,
    iterations: usize,
    mut action: impl FnMut() -> Result<(), String>,
) -> Result<Vec<f64>, String> {
    for _ in 0..warmup {
        action()?;
    }
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        action()?;
        samples.push(started.elapsed().as_secs_f64() * 1_000.0);
    }
    Ok(samples)
}

fn time_command(
    suite: &str,
    name: &str,
    options: &RunOptions,
    note: Option<String>,
    mut build: impl FnMut() -> Command,
) -> Result<Metric, String> {
    let samples = measure_milliseconds(options.warmup, options.iterations, || {
        let output = build()
            .output()
            .map_err(|error| format!("{name}: spawn failed: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "{name}: exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    })?;
    Ok(Metric::timing(suite, name, samples, note))
}

/// Counts external plugin program invocations recorded via `TX_PLUGIN_TRACE` for one command.
fn trace_plugin_spawns(sandbox: &Sandbox, args: &[&str]) -> Result<usize, String> {
    let trace_file = sandbox.directories.run.join("bench-trace.tsv");
    let _ = fs::remove_file(&trace_file);
    let mut command = sandbox.tx_command(args);
    command.env("TX_PLUGIN_TRACE", &trace_file);
    sandbox.run_checked(&mut command, &format!("trace tx {}", args.join(" ")))?;
    let lines = fs::read_to_string(&trace_file)
        .unwrap_or_default()
        .lines()
        .count();
    let _ = fs::remove_file(&trace_file);
    Ok(lines)
}

fn suite_cli(sandbox: &Sandbox, options: &RunOptions) -> Result<Vec<Metric>, String> {
    let live_id = sandbox.live_agents[0].id.as_str().to_owned();
    let ended_id = sandbox.ended_agents[0].id.as_str().to_owned();
    let mut metrics = vec![
        time_command(
            "cli",
            "cli.tx_help",
            options,
            Some("Installation::read floor".into()),
            || sandbox.tx_command(&["--help"]),
        )?,
        time_command("cli", "cli.tx_plugins", options, None, || {
            sandbox.tx_command(&["plugins"])
        })?,
        time_command(
            "cli",
            "cli.tx_ls",
            options,
            Some("live agents + refresh_all".into()),
            || sandbox.tx_command(&["ls"]),
        )?,
        time_command("cli", "cli.tx_ls_json", options, None, || {
            sandbox.tx_command(&["ls", "--json"])
        })?,
        time_command(
            "cli",
            "cli.tx_ls_ended",
            options,
            Some("all ended agents (N+1 reads)".into()),
            || sandbox.tx_command(&["ls", "--ended"]),
        )?,
        time_command("cli", "cli.tx_show_live", options, None, || {
            sandbox.tx_command(&["show", &live_id])
        })?,
        time_command("cli", "cli.tx_show_ended", options, None, || {
            sandbox.tx_command(&["show", &ended_id])
        })?,
        time_command("cli", "cli.tx_where_live", options, None, || {
            sandbox.tx_command(&["where", &live_id])
        })?,
    ];
    let tmux_env = format!("{},1,0", sandbox.socket().display());
    let primary_pane = sandbox.primary_agent_pane.clone();
    metrics.push(time_command(
        "cli",
        "cli.tx_whoami",
        options,
        Some("plugin verb via tx exec".into()),
        || {
            let mut command = sandbox.tx_command(&["whoami"]);
            command
                .env("TX_SESSION_ID", &live_id)
                .env("TMUX", &tmux_env)
                .env("TMUX_PANE", &primary_pane);
            command
        },
    )?);
    metrics.push(time_command(
        "cli",
        "cli.tx_artifact_ls",
        options,
        Some("all artifacts via tx exec".into()),
        || sandbox.tx_command(&["artifact", "ls"]),
    )?);
    metrics.push(time_command(
        "cli",
        "cli.tx_attention_ls",
        options,
        Some("attention verb via tx exec".into()),
        || sandbox.tx_command(&["attention", "ls"]),
    )?);

    // Fewer iterations for `tx gc --dry-run` because it walks git worktrees and target trees.
    let gc_options = RunOptions {
        warmup: 1,
        iterations: options.iterations.clamp(3, 5),
    };
    metrics.push(time_command(
        "cli",
        "cli.tx_gc_dry_run",
        &gc_options,
        Some("ended worktrees target/ walk".into()),
        || sandbox.tx_command(&["gc", "--dry-run"]),
    )?);

    let artifact_spawns = trace_plugin_spawns(sandbox, &["artifact", "ls"])?;
    metrics.push(Metric::scalar(
        "cli",
        "cli.plugin_spawns_artifact_ls",
        Unit::Count,
        artifact_spawns as f64,
        false,
        Some("TX_PLUGIN_TRACE lines".into()),
    ));

    Ok(metrics)
}

fn suite_hooks(sandbox: &Sandbox, options: &RunOptions) -> Result<Vec<Metric>, String> {
    let live_id = sandbox.live_agents[0].id.as_str().to_owned();
    let claude_bin = sandbox.plugin_binary("tx-engine-claude");
    let mut metrics = Vec::new();

    let run_hook = |event_name: &str| -> Result<(), String> {
        let mut command = Command::new(&claude_bin);
        sandbox.configure_command(&mut command);
        command
            .args(["--tx-hook", event_name])
            .env("TX_SESSION_ID", &live_id)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| format!("spawn hook {event_name}: {error}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(b"{}\n");
        }
        let output = child
            .wait_with_output()
            .map_err(|error| format!("wait hook {event_name}: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "hook {event_name} exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    };

    // Ensure agent starts in `Working` so PreToolUse is a true no-op state check.
    run_hook("UserPromptSubmit")?;

    let noop_samples = measure_milliseconds(options.warmup, options.iterations, || {
        run_hook("PreToolUse")
    })?;
    metrics.push(Metric::timing(
        "hooks",
        "hooks.pre_tool_use_noop",
        noop_samples,
        Some("Working->Working, unchanged transcript".into()),
    ));

    // Append a small JSONL line to the live transcript before each PreToolUse to exercise mirroring.
    let append_samples = measure_milliseconds(options.warmup, options.iterations, || {
        let mut file = OpenOptions::new()
            .append(true)
            .open(&sandbox.primary_transcript)
            .map_err(|error| format!("append transcript: {error}"))?;
        writeln!(
            file,
            "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":\"{}\"}}}}",
            "a".repeat(900)
        )
        .map_err(|error| error.to_string())?;
        drop(file);
        run_hook("PreToolUse")
    })?;
    metrics.push(Metric::timing(
        "hooks",
        "hooks.pre_tool_use_append",
        append_samples,
        Some("Working->Working + 1 KiB transcript append".into()),
    ));

    // Full state transition cycle: Stop (Working->Idle, fires ExecSink/tx-attention) and resume.
    let mut stop_samples = Vec::with_capacity(options.iterations);
    let mut resume_samples = Vec::with_capacity(options.iterations);
    for iteration in 0..(options.warmup + options.iterations) {
        let started_stop = Instant::now();
        run_hook("Stop")?;
        let stop_ms = started_stop.elapsed().as_secs_f64() * 1_000.0;

        let started_resume = Instant::now();
        run_hook("UserPromptSubmit")?;
        let resume_ms = started_resume.elapsed().as_secs_f64() * 1_000.0;

        if iteration >= options.warmup {
            stop_samples.push(stop_ms);
            resume_samples.push(resume_ms);
        }
    }
    metrics.push(Metric::timing(
        "hooks",
        "hooks.state_change_stop",
        stop_samples,
        Some("Working->Idle + save + ExecSink(attention)".into()),
    ));
    metrics.push(Metric::timing(
        "hooks",
        "hooks.state_change_resume",
        resume_samples,
        Some("Idle->Working + save + ExecSink(attention)".into()),
    ));

    Ok(metrics)
}

fn suite_idle(sandbox: &Sandbox, options: &RunOptions) -> Result<Vec<Metric>, String> {
    let mut metrics = Vec::new();

    // 1. Status bar resource script (fewer iterations because macOS `top -l 1` takes ~400-600 ms).
    let resource_script = sandbox
        .bundles_directory
        .join("ide/bin/tmux-system-resources");
    if resource_script.is_file() {
        let resource_options = RunOptions {
            warmup: 1,
            iterations: options.iterations.clamp(3, 5),
        };
        metrics.push(time_command(
            "idle",
            "idle.tmux_system_resources",
            &resource_options,
            Some("runs every status-interval".into()),
            || {
                let mut command = Command::new("bash");
                sandbox.configure_command(&mut command);
                command.arg(&resource_script).stdin(Stdio::null());
                command
            },
        )?);
    }

    // 2. Pane border label invocations (1 Hz per visible pane).
    let labels_bin = sandbox.plugin_binary("tx-labels");
    let nested_pane = sandbox.nested_agent_pane.clone();
    let empty_pane = sandbox.empty_shell_pane.clone();
    metrics.push(time_command(
        "idle",
        "idle.pane_label_agent",
        options,
        Some("1 Hz per nested agent pane".into()),
        || {
            let mut command = Command::new(&labels_bin);
            sandbox.configure_command(&mut command);
            command
                .args(["_pane-label", &nested_pane, "1"])
                .stdin(Stdio::null());
            command
        },
    )?);
    metrics.push(time_command(
        "idle",
        "idle.pane_label_empty",
        options,
        Some("1 Hz per empty shell pane".into()),
        || {
            let mut command = Command::new(&labels_bin);
            sandbox.configure_command(&mut command);
            command
                .args(["_pane-label", &empty_pane, "1"])
                .stdin(Stdio::null());
            command
        },
    )?);

    // 3. In-process AgentStore::all scan latency.
    let store = AgentStore::new(sandbox.directories.data.join("agents"));
    let store_samples = measure_milliseconds(options.warmup, options.iterations, || {
        let agents = store
            .all()
            .map_err(|error| format!("AgentStore::all: {error}"))?;
        if agents.is_empty() {
            return Err("expected non-empty seeded agent store".into());
        }
        Ok(())
    })?;
    metrics.push(Metric::timing(
        "idle",
        "idle.store_scan_all",
        store_samples,
        Some(format!(
            "in-process scan of {} agent.json files",
            sandbox.live_agents.len() + sandbox.ended_agents.len()
        )),
    ));

    // 4. Unbatched 3x tmux calls vs single batched `;` call.
    let unbatched_samples = measure_milliseconds(options.warmup, options.iterations, || {
        sandbox.run_checked(
            &mut sandbox.tmux_command(&["list-sessions"]),
            "list-sessions",
        )?;
        sandbox.run_checked(&mut sandbox.tmux_command(&["list-clients"]), "list-clients")?;
        sandbox.run_checked(
            &mut sandbox.tmux_command(&["list-panes", "-a"]),
            "list-panes",
        )?;
        Ok(())
    })?;
    metrics.push(Metric::timing(
        "idle",
        "idle.tmux_3x_unbatched",
        unbatched_samples,
        Some("3 separate tmux subprocesses".into()),
    ));

    let batched_samples = measure_milliseconds(options.warmup, options.iterations, || {
        sandbox.run_checked(
            &mut sandbox.tmux_command(&[
                "list-sessions",
                ";",
                "list-clients",
                ";",
                "list-panes",
                "-a",
            ]),
            "batched tmux",
        )?;
        Ok(())
    })?;
    metrics.push(Metric::timing(
        "idle",
        "idle.tmux_3x_batched",
        batched_samples,
        Some("single `;`-batched tmux subprocess".into()),
    ));

    Ok(metrics)
}

fn suite_interactive(sandbox: &Sandbox, options: &RunOptions) -> Result<Vec<Metric>, String> {
    let mut metrics = Vec::new();
    let picker_bin = sandbox.plugin_binary("tx-picker");

    metrics.push(time_command(
        "interactive",
        "interactive.picker_list",
        options,
        Some("fzf feed + refresh_all + attachment_map".into()),
        || {
            let mut command = Command::new(&picker_bin);
            sandbox.configure_command(&mut command);
            command.arg("_list").stdin(Stdio::null());
            command
        },
    )?);

    metrics.push(time_command(
        "interactive",
        "interactive.picker_roles_keystroke",
        options,
        Some("runs on every j/k cursor move in prefix+t".into()),
        || {
            let mut command = Command::new(&picker_bin);
            sandbox.configure_command(&mut command);
            command.args(["_roles", "--chips"]).stdin(Stdio::null());
            command
        },
    )?);

    // Measure `tx-core::mirror::mirror_file` on unchanged vs appended large transcript.
    let mirror_destination = sandbox.directories.run.join("bench-mirror.jsonl");
    mirror::mirror_file(&sandbox.primary_transcript, &mirror_destination)
        .map_err(|error| format!("seed mirror destination: {error}"))?;

    let unchanged_samples = measure_milliseconds(options.warmup, options.iterations, || {
        mirror::mirror_file(&sandbox.primary_transcript, &mirror_destination)
            .map_err(|error| format!("mirror_file unchanged: {error}"))
    })?;
    metrics.push(Metric::timing(
        "interactive",
        "interactive.mirror_file_unchanged",
        unchanged_samples,
        Some("in-process mirror_file on synced transcript".into()),
    ));

    let append_samples = measure_milliseconds(options.warmup, options.iterations, || {
        let mut file = OpenOptions::new()
            .append(true)
            .open(&sandbox.primary_transcript)
            .map_err(|error| format!("append transcript: {error}"))?;
        writeln!(
            file,
            "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":\"{}\"}}}}",
            "m".repeat(900)
        )
        .map_err(|error| error.to_string())?;
        drop(file);
        mirror::mirror_file(&sandbox.primary_transcript, &mirror_destination)
            .map_err(|error| format!("mirror_file append: {error}"))
    })?;
    metrics.push(Metric::timing(
        "interactive",
        "interactive.mirror_file_append",
        append_samples,
        Some("in-process mirror_file after +1 KiB append".into()),
    ));
    let _ = fs::remove_file(&mirror_destination);

    // Measure `tx_client::tmux::Ui` attachment_map + views::list chatter.
    let core = sandbox.open_core()?;
    let ui = Ui::from_core(&core);
    let ui_samples = measure_milliseconds(options.warmup, options.iterations, || {
        let _views = views::list(&ui).map_err(|error| format!("views::list: {error}"))?;
        let _map = ui.attachment_map();
        Ok(())
    })?;
    metrics.push(Metric::timing(
        "interactive",
        "interactive.ui_views_and_attach_map",
        ui_samples,
        Some("views::list + attachment_map (3 tmux calls)".into()),
    ));

    Ok(metrics)
}

fn suite_storage(sandbox: &Sandbox) -> Result<Vec<Metric>, String> {
    let mut metrics = Vec::new();

    // 1. Installed binary footprint: `tx`, `txi`, and every shipped plugin binary present in binaries_directory.
    let mut binary_count = 0usize;
    let mut binary_total_bytes = 0u64;
    for core_bin in ["tx", "txi"] {
        let path = sandbox.binaries_directory.join(core_bin);
        if let Ok(metadata) = fs::metadata(&path) {
            binary_count += 1;
            binary_total_bytes += metadata.len();
        }
    }
    if let Ok(entries) = fs::read_dir(&sandbox.bundles_directory) {
        for entry in entries.flatten() {
            let manifest_path = entry.path().join("plugin.yaml");
            if !manifest_path.is_file() {
                continue;
            }
            if let Ok(manifest) = tx_core::plugin::Manifest::read(&manifest_path) {
                for bin in manifest.bins() {
                    let flat = sandbox.binaries_directory.join(bin);
                    let bundled = entry.path().join("bin").join(bin);
                    let binary_path = if flat.is_file() {
                        flat
                    } else if bundled.is_file() && is_binary_executable(&bundled) {
                        bundled
                    } else {
                        continue;
                    };
                    if let Ok(metadata) = fs::metadata(&binary_path) {
                        binary_count += 1;
                        binary_total_bytes += metadata.len();
                    }
                }
            }
        }
    }
    metrics.push(Metric::scalar(
        "storage",
        "storage.binaries_total_bytes",
        Unit::Bytes,
        binary_total_bytes as f64,
        false,
        Some(format!(
            "tx + txi + shipped binaries ({binary_count} files)"
        )),
    ));
    metrics.push(Metric::scalar(
        "storage",
        "storage.binary_count",
        Unit::Count,
        binary_count as f64,
        false,
        None,
    ));

    // 2. Seeded artifact multi-revision space amplification.
    let multi_dir = sandbox
        .directories
        .data
        .join("plugins/artifacts")
        .join(&sandbox.multi_rev_artifact_id);
    let multi_disk_bytes = directory_disk_bytes(&multi_dir);
    let amplification = if sandbox.multi_rev_logical_bytes > 0 {
        multi_disk_bytes as f64 / sandbox.multi_rev_logical_bytes as f64
    } else {
        0.0
    };
    metrics.push(Metric::scalar(
        "storage",
        "storage.artifact_multi_rev_bytes",
        Unit::Bytes,
        multi_disk_bytes as f64,
        false,
        Some(format!(
            "vs {} latest rev",
            crate::report::format_bytes(sandbox.multi_rev_logical_bytes as f64)
        )),
    ));
    metrics.push(Metric::scalar(
        "storage",
        "storage.artifact_amplification_ratio",
        Unit::Ratio,
        amplification,
        false,
        Some("disk bytes / latest revision bytes".into()),
    ));

    // 3. `tx gc --dry-run` coverage against seeded ended + orphaned worktrees.
    let gc_output = sandbox.run_checked(
        &mut sandbox.tx_command(&["gc", "--dry-run"]),
        "tx gc --dry-run",
    )?;
    let stdout = String::from_utf8_lossy(&gc_output.stdout);
    let detected_bytes = parse_gc_total_bytes(&stdout).unwrap_or(0);
    let coverage_pct = if sandbox.gc_expected_dead_bytes > 0 {
        (detected_bytes as f64 / sandbox.gc_expected_dead_bytes as f64 * 100.0).min(100.0)
    } else {
        100.0
    };
    metrics.push(Metric::scalar(
        "storage",
        "storage.gc_dead_bytes_coverage_pct",
        Unit::Percent,
        coverage_pct,
        true,
        Some(format!(
            "detected {} of {} (incl. {} orphan)",
            crate::report::format_bytes(detected_bytes as f64),
            crate::report::format_bytes(sandbox.gc_expected_dead_bytes as f64),
            crate::report::format_bytes(sandbox.gc_orphan_bytes as f64),
        )),
    ));

    Ok(metrics)
}

fn suite_memory(sandbox: &Sandbox) -> Result<Vec<Metric>, String> {
    let mut metrics = Vec::new();

    // 1. Sandboxed tmux server RSS.
    let pid_output = sandbox.run_checked(
        &mut sandbox.tmux_command(&["display-message", "-p", "#{pid}"]),
        "tmux server pid",
    )?;
    let server_pid: u32 = String::from_utf8_lossy(&pid_output.stdout)
        .trim()
        .parse()
        .map_err(|error| format!("parse tmux server pid: {error}"))?;
    let server_rss_kb = process_rss_kb(server_pid).unwrap_or(0);
    metrics.push(Metric::scalar(
        "memory",
        "memory.tmux_server_rss_kb",
        Unit::Kilobytes,
        server_rss_kb as f64,
        false,
        Some(format!(
            "{} live agents + 1 nested view",
            sandbox.live_agents.len()
        )),
    ));

    // 2. Orphaned `nvim --embed` leak check after `views::open` -> `views::close`.
    if command_exists("nvim") {
        let marker = format!("tx-bench-nvim-{}", uuid::Uuid::new_v4());
        let marker_file = sandbox.directories.run.join(&marker);
        fs::write(&marker_file, "benchmark buffer\n").map_err(|error| error.to_string())?;

        let core = sandbox.open_core()?;
        let ui = Ui::from_core(&core);
        let file_argument = marker_file.to_string_lossy().into_owned();
        let arguments = ["--clean".to_owned(), file_argument];
        let request = ViewRequest {
            name: "bench-nvim-leak-check",
            kind: ViewKind::Editor,
            working_directory: &sandbox.repository,
            program: "nvim",
            arguments: &arguments,
            parent_id: None,
            bound: None,
            tags: &[],
        };
        views::open(&ui, &request).map_err(|error| format!("views::open nvim: {error}"))?;
        // Wait for Neovim to finish booting its `--embed` backend before closing the view.
        std::thread::sleep(Duration::from_millis(350));
        views::close(&ui, "bench-nvim-leak-check")
            .map_err(|error| format!("views::close nvim: {error}"))?;
        std::thread::sleep(Duration::from_millis(250));

        let leaked_pids = find_processes_matching(&marker);
        let leaked_count = leaked_pids.len();
        // Clean up any leaked backend so running the benchmark never leaves orphans behind.
        for pid in leaked_pids {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        let _ = fs::remove_file(&marker_file);

        metrics.push(Metric::scalar(
            "memory",
            "memory.nvim_orphans_after_close",
            Unit::Count,
            leaked_count as f64,
            false,
            Some("surviving nvim processes after views::close".into()),
        ));
    }

    Ok(metrics)
}

fn parse_gc_total_bytes(stdout: &str) -> Option<u64> {
    let last_line = stdout.lines().rev().find(|line| !line.trim().is_empty())?;
    let size_field = last_line.split('\t').next()?.trim();
    let mut parts = size_field.split_whitespace();
    let value: f64 = parts.next()?.parse().ok()?;
    let unit = parts.next()?;
    let multiplier = match unit {
        "B" => 1.0,
        "KB" => 1_000.0,
        "MB" => 1_000_000.0,
        "GB" => 1_000_000_000.0,
        "TB" => 1_000_000_000_000.0,
        _ => return None,
    };
    Some((value * multiplier).round() as u64)
}

fn process_rss_kb(pid: u32) -> Option<u64> {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

fn find_processes_matching(needle: &str) -> Vec<u32> {
    let Ok(output) = Command::new("ps").args(["-eo", "pid=,command="]).output() else {
        return Vec::new();
    };
    let own_pid = std::process::id();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            let (pid_text, command) = trimmed.split_once(char::is_whitespace)?;
            let pid: u32 = pid_text.parse().ok()?;
            if pid == own_pid || !command.contains(needle) {
                return None;
            }
            Some(pid)
        })
        .collect()
}

fn command_exists(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// Returns true when `path` looks like a compiled native executable (Mach-O or ELF), not a shell script.
fn is_binary_executable(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    !bytes.starts_with(b"#!")
}

/// Resolves the directory containing `tx` (and built plugin binaries when run in a repo checkout).
pub fn resolve_binaries_directory(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }
    let cwd_release = PathBuf::from("target/release");
    if cwd_release.join("tx").is_file() {
        return Ok(cwd_release);
    }
    if let Some(tx_bin) = std::env::var_os("TX_BIN").filter(|value| !value.is_empty())
        && let Some(parent) = PathBuf::from(tx_bin).parent()
        && parent.join("tx").is_file()
    {
        return Ok(parent.to_owned());
    }
    let current =
        std::env::current_exe().map_err(|error| format!("locate current executable: {error}"))?;
    let directory = current
        .parent()
        .ok_or_else(|| "current executable has no parent directory".to_owned())?;
    Ok(directory.to_owned())
}
