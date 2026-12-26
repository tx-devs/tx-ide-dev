//! `tx-bench`: isolated, reproducible performance, memory, and storage benchmarks for `tx-ide`.

mod live_audit;
mod report;
mod sandbox;
mod suites;
mod ui;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

use report::{Metadata, Report, print_comparison, print_report};
use sandbox::{Sandbox, Scale};
use suites::{ALL_SUITES, RunOptions, resolve_binaries_directory, run_suite};

struct Arguments {
    scale: Scale,
    iterations: usize,
    warmup: usize,
    output: Option<PathBuf>,
    compare: Option<PathBuf>,
    compare_only: Option<(PathBuf, PathBuf)>,
    fail_regression: Option<f64>,
    binaries: Option<PathBuf>,
    bundles: Option<PathBuf>,
    live_audit: bool,
    list_suites: bool,
    tui: bool,
    suites: Vec<String>,
}

fn main() -> ExitCode {
    match execute() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("tx-bench: {message}");
            ExitCode::from(1)
        }
    }
}

fn execute() -> Result<ExitCode, String> {
    let arguments = parse_arguments(std::env::args().skip(1).collect())?;

    if arguments.list_suites {
        for suite in ALL_SUITES {
            println!("{suite}");
        }
        return Ok(ExitCode::SUCCESS);
    }

    if arguments.live_audit {
        live_audit::run_live_audit()?;
        return Ok(ExitCode::SUCCESS);
    }

    if let Some((baseline_path, candidate_path)) = arguments.compare_only {
        let baseline = Report::read_json(&baseline_path)?;
        let candidate = Report::read_json(&candidate_path)?;
        let summary = print_comparison(&baseline, &candidate, arguments.fail_regression);
        return Ok(regression_exit_code(&summary.regressions));
    }

    let binaries_directory = resolve_binaries_directory(arguments.binaries.as_deref())?;
    let binaries_directory =
        std::fs::canonicalize(&binaries_directory).unwrap_or(binaries_directory);
    let bundles_directory = resolve_bundles_directory(arguments.bundles.as_deref())?;
    let bundles_directory = std::fs::canonicalize(&bundles_directory).unwrap_or(bundles_directory);

    let tx_binary = binaries_directory.join("tx");
    if !tx_binary.is_file() {
        return Err(format!(
            "tx binary not found at {} — run `cargo build --release --workspace --bins` first or pass --binaries",
            tx_binary.display()
        ));
    }

    let selected_suites: Vec<String> = if arguments.suites.is_empty() {
        ALL_SUITES.iter().map(|suite| (*suite).to_owned()).collect()
    } else {
        arguments.suites
    };

    let run_options = RunOptions {
        iterations: arguments.iterations,
        warmup: arguments.warmup,
    };

    if arguments.tui {
        if let Some(unknown) = selected_suites
            .iter()
            .find(|suite| !ALL_SUITES.contains(&suite.as_str()))
        {
            return Err(format!(
                "unknown suite {unknown:?} (available: {})",
                ALL_SUITES.join(", ")
            ));
        }
        ui::run(ui::Options {
            scale: arguments.scale,
            run_options,
            binaries_directory,
            bundles_directory,
            suites: selected_suites,
            baseline: arguments.compare,
        })?;
        return Ok(ExitCode::SUCCESS);
    }

    eprintln!(
        "Seeding isolated sandbox (scale={}, binaries={})...",
        arguments.scale.as_str(),
        binaries_directory.display()
    );
    let sandbox = Sandbox::create(arguments.scale, &binaries_directory, &bundles_directory)?;

    let mut metrics = Vec::new();
    for suite in &selected_suites {
        eprintln!("Running suite [{suite}]...");
        let suite_metrics = run_suite(suite, &sandbox, &run_options)?;
        metrics.extend(suite_metrics);
    }

    let report = Report {
        schema_version: Report::SCHEMA_VERSION,
        metadata: collect_metadata(arguments.scale, &run_options),
        metrics,
    };

    print_report(&report);

    if let Some(output_path) = &arguments.output {
        report
            .write_json(output_path)
            .map_err(|error| format!("write {}: {error}", output_path.display()))?;
        eprintln!("Wrote JSON report to {}", output_path.display());
    }

    if let Some(baseline_path) = &arguments.compare {
        let baseline = Report::read_json(baseline_path)?;
        let summary = print_comparison(&baseline, &report, arguments.fail_regression);
        return Ok(regression_exit_code(&summary.regressions));
    }

    Ok(ExitCode::SUCCESS)
}

fn regression_exit_code(regressions: &[(String, f64)]) -> ExitCode {
    if regressions.is_empty() {
        ExitCode::SUCCESS
    } else {
        eprintln!("\n{} regression(s) exceeded threshold:", regressions.len());
        for (name, delta) in regressions {
            eprintln!("  - {name}: {delta:+.1}%");
        }
        ExitCode::from(2)
    }
}

