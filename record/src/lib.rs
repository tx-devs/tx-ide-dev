//! `tx record`: isolated VHS recordings of `tx dev` instances with burned-in color-coded keybar
//! and speed-controlled HTML review reports.

pub mod events;
pub mod ffmpeg;
pub mod html;
pub mod keybar;

use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tx_core::config::{Directories, SOCKET_FILE};
use tx_core::host::args::Global;
use tx_core::host::setup::{APPNAME_ENV, DEFAULT_APPNAME, directories as resolve_xdg_directories};
use tx_core::host::user_config;

use crate::events::parse_vhs_log;
use crate::ffmpeg::{burn_keybar_mp4, copy_or_retime_mp4, encode_gif, probe_video};
use crate::html::{ReportClip, ReportInput, write_html_report};
use crate::keybar::KeybarRenderer;

const DEV_METADATA_FILE: &str = "dev-instance.json";
const DEFAULT_GIF_WIDTH: u32 = 1280;
const DEFAULT_UPLOAD_TAG: &str = "pr-media";
const DEFAULT_CHECK_TIMEOUT_SECONDS: u64 = 180;
const MAX_UPLOAD_BYTES: u64 = 10 * 1024 * 1024; // 10 MB GitHub inline media limit

pub const USAGE: &str = "\
usage: tx record <subcommand> ...

Record isolated `tx dev` instances with VHS, burning a color-coded right-to-left keybar
into MP4/GIF outputs and generating speed-controlled self-contained HTML review pages.
Never attaches to or records the live `tx-ide` server.

subcommands:
  run <instance> <tape> -o <out.mp4> [--speed <N>] [--gif [<out.gif>]]
      [--no-keybar] [--html <out.html>] [--title <title>] [--allow-real-engine]
      Run <tape> strictly against fake-engine dev instance <instance> (refusing instances
      with configured remotes unless --allow-real-engine is passed), burn the bottom
      keybar into <out.mp4>, and optionally emit a companion GIF or HTML review page.

  report -o <out.html> [--title <title>] [--before <mp4>] [--after <mp4>]
      [--compare-tape <tape>] [--clip <label>=<mp4>]... [--tape <file.tape>]...
      Assemble recorded MP4 clips (and/or a synchronized Before/After pair) into a
      self-contained full-width HTML review page with 0.5x/1x/1.5x/2x/4x speed controls.

  check <file.mp4> [--expect <description>] [--timeout <seconds>]
      Spawn a short-lived read-only Neon session via `tx create` to watch <file.mp4>
      for private info and visual quality, stop it once it writes PASS/FAIL, print the
      verdict, and exit 0 on PASS or 1 on FAIL.

  upload <file.gif> --name <asset-name> [--repo <owner/repo>] [--tag <tag>]
      Upload a verified GIF/WebP/PNG to GitHub Release asset storage (defaults to the
      current repo's `pr-media` pre-release, zero git-history bloat) and print its URL.

  attach <instance> [view]
      Tape helper: strip all TMUX*/TX_* variables, verify the socket belongs to
      <instance> (refusing live tx-ide), and exec `<instance>'s tx ui view attach`.
";

#[derive(Deserialize)]
struct DevInstanceMetadata {
    tx_bin: PathBuf,
    #[serde(default)]
    fake_engine: bool,
}

#[derive(Debug)]
enum Error {
    Usage(String),
    Failed(String),
}

impl Error {
    fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }
}

pub fn run(arguments: &[String]) -> u8 {
    match dispatch(arguments) {
        Ok(code) => code,
        Err(Error::Usage(message)) => {
            eprintln!("tx record: {message}\n{USAGE}");
            2
        }
        Err(Error::Failed(message)) => {
            eprintln!("tx record: {message}");
            1
        }
    }
}

fn dispatch(arguments: &[String]) -> Result<u8, Error> {
    let Some((first, rest)) = arguments.split_first() else {
        print!("{USAGE}");
        return Ok(0);
    };
    match first.as_str() {
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(0)
        }
        "run" => command_run(rest),
        "report" => command_report(rest),
        "check" => command_check(rest),
        "upload" => command_upload(rest),
        "attach" => command_attach(rest),
        other => Err(Error::usage(format!("unknown subcommand {other:?}"))),
    }
}

