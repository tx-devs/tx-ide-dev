//! Isolated benchmark sandbox: temp directories under `/tmp`, symlinked shipped plugins,
//! dedicated private tmux server killed on `Drop`, and deterministic scaled synthetic fixtures.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use serde_json::{Map, Value, json};
use tx_core::plugin::Manifest;
use tx_core::store::AgentStore;
use tx_core::{
    Agent, AgentId, CoreConfig, Directories, EngineKind, IdleReason, LlmEngineState, TxCore,
};

/// Parameterized fixture size for reproducible scaling tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    Small,
    Realistic,
    Heavy,
}

impl Scale {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "small" => Ok(Self::Small),
            "realistic" => Ok(Self::Realistic),
            "heavy" => Ok(Self::Heavy),
            other => Err(format!(
                "unknown scale {other:?} (expected small, realistic, or heavy)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Realistic => "realistic",
            Self::Heavy => "heavy",
        }
    }

    pub fn live_agents(self) -> usize {
        match self {
            Self::Small => 3,
            Self::Realistic => 5,
            Self::Heavy => 12,
        }
    }

    pub fn ended_agents(self) -> usize {
        match self {
            Self::Small => 7,
            Self::Realistic => 95,
            Self::Heavy => 488,
        }
    }

    pub fn artifacts(self) -> usize {
        match self {
            Self::Small => 20,
            Self::Realistic => 200,
            Self::Heavy => 600,
        }
    }

    pub fn log_lines(self) -> usize {
        match self {
            Self::Small => 500,
            Self::Realistic => 3_000,
            Self::Heavy => 20_000,
        }
    }

    /// Size of the primary synthetic Claude transcript in MiB.
    pub fn transcript_megabytes(self) -> usize {
        match self {
            Self::Small => 1,
            Self::Realistic => 16,
            Self::Heavy => 32,
        }
    }

    pub fn multi_revision_count(self) -> usize {
        match self {
            Self::Small => 10,
            Self::Realistic => 50,
            Self::Heavy => 100,
        }
    }

    pub fn gc_ended_worktrees(self) -> usize {
        match self {
            Self::Small => 2,
            Self::Realistic => 6,
            Self::Heavy => 12,
        }
    }
}