fn resolve_bundles_directory(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }
    let cwd_plugins = PathBuf::from("plugins");
    if cwd_plugins.is_dir() {
        return Ok(cwd_plugins);
    }
    if let Some(data_dir) = std::env::var_os("TX_DATA_DIR").filter(|value| !value.is_empty()) {
        let shipped = PathBuf::from(data_dir).join("shipped");
        if shipped.is_dir() {
            return Ok(shipped);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let shipped = PathBuf::from(home).join(".local/share/tx-ide/shipped");
        if shipped.is_dir() {
            return Ok(shipped);
        }
    }
    Err("cannot locate plugins/ or $TX_DATA_DIR/shipped; pass --bundles <DIR>".into())
}

fn collect_metadata(scale: Scale, options: &RunOptions) -> Metadata {
    let git = |args: &[&str]| -> String {
        Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_else(|| "unknown".to_owned())
    };
    let timestamp_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    Metadata {
        git_commit: git(&["rev-parse", "--short", "HEAD"]),
        git_branch: git(&["branch", "--show-current"]),
        scale: scale.as_str().to_owned(),
        iterations: options.iterations,
        warmup: options.warmup,
        timestamp_unix,
        operating_system: std::env::consts::OS.to_owned(),
        architecture: std::env::consts::ARCH.to_owned(),
    }
}

fn parse_arguments(mut raw: Vec<String>) -> Result<Arguments, String> {
    // Strip the leading verb word when invoked as a `tx` plugin (`tx bench ...`).
    if raw.first().map(String::as_str) == Some("bench") {
        raw.remove(0);
    }
    let mut arguments = Arguments {
        scale: Scale::Realistic,
        iterations: 15,
        warmup: 3,
        output: None,
        compare: None,
        compare_only: None,
        fail_regression: None,
        binaries: None,
        bundles: None,
        live_audit: false,
        list_suites: false,
        tui: false,
        suites: Vec::new(),
    };

    let mut index = 0;
    while index < raw.len() {
        let token = raw[index].as_str();
        let next_value = |index: &mut usize, flag: &str| -> Result<String, String> {
            *index += 1;
            raw.get(*index)
                .cloned()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match token {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            "--scale" => {
                arguments.scale = Scale::parse(&next_value(&mut index, "--scale")?)?;
            }
            "--iterations" => {
                let value = next_value(&mut index, "--iterations")?;
                arguments.iterations = value
                    .parse()
                    .ok()
                    .filter(|count| *count > 0)
                    .ok_or_else(|| format!("invalid --iterations value {value:?}"))?;
            }
            "--warmup" => {
                let value = next_value(&mut index, "--warmup")?;
                arguments.warmup = value
                    .parse()
                    .map_err(|_| format!("invalid --warmup value {value:?}"))?;
            }
            "--output" | "-o" => {
                arguments.output = Some(PathBuf::from(next_value(&mut index, token)?));
            }
            "--compare" => {
                arguments.compare = Some(PathBuf::from(next_value(&mut index, "--compare")?));
            }
            "--compare-only" => {
                let baseline = PathBuf::from(next_value(&mut index, "--compare-only")?);
                let candidate = PathBuf::from(next_value(&mut index, "--compare-only")?);
                arguments.compare_only = Some((baseline, candidate));
            }
            "--fail-regression" => {
                let value = next_value(&mut index, "--fail-regression")?;
                arguments.fail_regression = Some(
                    value
                        .parse()
                        .ok()
                        .filter(|pct: &f64| pct.is_finite() && *pct >= 0.0)
                        .ok_or_else(|| format!("invalid --fail-regression value {value:?}"))?,
                );
            }
            "--binaries" => {
                arguments.binaries = Some(PathBuf::from(next_value(&mut index, "--binaries")?));
            }
            "--bundles" => {
                arguments.bundles = Some(PathBuf::from(next_value(&mut index, "--bundles")?));
            }
            "--live-audit" => arguments.live_audit = true,
            "--list" => arguments.list_suites = true,
            "--tui" | "ui" => arguments.tui = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag {flag:?} (use --help)"));
            }
            suite => arguments.suites.push(suite.to_owned()),
        }
        index += 1;
    }

    Ok(arguments)
}

fn print_usage() {
    println!(
        "\
tx-bench — isolated performance, memory, and storage benchmarks for tx-ide

USAGE:
  tx bench [OPTIONS] [SUITE...]
  tx bench --scale realistic --output baseline.json
  tx bench --scale realistic --compare baseline.json
  tx bench --live-audit
  tx bench ui [--scale small] [--compare baseline.json]

OPTIONS:
  --scale <small|realistic|heavy>       Fixture scale (default: realistic)
  --iterations <N>                      Measured iterations per timing (default: 15)
  --warmup <N>                          Warmup iterations (default: 3)
  -o, --output <FILE.json>              Write JSON report to FILE
  --compare <BASELINE.json>             Diff current run against BASELINE
  --compare-only <BASE.json> <NEW.json> Diff two saved JSON reports without running
  --fail-regression <PCT>               Exit 2 if any metric worsens by > PCT%
  --binaries <DIR>                      Directory with built tx & plugin binaries
  --bundles <DIR>                       Directory with plugin.yaml bundles
  --live-audit                          Read-only audit of live $TX_DATA_DIR & processes
  --list                                List available suites
  ui, --tui                             The benchmarks and the live audit as a terminal screen
  -h, --help                            Show this help

SUITES:
  cli, hooks, idle, interactive, storage, memory"
    );
}