pub fn validate_instance_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || !name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_.-".contains(character))
    {
        return Err(format!(
            "instance name {name:?} must match [A-Za-z0-9_.-]+ (valid TX_APPNAME)"
        ));
    }
    if name == DEFAULT_APPNAME {
        return Err(format!(
            "refusing to record live instance {DEFAULT_APPNAME:?}; target an isolated `tx dev` instance instead"
        ));
    }
    Ok(())
}

fn directories_for(name: &str) -> Result<Directories, Error> {
    validate_instance_name(name).map_err(Error::usage)?;
    let clean_env = |key: &str| -> Option<OsString> {
        if key.starts_with("TX_") {
            None
        } else {
            std::env::var_os(key).filter(|value| !value.is_empty())
        }
    };
    resolve_xdg_directories(&Global::default(), name, &clean_env)
        .map_err(|error| Error::failed(error.to_string()))
}

fn load_dev_metadata(name: &str) -> Result<(Directories, DevInstanceMetadata), Error> {
    let directories = directories_for(name)?;
    let metadata_path = directories.state.join(DEV_METADATA_FILE);
    let text = std::fs::read_to_string(&metadata_path).map_err(|error| {
        Error::failed(format!(
            "dev instance {name:?} metadata missing at {}: {error} (create it with `tx dev create {name} --fake-engine`)",
            metadata_path.display()
        ))
    })?;
    let metadata: DevInstanceMetadata = serde_json::from_str(&text)
        .map_err(|error| Error::failed(format!("parse {}: {error}", metadata_path.display())))?;
    Ok((directories, metadata))
}

fn verify_safe_recording_instance(
    name: &str,
    directories: &Directories,
    metadata: &DevInstanceMetadata,
    allow_real_engine: bool,
) -> Result<(), Error> {
    if !allow_real_engine && !metadata.fake_engine {
        return Err(Error::failed(format!(
            "dev instance {name:?} was not created with --fake-engine (pass --allow-real-engine to override)"
        )));
    }
    let config_path = directories.config.join(user_config::FILE_NAME);
    if config_path.is_file() {
        let loaded = user_config::load(&config_path)
            .map_err(|error| Error::failed(format!("read {}: {error}", config_path.display())))?;
        if !loaded.remotes.is_empty() {
            let names: Vec<&str> = loaded.remotes.keys().map(String::as_str).collect();
            return Err(Error::failed(format!(
                "refusing to record dev instance {name:?}: remotes configured ({}) could leak live hosts",
                names.join(", ")
            )));
        }
    }
    Ok(())
}

fn strip_tx_and_tmux(command: &mut Command) {
    for (key, _) in std::env::vars_os() {
        let lossy = key.to_string_lossy();
        if lossy == "TMUX" || lossy.starts_with("TMUX_") || lossy.starts_with("TX_") {
            command.env_remove(&key);
        }
    }
}