/// Isolated environment holding a private tmux server and seeded `tx` state.
/// Its private tmux server is killed and its temp directories are deleted when it is dropped,
/// and by its [`spawn_reaper`] process when this program ends without dropping it.
pub struct Sandbox {
    _root: tempfile::TempDir,
    reaper: Child,
    pub home: PathBuf,
    pub directories: Directories,
    pub binaries_directory: PathBuf,
    pub bundles_directory: PathBuf,
    pub repository: PathBuf,
    pub live_agents: Vec<SeededAgent>,
    pub ended_agents: Vec<SeededAgent>,
    /// Panes inside a view session: one nested-attached to live_agents[0], one empty shell.
    pub nested_agent_pane: String,
    pub empty_shell_pane: String,
    /// Pane id inside `live_agents[0]`'s own tmux session (for `tx whoami`).
    pub primary_agent_pane: String,
    /// Primary synthetic Claude transcript path referenced by `live_agents[0]`.
    pub primary_transcript: PathBuf,
    /// Total synthetic dead `target/` bytes created in ended + orphaned worktrees.
    pub gc_expected_dead_bytes: u64,
    /// Bytes placed inside an orphaned worktree (no agent record).
    pub gc_orphan_bytes: u64,
    /// Artifact id of the multi-revision document used to measure storage amplification.
    pub multi_rev_artifact_id: String,
    /// Logical byte size of the latest revision of `multi_rev_artifact_id`.
    pub multi_rev_logical_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct SeededAgent {
    pub id: AgentId,
    pub name: String,
}

impl Sandbox {
    pub fn create(
        scale: Scale,
        binaries_directory: &Path,
        bundles_directory: &Path,
    ) -> Result<Self, String> {
        let root = tempfile::Builder::new()
            .prefix("txb-")
            .tempdir_in("/tmp")
            .map_err(|error| format!("create sandbox tempdir: {error}"))?;
        let home = root.path().join("home");
        let directories = Directories::under(&home);
        let reaper = spawn_reaper(root.path(), &directories.run.join("tmux.sock"))?;
        for directory in [
            &directories.config,
            &directories.data,
            &directories.state,
            &directories.cache,
            &directories.run,
        ] {
            fs::create_dir_all(directory)
                .map_err(|error| format!("create {}: {error}", directory.display()))?;
        }

        let shipped_root = directories.data.join("shipped");
        link_shipped_plugins(bundles_directory, binaries_directory, &shipped_root)?;

        // Stamp update-version so `tx` runs cleanly without pending update warnings.
        let latest_step = tx_core::updates::UPDATE_STEPS
            .last()
            .map_or(0, |step| step.version);
        fs::write(
            directories.data.join(tx_core::updates::STAMP_FILE),
            format!("{latest_step}\n"),
        )
        .map_err(|error| format!("write update-version: {error}"))?;

        // Write a minimal tmux.conf for the isolated server so `tx` calls never touch user state.
        let tmux_conf = directories.data.join("tmux.conf");
        fs::write(
            &tmux_conf,
            "# tx-core server config (tx-bench)\nset -s exit-empty on\nset -g history-limit 50000\n",
        )
        .map_err(|error| format!("write tmux.conf: {error}"))?;

        let repository = create_git_repository(&root.path().join("repo"))?;
        let worktrees_root = directories.data.join("worktrees");
        let repo_group = worktrees_root.join("bench-repo-deadbeef");
        fs::create_dir_all(&repo_group).map_err(|error| error.to_string())?;

        // Seed synthetic Claude home with a large transcript and sidecars for live_agents[0].
        let claude_project = home.join(".claude/projects/bench-repo");
        fs::create_dir_all(&claude_project).map_err(|error| error.to_string())?;

        let store = AgentStore::new(directories.data.join("agents"));
        let now = tx_core::events::now();

        let mut live_agents = Vec::with_capacity(scale.live_agents());
        let mut primary_transcript = PathBuf::new();
        let mut primary_agent_pane = String::new();

        for index in 0..scale.live_agents() {
            let id = AgentId::mint();
            let name = format!("bench-live-{index:02}");
            let worktree = repo_group.join(format!("bench-repo--{name}"));
            fs::create_dir_all(&worktree).map_err(|error| error.to_string())?;

            let mut ext = BTreeMap::new();
            if index == 0 {
                let transcript = claude_project.join(format!("{id}.jsonl"));
                write_synthetic_transcript(&transcript, scale.transcript_megabytes())?;
                // Add a few realistic sidecar files next to the transcript.
                let sidecars = claude_project.join(id.as_str()).join("tool-results");
                fs::create_dir_all(&sidecars).map_err(|error| error.to_string())?;
                for sidecar_index in 0..8 {
                    fs::write(
                        sidecars.join(format!("result-{sidecar_index:02}.txt")),
                        "x".repeat(4096),
                    )
                    .map_err(|error| error.to_string())?;
                }
                // Pre-seed archive so no-op PreToolUse sees an already-synced archive.
                let archive_dir = directories
                    .data
                    .join("agents")
                    .join(id.as_str())
                    .join("archive");
                fs::create_dir_all(&archive_dir).map_err(|error| error.to_string())?;
                fs::copy(&transcript, archive_dir.join(format!("{id}.jsonl")))
                    .map_err(|error| error.to_string())?;
                let archived_sidecars = archive_dir.join(id.as_str()).join("tool-results");
                fs::create_dir_all(&archived_sidecars).map_err(|error| error.to_string())?;
                for sidecar_index in 0..8 {
                    fs::write(
                        archived_sidecars.join(format!("result-{sidecar_index:02}.txt")),
                        "x".repeat(4096),
                    )
                    .map_err(|error| error.to_string())?;
                }
                primary_transcript = transcript.clone();
                ext.insert(
                    "claude".to_owned(),
                    json!({
                        "model": "sonnet",
                        "effort": "medium",
                        "conversation_id": id.as_str(),
                        "transcript_path": transcript.to_string_lossy(),
                    }),
                );
            } else {
                ext.insert(
                    "claude".to_owned(),
                    json!({
                        "model": "sonnet",
                        "effort": "medium",
                        "conversation_id": id.as_str(),
                    }),
                );
            }

            let state = if index == 0 {
                LlmEngineState::Working
            } else {
                LlmEngineState::Idle
            };
            let idle_reason = if state == LlmEngineState::Idle {
                Some(IdleReason::Finished)
            } else {
                None
            };
            let agent = Agent {
                id: id.clone(),
                name: name.clone(),
                engine: EngineKind::CLAUDE,
                working_directory: worktree.clone(),
                roles: vec!["developer".to_owned()],
                definition: None,
                state,
                idle_reason,
                created_at: now - 3600.0 + index as f64,
                last_modified_at: now - 60.0 + index as f64,
                last_activity_at: Some(now - 30.0 + index as f64),
                tags: vec!["bench".to_owned(), format!("lane-{}", index % 3)],
                env: Vec::new(),
                parent_id: None,
                ext,
                other: Map::new(),
            };
            store
                .save(&agent)
                .map_err(|error| format!("save live agent: {error}"))?;

            // Start a real detached tmux session on the isolated server for this live agent.
            let pane_id = start_tmux_agent_session(
                &directories.run.join("tmux.sock"),
                &tmux_conf,
                &name,
                &id,
                &worktree,
            )?;
            if index == 0 {
                primary_agent_pane = pane_id;
            }

            live_agents.push(SeededAgent { id, name });
        }

        // Seed ended agents — first `gc_ended_worktrees` get real git worktrees with synthetic `target/` files.
        let mut ended_agents = Vec::with_capacity(scale.ended_agents());
        let mut gc_expected_dead_bytes = 0u64;
        for index in 0..scale.ended_agents() {
            let id = AgentId::mint();
            let name = format!("bench-ended-{index:04}");
            let worktree = repo_group.join(format!("bench-repo--{name}"));
            if index < scale.gc_ended_worktrees() {
                add_git_worktree(&repository, &worktree)?;
                gc_expected_dead_bytes += seed_fake_target(&worktree, 32)?;
            }

            let ended_at = now - 3.0 * 86_400.0 - index as f64;
            let agent = Agent {
                id: id.clone(),
                name: name.clone(),
                engine: EngineKind::CLAUDE,
                working_directory: worktree.clone(),
                roles: vec!["developer".to_owned()],
                definition: None,
                state: LlmEngineState::Ended,
                idle_reason: None,
                created_at: ended_at - 1800.0,
                last_modified_at: ended_at,
                last_activity_at: Some(ended_at),
                tags: vec!["bench".to_owned()],
                env: Vec::new(),
                parent_id: None,
                ext: BTreeMap::new(),
                other: Map::new(),
            };
            store
                .save(&agent)
                .map_err(|error| format!("save ended agent: {error}"))?;

            ended_agents.push(SeededAgent { id, name });
        }

        // Seed one orphaned worktree with no agent record to test `tx gc` orphan detection.
        let orphan_worktree = repo_group.join("bench-repo--orphan-worktree");
        add_git_worktree(&repository, &orphan_worktree)?;
        let gc_orphan_bytes = seed_fake_target(&orphan_worktree, 48)?;
        gc_expected_dead_bytes += gc_orphan_bytes;

        // Seed a view session with two panes: pane 1 nested-attached to live_agents[0], pane 2 empty shell.
        let (nested_agent_pane, empty_shell_pane) = create_view_session(
            &directories.run.join("tmux.sock"),
            &tmux_conf,
            &live_agents[0].name,
            &repository,
        )?;

        // Seed artifacts store (including one multi-revision document).
        let (multi_rev_artifact_id, multi_rev_logical_bytes) = seed_artifacts(
            &directories.data.join("plugins/artifacts"),
            &live_agents[0].id,
            scale.artifacts(),
            scale.multi_revision_count(),
            now,
        )?;

        // Seed synthetic log.jsonl.
        seed_event_log(
            &directories.data.join("log.jsonl"),
            &live_agents,
            scale.log_lines(),
            now,
        )?;

        Ok(Self {
            _root: root,
            reaper,
            home,
            directories,
            binaries_directory: binaries_directory.to_owned(),
            bundles_directory: bundles_directory.to_owned(),
            repository,
            live_agents,
            ended_agents,
            nested_agent_pane,
            empty_shell_pane,
            primary_agent_pane,
            primary_transcript,
            gc_expected_dead_bytes,
            gc_orphan_bytes,
            multi_rev_artifact_id,
            multi_rev_logical_bytes,
        })
    }