fn verify_isolated_socket(
    tx_bin: &Path,
    instance: &str,
    expected_socket: &Path,
    view: &str,
) -> Result<(), Error> {
    let mut command = Command::new(tx_bin);
    strip_tx_and_tmux(&mut command);
    let output = command
        .env(APPNAME_ENV, instance)
        .args(["where", view])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            Error::failed(format!(
                "cannot run {} where {view}: {error}",
                tx_bin.display()
            ))
        })?;
    if !output.status.success() {
        return Err(Error::failed(format!(
            "view {view:?} not found in dev instance {instance:?}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let resolved = String::from_utf8_lossy(&output.stdout);
    let resolved_socket = resolved.split('\t').next().unwrap_or("").trim();
    if resolved_socket != expected_socket.to_string_lossy() {
        return Err(Error::failed(format!(
            "refusing to attach: resolved socket {resolved_socket:?} does not match dev instance socket {}",
            expected_socket.display()
        )));
    }
    Ok(())
}

fn is_help_request(arguments: &[String]) -> bool {
    arguments
        .iter()
        .any(|argument| argument == "-h" || argument == "--help")
}

fn command_attach(arguments: &[String]) -> Result<u8, Error> {
    if is_help_request(arguments) {
        print!("{USAGE}");
        return Ok(0);
    }
    let (instance, view) = match arguments {
        [instance] => (instance.as_str(), "home"),
        [instance, view] => (instance.as_str(), view.as_str()),
        _ => return Err(Error::usage("attach takes <instance> [view]")),
    };
    let (directories, metadata) = load_dev_metadata(instance)?;
    let tx_bin = metadata.tx_bin;
    let expected_socket = directories.run.join(SOCKET_FILE);
    verify_isolated_socket(&tx_bin, instance, &expected_socket, view)?;

    let mut command = Command::new(&tx_bin);
    strip_tx_and_tmux(&mut command);
    command
        .env(APPNAME_ENV, instance)
        .args(["ui", "view", "attach", view]);
    let error = command.exec();
    Err(Error::failed(format!(
        "cannot exec {} ui view attach {view}: {error}",
        tx_bin.display()
    )))
}

struct RunOptions {
    instance: String,
    tape: PathBuf,
    output_mp4: PathBuf,
    speed: f64,
    gif: Option<PathBuf>,
    no_keybar: bool,
    html: Option<PathBuf>,
    title: Option<String>,
    allow_real_engine: bool,
}

fn parse_run_options(arguments: &[String]) -> Result<RunOptions, Error> {
    let mut positionals: Vec<String> = Vec::new();
    let mut output_mp4: Option<PathBuf> = None;
    let mut speed: f64 = 1.0;
    let mut gif_requested = false;
    let mut gif_path: Option<PathBuf> = None;
    let mut no_keybar = false;
    let mut html: Option<PathBuf> = None;
    let mut title: Option<String> = None;
    let mut allow_real_engine = false;

    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "-o" | "--output" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("run: -o/--output needs a file path"))?;
                output_mp4 = Some(PathBuf::from(value));
                index += 2;
            }
            "--speed" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("run: --speed needs a positive number"))?;
                let parsed: f64 = value
                    .parse()
                    .map_err(|_| Error::usage(format!("run: invalid --speed {value:?}")))?;
                if !parsed.is_finite() || parsed <= 0.0 || parsed > 16.0 {
                    return Err(Error::usage("run: --speed must be between 0 and 16"));
                }
                speed = parsed;
                index += 2;
            }
            "--gif" => {
                gif_requested = true;
                if let Some(next) = arguments.get(index + 1)
                    && !next.starts_with('-')
                {
                    gif_path = Some(PathBuf::from(next));
                    index += 2;
                } else {
                    index += 1;
                }
            }
            "--no-keybar" => {
                no_keybar = true;
                index += 1;
            }
            "--allow-real-engine" => {
                allow_real_engine = true;
                index += 1;
            }
            "--html" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("run: --html needs a file path"))?;
                html = Some(PathBuf::from(value));
                index += 2;
            }
            "--title" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("run: --title needs text"))?;
                title = Some(value.clone());
                index += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(Error::usage(format!("run: unknown flag {flag:?}")));
            }
            positional => {
                positionals.push(positional.to_owned());
                index += 1;
            }
        }
    }

    let [instance, tape] = positionals.as_slice() else {
        return Err(Error::usage("run takes <instance> <tape> and -o <out.mp4>"));
    };
    let output_mp4 = output_mp4.ok_or_else(|| Error::usage("run requires -o <out.mp4>"))?;
    let gif = if gif_requested {
        Some(gif_path.unwrap_or_else(|| output_mp4.with_extension("gif")))
    } else {
        None
    };

    Ok(RunOptions {
        instance: instance.clone(),
        tape: PathBuf::from(tape),
        output_mp4,
        speed,
        gif,
        no_keybar,
        html,
        title,
        allow_real_engine,
    })
}

fn bar_height_for(terminal_height: u32) -> u32 {
    // Bold, high-legibility bottom bar (~10% of terminal height: 112px at 1080p, 144px at 1440p, 216px at 2160p).
    let raw = ((terminal_height as f64) * 0.104).round() as u32;
    let clamped = raw.max(64);
    clamped + (clamped % 2)
}

fn command_run(arguments: &[String]) -> Result<u8, Error> {
    if is_help_request(arguments) {
        print!("{USAGE}");
        return Ok(0);
    }
    let options = parse_run_options(arguments)?;
    let (directories, metadata) = load_dev_metadata(&options.instance)?;
    verify_safe_recording_instance(
        &options.instance,
        &directories,
        &metadata,
        options.allow_real_engine,
    )?;
    let expected_socket = directories.run.join(SOCKET_FILE);
    if !expected_socket.exists() {
        return Err(Error::failed(format!(
            "dev instance {:?} server is not running (missing {})",
            options.instance,
            expected_socket.display()
        )));
    }
    if !options.tape.is_file() {
        return Err(Error::failed(format!(
            "tape file not found: {}",
            options.tape.display()
        )));
    }

    let temporary_dir =
        tempfile::tempdir().map_err(|error| Error::failed(format!("create temp dir: {error}")))?;
    let raw_mp4 = temporary_dir.path().join("raw.mp4");

    // Prepend tx-record's own directory to PATH so `exec tx-record attach <instance> [view]`
    // works reliably inside VHS regardless of the user's shell PATH.
    let mut path_entries = Vec::new();
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(bin_dir) = current_exe.parent()
    {
        path_entries.push(bin_dir.to_path_buf());
    }
    if let Some(existing_path) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&existing_path));
    }
    let joined_path = std::env::join_paths(path_entries)
        .map_err(|error| Error::failed(format!("join PATH: {error}")))?;

    let mut command = Command::new("vhs");
    strip_tx_and_tmux(&mut command);
    command
        .env("PATH", joined_path)
        .arg(&options.tape)
        .arg("-o")
        .arg(&raw_mp4)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .map_err(|error| Error::failed(format!("cannot start vhs: {error}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::failed("vhs stdout was not piped"))?;
    let reader = BufReader::new(stdout);

    let mut raw_logs: Vec<(f64, String)> = Vec::new();
    let mut all_lines: Vec<String> = Vec::new();
    let mut show_instant: Option<Instant> = None;
    let mut hide_instant: Option<Instant> = None;

    for line_result in reader.lines() {
        let line =
            line_result.map_err(|error| Error::failed(format!("read vhs stdout: {error}")))?;
        let now = Instant::now();
        let trimmed = line.trim().to_owned();
        all_lines.push(trimmed.clone());
        if trimmed == "Show" {
            show_instant = Some(now);
            continue;
        }
        if let Some(started) = show_instant
            && hide_instant.is_none()
        {
            if trimmed == "Hide" {
                hide_instant = Some(now);
                continue;
            }
            raw_logs.push((now.duration_since(started).as_secs_f64(), trimmed));
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|error| Error::failed(format!("wait for vhs: {error}")))?;
    if !output.status.success() {
        let tail_start = all_lines.len().saturating_sub(25);
        let stdout_tail = all_lines[tail_start..].join("\n");
        let stderr_text = String::from_utf8_lossy(&output.stderr);
        return Err(Error::failed(format!(
            "vhs exited with {}:\n{stdout_tail}\n{stderr_text}",
            output.status
        )));
    }

    if let Some(parent) = options.output_mp4.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| Error::failed(format!("create {}: {error}", parent.display())))?;
    }

    let metadata = probe_video(&raw_mp4).map_err(Error::failed)?;
    let wall_duration = match (show_instant, hide_instant) {
        (Some(start), Some(end)) => end.duration_since(start).as_secs_f64(),
        _ => metadata.duration_seconds,
    };
    let output_duration = metadata.duration_seconds / options.speed;

    if options.no_keybar {
        copy_or_retime_mp4(&raw_mp4, &options.output_mp4, options.speed).map_err(Error::failed)?;
    } else {
        let events = parse_vhs_log(&raw_logs, wall_duration, output_duration);
        let bar_height = bar_height_for(metadata.height);
        let mut renderer =
            KeybarRenderer::new(events, metadata.width, bar_height).map_err(Error::failed)?;
        burn_keybar_mp4(
            &raw_mp4,
            &options.output_mp4,
            metadata,
            bar_height,
            options.speed,
            |timestamp| renderer.render_frame(timestamp),
        )
        .map_err(Error::failed)?;
    }

    if let Some(gif_path) = &options.gif {
        encode_gif(&options.output_mp4, gif_path, DEFAULT_GIF_WIDTH).map_err(Error::failed)?;
    }

    if let Some(html_path) = &options.html {
        let report_title = options.title.clone().unwrap_or_else(|| {
            options
                .tape
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "VHS recording".to_owned())
        });
        let report_input = ReportInput {
            title: report_title.clone(),
            subtitle: format!(
                "Isolated dev:{} recording ({:.1}s at {}x) with burned-in keystroke bar",
                options.instance, output_duration, options.speed
            ),
            before: None,
            after: None,
            compare_tape: None,
            clips: vec![ReportClip {
                label: report_title,
                mp4_path: options.output_mp4.clone(),
                gif_path: options.gif.clone(),
                tape_path: Some(options.tape.clone()),
            }],
        };
        write_html_report(html_path, &report_input).map_err(Error::failed)?;
    }

    let mp4_kb = std::fs::metadata(&options.output_mp4)
        .map(|meta| meta.len() / 1024)
        .unwrap_or(0);
    println!(
        "recorded {} ({mp4_kb} KB, {:.1}s)",
        options.output_mp4.display(),
        output_duration
    );
    if let Some(gif_path) = &options.gif {
        let gif_kb = std::fs::metadata(gif_path)
            .map(|meta| meta.len() / 1024)
            .unwrap_or(0);
        println!("gif      {} ({gif_kb} KB)", gif_path.display());
    }
    if let Some(html_path) = &options.html {
        let html_kb = std::fs::metadata(html_path)
            .map(|meta| meta.len() / 1024)
            .unwrap_or(0);
        println!("html     {} ({html_kb} KB)", html_path.display());
    }
    Ok(0)
}