    pub fn socket(&self) -> PathBuf {
        self.directories.run.join("tmux.sock")
    }

    pub fn tmux_conf(&self) -> PathBuf {
        self.directories.data.join("tmux.conf")
    }

    pub fn tx_binary(&self) -> PathBuf {
        self.binaries_directory.join("tx")
    }

    pub fn plugin_binary(&self, name: &str) -> PathBuf {
        let flat = self.binaries_directory.join(name);
        if flat.is_file() {
            return flat;
        }
        let plugin_id = name.strip_prefix("tx-").unwrap_or(name);
        let bundled = self
            .bundles_directory
            .join(plugin_id)
            .join("bin")
            .join(name);
        if bundled.is_file() {
            return bundled;
        }
        flat
    }

    pub fn core_config(&self) -> CoreConfig {
        CoreConfig::new(self.directories.clone())
    }

    pub fn open_core(&self) -> Result<TxCore, String> {
        TxCore::open(self.core_config()).map_err(|error| format!("TxCore::open: {error}"))
    }

    /// Configures a `Command` to target only this isolated sandbox (never the operator's live IDE).
    pub fn configure_command(&self, command: &mut Command) {
        command
            .env("HOME", &self.home)
            .env("TX_CONFIG_DIR", &self.directories.config)
            .env("TX_DATA_DIR", &self.directories.data)
            .env("TX_STATE_DIR", &self.directories.state)
            .env("TX_CACHE_DIR", &self.directories.cache)
            .env("TX_RUNTIME_DIR", &self.directories.run)
            .env("TX_TMUX_SOCKET", self.socket())
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env_remove("TMUX")
            .env_remove("TX_SESSION_ID")
            .env_remove("TX_PLUGIN_GIVEN")
            .env_remove("TX_PLUGIN_ID")
            .env_remove("TX_PLUGIN_DIR")
            .env_remove("TX_PLUGIN_DATA_DIR")
            .env_remove("TX_PLUGIN_SETTINGS");
    }