fn command_report(arguments: &[String]) -> Result<u8, Error> {
    if is_help_request(arguments) {
        print!("{USAGE}");
        return Ok(0);
    }
    let mut output_html: Option<PathBuf> = None;
    let mut title = "VHS Test Recording Report".to_owned();
    let mut subtitle =
        "Self-contained full-width review report with 0.5x/1x/1.5x/2x/4x speed controls".to_owned();
    let mut before: Option<PathBuf> = None;
    let mut after: Option<PathBuf> = None;
    let mut compare_tape: Option<PathBuf> = None;
    let mut clips: Vec<ReportClip> = Vec::new();
    let mut tapes: Vec<PathBuf> = Vec::new();

    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "-o" | "--output" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("report: -o/--output needs a file path"))?;
                output_html = Some(PathBuf::from(value));
                index += 2;
            }
            "--title" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("report: --title needs text"))?;
                title = value.clone();
                index += 2;
            }
            "--subtitle" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("report: --subtitle needs text"))?;
                subtitle = value.clone();
                index += 2;
            }
            "--before" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("report: --before needs an MP4 path"))?;
                before = Some(PathBuf::from(value));
                index += 2;
            }
            "--after" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("report: --after needs an MP4 path"))?;
                after = Some(PathBuf::from(value));
                index += 2;
            }
            "--compare-tape" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("report: --compare-tape needs a tape path"))?;
                compare_tape = Some(PathBuf::from(value));
                index += 2;
            }
            "--clip" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("report: --clip needs <label>=<mp4>"))?;
                let (label, path) = value
                    .split_once('=')
                    .ok_or_else(|| Error::usage("report: --clip expects <label>=<path.mp4>"))?;
                clips.push(ReportClip {
                    label: label.to_owned(),
                    mp4_path: PathBuf::from(path),
                    gif_path: None,
                    tape_path: None,
                });
                index += 2;
            }
            "--tape" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("report: --tape needs a tape path"))?;
                tapes.push(PathBuf::from(value));
                index += 2;
            }
            other => {
                return Err(Error::usage(format!("report: unknown argument {other:?}")));
            }
        }
    }

    for (clip, tape) in clips.iter_mut().zip(tapes) {
        clip.tape_path = Some(tape);
    }

    let output_html = output_html.ok_or_else(|| Error::usage("report requires -o <out.html>"))?;
    if before.is_none() && after.is_none() && clips.is_empty() {
        return Err(Error::usage(
            "report needs --before/--after and/or at least one --clip <label>=<mp4>",
        ));
    }
    if before.is_some() != after.is_some() {
        return Err(Error::usage(
            "report requires both --before and --after together",
        ));
    }

    let bytes = write_html_report(
        &output_html,
        &ReportInput {
            title,
            subtitle,
            before,
            after,
            compare_tape,
            clips,
        },
    )
    .map_err(Error::failed)?;
    println!("wrote {} ({} KB)", output_html.display(), bytes / 1024);
    Ok(0)
}

pub fn validate_upload_asset(path: &Path, asset_name: &str) -> Result<(), String> {
    if asset_name.is_empty()
        || asset_name.contains('/')
        || asset_name.contains('\\')
        || asset_name == "."
        || asset_name == ".."
        || !asset_name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_.-".contains(character))
    {
        return Err(format!(
            "asset name {asset_name:?} must be a simple filename matching [A-Za-z0-9_.-]+"
        ));
    }
    let extension = Path::new(asset_name)
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    if !matches!(extension.as_deref(), Some("gif" | "webp" | "png")) {
        return Err(format!(
            "refusing to upload {asset_name:?}: only .gif, .webp, and .png inline PR assets are allowed"
        ));
    }
    let file_metadata =
        std::fs::metadata(path).map_err(|error| format!("stat {}: {error}", path.display()))?;
    if !file_metadata.is_file() {
        return Err(format!("not a file: {}", path.display()));
    }
    if file_metadata.len() > MAX_UPLOAD_BYTES {
        return Err(format!(
            "refusing to upload {} ({} MB > 10 MB GitHub inline limit); try recording with --speed 2",
            path.display(),
            file_metadata.len() / (1024 * 1024)
        ));
    }
    Ok(())
}

fn ensure_release_exists(repo: &str, tag: &str) -> Result<(), Error> {
    let view = Command::new("gh")
        .args(["release", "view", tag, "--repo", repo])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| Error::failed(format!("cannot run gh: {error}")))?;
    if view.success() {
        return Ok(());
    }
    let create = Command::new("gh")
        .args([
            "release",
            "create",
            tag,
            "--repo",
            repo,
            "--prerelease",
            "--title",
            "PR test recordings",
            "--notes",
            "Automated VHS test recordings stored in GitHub Release asset storage (outside git history).",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| Error::failed(format!("cannot create release {tag} on {repo}: {error}")))?;
    if !create.status.success() {
        return Err(Error::failed(format!(
            "gh release create {tag} on {repo} failed: {}",
            String::from_utf8_lossy(&create.stderr).trim()
        )));
    }
    Ok(())
}

struct SessionStopGuard {
    session_id: String,
}