    pub fn tx_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.tx_binary());
        self.configure_command(&mut command);
        command.args(args);
        command.stdin(Stdio::null());
        command
    }

    pub fn tmux_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("tmux");
        command
            .arg("-S")
            .arg(self.socket())
            .arg("-f")
            .arg(self.tmux_conf())
            .args(args)
            .stdin(Stdio::null())
            .env_remove("TMUX");
        command
    }

    pub fn run_checked(&self, command: &mut Command, label: &str) -> Result<Output, String> {
        let output = command
            .output()
            .map_err(|error| format!("spawn {label}: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "{label} exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(output)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        drop(self.reaper.stdin.take());
        let _ = self.reaper.wait();
    }
}

/// The sandbox's teardown, as a process of its own: a shell that waits for its stdin to close,
/// then kills the private tmux server and removes the root. This program holds the other end,
/// so the teardown runs when the sandbox is dropped and also when the program ends without
/// dropping it: a signal, a closed popup, a quit while a worker thread still runs suites. The
/// shell has its own process group and ignores the terminal's signals, so it outlives both.
fn spawn_reaper(root: &Path, socket: &Path) -> Result<Child, String> {
    const SCRIPT: &str = r#"trap '' HUP INT TERM
read -r _
tmux -S "$1" kill-server
rm -rf "$0""#;
    Command::new("sh")
        .args(["-c", SCRIPT])
        .arg(root)
        .arg(socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| format!("spawn sandbox reaper: {error}"))
}

fn link_shipped_plugins(
    bundles_directory: &Path,
    binaries_directory: &Path,
    destination: &Path,
) -> Result<(), String> {
    fs::create_dir_all(destination).map_err(|error| error.to_string())?;
    let entries = fs::read_dir(bundles_directory)
        .map_err(|error| format!("read bundles {}: {error}", bundles_directory.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let source = entry.path();
        let manifest_path = source.join("plugin.yaml");
        if !manifest_path.is_file() {
            continue;
        }
        let manifest = Manifest::read(&manifest_path)
            .map_err(|error| format!("read {}: {error}", manifest_path.display()))?;
        let bundle = destination.join(&manifest.id);
        symlink_file(&manifest_path, &bundle.join("plugin.yaml"))?;
        for resource in &manifest.resources {
            let source_resource = source.join(resource);
            if source_resource.exists() {
                symlink_file(&source_resource, &bundle.join(resource))?;
            }
        }
        for bin in manifest.bins() {
            let bundled = source.join("bin").join(bin);
            let flat = binaries_directory.join(bin);
            let program = if flat.is_file() { flat } else { bundled };
            if program.exists() {
                symlink_file(&program, &bundle.join("bin").join(bin))?;
            }
        }
    }
    // Write a `.stamp` so `Index` trusts the shipped root without warning.
    let stamp = json!({ "tx_version": env!("CARGO_PKG_VERSION") }).to_string();
    fs::write(destination.join(".stamp"), stamp).map_err(|error| error.to_string())?;
    Ok(())
}

fn symlink_file(target: &Path, link: &Path) -> Result<(), String> {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::os::unix::fs::symlink(target, link).map_err(|error| {
        format!(
            "symlink {} -> {}: {error}",
            link.display(),
            target.display()
        )
    })
}

fn create_git_repository(directory: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    fs::write(directory.join("README.md"), "# tx-bench repo\n")
        .map_err(|error| error.to_string())?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "README.md"],
        &[
            "-c",
            "user.name=tx-bench",
            "-c",
            "user.email=bench@tx.local",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    ] {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .map_err(|error| format!("git {args:?}: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    Ok(directory.to_owned())
}

fn add_git_worktree(repository: &Path, worktree: &Path) -> Result<(), String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["worktree", "add", "--detach", "-q"])
        .arg(worktree)
        .arg("HEAD")
        .output()
        .map_err(|error| format!("git worktree add: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git worktree add {}: {}",
            worktree.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

/// Seeds a realistic nested `target/debug/deps` + `target/debug/incremental` tree and returns
/// allocated bytes on disk.
fn seed_fake_target(worktree: &Path, file_count: usize) -> Result<u64, String> {
    let deps = worktree.join("target/debug/deps");
    let incremental = worktree.join("target/debug/incremental/crate_a/s-001");
    fs::create_dir_all(&deps).map_err(|error| error.to_string())?;
    fs::create_dir_all(&incremental).map_err(|error| error.to_string())?;
    let payload = vec![0x5Au8; 16 * 1024];
    for index in 0..file_count {
        let path = if index % 2 == 0 {
            deps.join(format!("libdep_{index:03}.rlib"))
        } else {
            incremental.join(format!("query_{index:03}.bin"))
        };
        fs::write(&path, &payload).map_err(|error| error.to_string())?;
    }
    Ok(directory_disk_bytes(&worktree.join("target")))
}

fn start_tmux_agent_session(
    socket: &Path,
    tmux_conf: &Path,
    name: &str,
    id: &AgentId,
    working_directory: &Path,
) -> Result<String, String> {
    let output = Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .arg("-f")
        .arg(tmux_conf)
        .args([
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            name,
            "-c",
            &working_directory.to_string_lossy(),
            "sleep",
            "3600",
        ])
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("tmux new-session {name}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "tmux new-session {name} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let pane_id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let set_option = Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .arg("-f")
        .arg(tmux_conf)
        .args([
            "set-option",
            "-t",
            &format!("={name}:"),
            "@tx-id",
            id.as_str(),
        ])
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("tmux set-option @tx-id: {error}"))?;
    if !set_option.success() {
        return Err(format!("tmux set-option @tx-id for {name} failed"));
    }
    Ok(pane_id)
}

fn create_view_session(
    socket: &Path,
    tmux_conf: &Path,
    agent_session_name: &str,
    working_directory: &Path,
) -> Result<(String, String), String> {
    let view_name = "bench-view".to_owned();
    let attach_command = format!(
        "TMUX= tmux -S '{}' attach -t '={}'",
        socket.display(),
        agent_session_name
    );
    let output = Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .arg("-f")
        .arg(tmux_conf)
        .args([
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            &view_name,
            "-c",
            &working_directory.to_string_lossy(),
            "sh",
            "-c",
            &attach_command,
        ])
        .env_remove("TMUX")
        .output()
        .map_err(|error| format!("tmux create view: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "tmux create view failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let nested_pane = String::from_utf8_lossy(&output.stdout).trim().to_owned();

    let split_output = Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .arg("-f")
        .arg(tmux_conf)
        .args([
            "split-window",
            "-d",
            "-h",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            &format!("={view_name}:"),
            "-c",
            &working_directory.to_string_lossy(),
            "sleep",
            "3600",
        ])
        .env_remove("TMUX")
        .output()
        .map_err(|error| format!("tmux split view: {error}"))?;
    if !split_output.status.success() {
        return Err(format!(
            "tmux split view failed: {}",
            String::from_utf8_lossy(&split_output.stderr)
        ));
    }
    let empty_pane = String::from_utf8_lossy(&split_output.stdout)
        .trim()
        .to_owned();

    // Mark as a tx view and wait briefly for the nested client to register with tmux.
    let _ = Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .arg("-f")
        .arg(tmux_conf)
        .args([
            "set-option",
            "-t",
            &format!("={view_name}:"),
            "@tx-view",
            "1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("TMUX")
        .status();
    std::thread::sleep(std::time::Duration::from_millis(80));

    Ok((nested_pane, empty_pane))
}

fn write_synthetic_transcript(path: &Path, target_megabytes: usize) -> Result<(), String> {
    let target_bytes = target_megabytes * 1024 * 1024;
    let file = File::create(path).map_err(|error| format!("create transcript: {error}"))?;
    let mut writer = BufWriter::new(file);
    let mut written = 0usize;
    let mut turn = 0usize;
    let body = "Synthetic assistant output chunk for benchmarking transcript archive mirroring and tail parsing. ".repeat(10);
    while written < target_bytes {
        let role = if turn.is_multiple_of(2) {
            "user"
        } else {
            "assistant"
        };
        let line = format!(
            "{{\"type\":\"{role}\",\"uuid\":\"turn-{turn:06}\",\"timestamp\":\"2026-12-12T19:00:00Z\",\"message\":{{\"role\":\"{role}\",\"content\":\"{body}\"}}}}\n"
        );
        writer
            .write_all(line.as_bytes())
            .map_err(|error| error.to_string())?;
        written += line.len();
        turn += 1;
    }
    writer.flush().map_err(|error| error.to_string())?;
    Ok(())
}

fn seed_artifacts(
    directory: &Path,
    owner_id: &AgentId,
    count: usize,
    multi_revisions: usize,
    now: f64,
) -> Result<(String, u64), String> {
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let mut multi_id = String::new();
    let mut multi_logical_bytes = 0u64;

    for index in 0..count {
        let id = uuid::Uuid::new_v4().to_string();
        let archived = index % 10 == 9;
        let is_multi = index == 0;
        let revisions = if is_multi { multi_revisions } else { 1 };
        let content_dir = directory.join(&id);
        let revs_dir = content_dir.join("revs");
        fs::create_dir_all(&revs_dir).map_err(|error| error.to_string())?;

        let mut history = Vec::with_capacity(revisions);
        let mut latest_body = String::new();
        for rev in 0..revisions {
            if is_multi {
                latest_body.push_str(&format!(
                    "## Revision {rev}\n{}\n\n",
                    "Benchmark markdown prose line detailing status and design decisions. "
                        .repeat(18)
                ));
            } else {
                latest_body = format!(
                    "# Artifact {index}\n\n{}\n",
                    "Body paragraph for synthetic artifact benchmark. ".repeat(40)
                );
            }
            fs::write(revs_dir.join(format!("{rev}.md")), &latest_body)
                .map_err(|error| error.to_string())?;
            history.push(json!({
                "session_id": owner_id.as_str(),
                "at": now - (count - index) as f64 * 60.0 + rev as f64,
                "rev": rev,
                "changes": Value::Null,
            }));
        }
        fs::write(content_dir.join("current.md"), &latest_body)
            .map_err(|error| error.to_string())?;

        if is_multi {
            multi_id = id.clone();
            multi_logical_bytes = latest_body.len() as u64;
        }

        let record = json!({
            "artifact_schema_version": 2,
            "id": id,
            "title": format!("Benchmark artifact #{index:03}"),
            "filename": "doc.md",
            "created_at": now - (count - index) as f64 * 60.0,
            "group": Value::Null,
            "history": history,
            "kind": { "kind": "document", "file": "doc.md" },
            "archived": archived,
        });
        let payload = serde_json::to_string_pretty(&record).map_err(|error| error.to_string())?;
        fs::write(directory.join(format!("{id}.json")), payload)
            .map_err(|error| error.to_string())?;
    }

    Ok((multi_id, multi_logical_bytes))
}

fn seed_event_log(
    path: &Path,
    live_agents: &[SeededAgent],
    line_count: usize,
    now: f64,
) -> Result<(), String> {
    let file = File::create(path).map_err(|error| error.to_string())?;
    let mut writer = BufWriter::new(file);
    for index in 0..line_count {
        let agent = &live_agents[index % live_agents.len()];
        let ts = now - (line_count - index) as f64;
        let line = json!({
            "ts": ts,
            "actor": "",
            "type": "state-changed",
            "id": agent.id.as_str(),
            "name": agent.name,
            "msg": "working → idle",
        })
        .to_string();
        writeln!(writer, "{line}").map_err(|error| error.to_string())?;
    }
    writer.flush().map_err(|error| error.to_string())?;
    Ok(())
}

/// Allocated disk bytes under `path` (recursively, not following symlinks), counting each inode once.
pub fn directory_disk_bytes(path: &Path) -> u64 {
    use std::collections::HashSet;
    use std::os::unix::fs::MetadataExt;

    fn walk(path: &Path, seen: &mut HashSet<(u64, u64)>) -> u64 {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return 0;
        };
        let mut total = 0u64;
        if seen.insert((metadata.dev(), metadata.ino())) {
            total += metadata.blocks() * 512;
        }
        if metadata.is_dir()
            && let Ok(entries) = fs::read_dir(path)
        {
            for entry in entries.flatten() {
                total += walk(&entry.path(), seen);
            }
        }
        total
    }

    let mut seen = HashSet::new();
    walk(path, &mut seen)
}