impl Drop for SessionStopGuard {
    fn drop(&mut self) {
        let _ = Command::new("tx")
            .args(["stop", &self.session_id])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub fn parse_verdict(content: &str) -> Option<(bool, String)> {
    let first_line = content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let upper = first_line.to_ascii_uppercase();
    if upper == "PASS" || upper.starts_with("PASS:") || upper.starts_with("PASS ") {
        Some((true, first_line.to_owned()))
    } else if upper == "FAIL" || upper.starts_with("FAIL:") || upper.starts_with("FAIL ") {
        Some((false, first_line.to_owned()))
    } else {
        None
    }
}

fn ensure_empty_check_repo() -> Result<PathBuf, Error> {
    let repo_dir = std::env::temp_dir().join("tx-record-check-repo");
    if repo_dir.join(".git").exists() {
        return Ok(repo_dir);
    }
    std::fs::create_dir_all(&repo_dir)
        .map_err(|error| Error::failed(format!("create {}: {error}", repo_dir.display())))?;
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo_dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| Error::failed(format!("git init check repo: {error}")))?;
    if !init.status.success() {
        return Err(Error::failed(format!(
            "git init check repo failed: {}",
            String::from_utf8_lossy(&init.stderr).trim()
        )));
    }
    let commit = Command::new("git")
        .args([
            "-c",
            "user.name=tx-record",
            "-c",
            "user.email=tx-record@local",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "init",
        ])
        .current_dir(&repo_dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| Error::failed(format!("git commit check repo: {error}")))?;
    if !commit.status.success() {
        return Err(Error::failed(format!(
            "git commit check repo failed: {}",
            String::from_utf8_lossy(&commit.stderr).trim()
        )));
    }
    Ok(repo_dir)
}

fn current_tx_session_name() -> Option<String> {
    let output = Command::new("tx")
        .arg("whoami")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if name.is_empty() { None } else { Some(name) }
}

fn session_has_ended(session_id: &str) -> bool {
    let Ok(output) = Command::new("tx")
        .args(["show", session_id])
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return true;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.contains("\"state\": \"ended\"") || text.contains("\"state\":\"ended\"")
}

fn command_check(arguments: &[String]) -> Result<u8, Error> {
    if is_help_request(arguments) {
        print!("{USAGE}");
        return Ok(0);
    }

    let mut video_file: Option<PathBuf> = None;
    let mut expected_behavior = "the intended UI behavior".to_owned();
    let mut timeout_seconds = DEFAULT_CHECK_TIMEOUT_SECONDS;

    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--expect" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("check: --expect needs a description"))?;
                expected_behavior = value.clone();
                index += 2;
            }
            "--timeout" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("check: --timeout needs seconds"))?;
                timeout_seconds = value
                    .parse::<u64>()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .ok_or_else(|| Error::usage(format!("check: invalid --timeout {value:?}")))?;
                index += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(Error::usage(format!("check: unknown flag {flag:?}")));
            }
            positional => {
                if video_file.is_some() {
                    return Err(Error::usage(format!(
                        "check: unexpected extra argument {positional:?}"
                    )));
                }
                video_file = Some(PathBuf::from(positional));
                index += 1;
            }
        }
    }

    let video_file = video_file
        .ok_or_else(|| Error::usage("check takes <file.mp4> [--expect <description>]"))?;
    let canonical_video = std::fs::canonicalize(&video_file).map_err(|error| {
        Error::failed(format!("cannot access {}: {error}", video_file.display()))
    })?;
    if !canonical_video.is_file() {
        return Err(Error::failed(format!(
            "not a file: {}",
            canonical_video.display()
        )));
    }

    let check_repo = ensure_empty_check_repo()?;
    let verdict_dir =
        tempfile::tempdir().map_err(|error| Error::failed(format!("create temp dir: {error}")))?;
    let verdict_path = verdict_dir.path().join("verdict.txt");

    let unique_suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos() ^ std::process::id())
        .unwrap_or_else(|_| std::process::id())
        & 0x00ff_ffff;
    let session_name = format!("video-check-{unique_suffix:06x}");

    let prompt = format!(
        "Watch {} with read_file. Then write a single line to {} (using write_file or shell) starting with either PASS: or FAIL: followed by a brief reason. Check two things: (1) zero private info anywhere in the video (no real usernames, emails, personal file paths, live remotes, or real sessions) and (2) the recording clearly shows {} with crisp, readable text and borders. Do not use tx send.",
        canonical_video.display(),
        verdict_path.display(),
        expected_behavior,
    );

    let mut create = Command::new("tx");
    create.args([
        "create",
        &session_name,
        "--engine",
        "antigravity",
        "--model",
        "gemini-4-neon",
        "--effort",
        "2",
        "--cwd",
    ]);
    create.arg(&check_repo);
    if let Some(parent_session) = current_tx_session_name() {
        create.args(["--parent", &parent_session, "--tag", &parent_session]);
    }
    create.args(["--prompt", &prompt]);
    create.stdin(Stdio::null());

    let create_output = create
        .output()
        .map_err(|error| Error::failed(format!("cannot run tx create for video-check: {error}")))?;
    if !create_output.status.success() {
        return Err(Error::failed(format!(
            "tx create {session_name} failed: {}",
            String::from_utf8_lossy(&create_output.stderr).trim()
        )));
    }
    let session_id = String::from_utf8_lossy(&create_output.stdout)
        .trim()
        .to_owned();
    if session_id.is_empty() {
        return Err(Error::failed(format!(
            "tx create {session_name} returned an empty session id"
        )));
    }
    let _stop_guard = SessionStopGuard {
        session_id: session_id.clone(),
    };

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut last_state_check = Instant::now();
    loop {
        if let Ok(content) = std::fs::read_to_string(&verdict_path)
            && let Some((passed, line)) = parse_verdict(&content)
        {
            println!("{line}");
            return if passed {
                Ok(0)
            } else {
                Err(Error::failed("video-check reported FAIL"))
            };
        }
        if Instant::now() >= deadline {
            return Err(Error::failed(format!(
                "video-check ({session_name}) timed out after {timeout_seconds}s without writing PASS/FAIL"
            )));
        }
        if last_state_check.elapsed() >= Duration::from_secs(5) {
            last_state_check = Instant::now();
            if session_has_ended(&session_id) {
                if let Ok(content) = std::fs::read_to_string(&verdict_path)
                    && let Some((passed, line)) = parse_verdict(&content)
                {
                    println!("{line}");
                    return if passed {
                        Ok(0)
                    } else {
                        Err(Error::failed("video-check reported FAIL"))
                    };
                }
                return Err(Error::failed(format!(
                    "video-check ({session_name}) ended before writing PASS/FAIL"
                )));
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn resolve_current_github_repo() -> Result<String, Error> {
    let output = Command::new("gh")
        .args([
            "repo",
            "view",
            "--json",
            "nameWithOwner",
            "--jq",
            ".nameWithOwner",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| Error::failed(format!("cannot run gh repo view: {error}")))?;
    if !output.status.success() {
        return Err(Error::usage(
            "upload: could not infer GitHub repo from current directory; pass --repo <owner/repo>",
        ));
    }
    let repo = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if repo.is_empty() || !repo.contains('/') {
        return Err(Error::usage(
            "upload: could not infer GitHub repo from current directory; pass --repo <owner/repo>",
        ));
    }
    Ok(repo)
}

fn command_upload(arguments: &[String]) -> Result<u8, Error> {
    if is_help_request(arguments) {
        print!("{USAGE}");
        return Ok(0);
    }

    let mut file: Option<PathBuf> = None;
    let mut asset_name: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut tag = DEFAULT_UPLOAD_TAG.to_owned();

    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--name" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("upload: --name needs an asset filename"))?;
                asset_name = Some(value.clone());
                index += 2;
            }
            "--repo" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("upload: --repo needs <owner/repo>"))?;
                repo = Some(value.clone());
                index += 2;
            }
            "--tag" => {
                let value = arguments
                    .get(index + 1)
                    .ok_or_else(|| Error::usage("upload: --tag needs a release tag"))?;
                tag = value.clone();
                index += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(Error::usage(format!("upload: unknown flag {flag:?}")));
            }
            positional => {
                if file.is_some() {
                    return Err(Error::usage(format!(
                        "upload: unexpected extra argument {positional:?}"
                    )));
                }
                file = Some(PathBuf::from(positional));
                index += 1;
            }
        }
    }

    let file = file.ok_or_else(|| Error::usage("upload takes <file.gif> --name <asset-name>"))?;
    let asset_name = asset_name.ok_or_else(|| {
        Error::usage("upload requires --name <asset-name> (e.g. pr-495-after.gif)")
    })?;
    validate_upload_asset(&file, &asset_name).map_err(Error::usage)?;
    let repo = match repo {
        Some(explicit) => explicit,
        None => resolve_current_github_repo()?,
    };

    ensure_release_exists(&repo, &tag)?;

    // Copy into a temp file with the exact target asset name so `gh release upload` names it cleanly.
    let temporary_dir =
        tempfile::tempdir().map_err(|error| Error::failed(format!("create temp dir: {error}")))?;
    let staged = temporary_dir.path().join(&asset_name);
    std::fs::copy(&file, &staged)
        .map_err(|error| Error::failed(format!("stage {}: {error}", file.display())))?;

    let output = Command::new("gh")
        .args(["release", "upload", &tag, "--repo", &repo, "--clobber"])
        .arg(&staged)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| Error::failed(format!("cannot run gh release upload: {error}")))?;
    if !output.status.success() {
        return Err(Error::failed(format!(
            "gh release upload failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    println!("https://github.com/{repo}/releases/download/{tag}/{asset_name}");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_live_tx_ide_instance() {
        assert!(validate_instance_name("tx-ide").is_err());
        assert!(validate_instance_name("").is_err());
        assert!(validate_instance_name("../oops").is_err());
        assert!(validate_instance_name("vhs-demo").is_ok());
    }

    #[test]
    fn bar_height_scales_cleanly_with_even_pixels() {
        assert_eq!(bar_height_for(720), 76);
        assert_eq!(bar_height_for(1080), 112);
        assert_eq!(bar_height_for(1440), 150);
        assert_eq!(bar_height_for(2160), 226);
        assert_eq!(bar_height_for(1080) % 2, 0);
    }

    #[test]
    fn upload_validation_rejects_bad_names_and_non_images() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), b"GIF89a").unwrap();
        assert!(validate_upload_asset(temp.path(), "pr-123-after.gif").is_ok());
        assert!(validate_upload_asset(temp.path(), "pr-123-after.mp4").is_err());
        assert!(validate_upload_asset(temp.path(), "../evil.gif").is_err());
        assert!(validate_upload_asset(temp.path(), "").is_err());
    }

    #[test]
    fn parses_pass_and_fail_verdicts() {
        assert_eq!(
            parse_verdict("\nPASS: clean video\n"),
            Some((true, "PASS: clean video".to_owned()))
        );
        assert_eq!(
            parse_verdict("fail: username visible"),
            Some((false, "fail: username visible".to_owned()))
        );
        assert_eq!(parse_verdict("still checking..."), None);
        assert_eq!(parse_verdict("   \n  "), None);
    }
}
