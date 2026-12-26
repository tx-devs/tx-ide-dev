//! Structured benchmark report, summary statistics, human-readable tables, and baseline diffs.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The kind of measurement a benchmark metric carries, used for formatting and regression checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Milliseconds,
    Bytes,
    Kilobytes,
    Count,
    Ratio,
    Percent,
}

impl Unit {
    pub fn format_value(self, value: f64) -> String {
        match self {
            Unit::Milliseconds => format!("{value:.2} ms"),
            Unit::Bytes => format_bytes(value),
            Unit::Kilobytes => format_bytes(value * 1024.0),
            Unit::Count => format!("{value:.0}"),
            Unit::Ratio => format!("{value:.2}x"),
            Unit::Percent => format!("{value:.1}%"),
        }
    }
}

/// Summary statistics over a series of repeated timing samples (in milliseconds).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Distribution {
    pub samples: usize,
    pub min: f64,
    pub median: f64,
    pub p95: f64,
    pub max: f64,
    pub mean: f64,
}

impl Distribution {
    pub fn from_samples(mut values: Vec<f64>) -> Self {
        assert!(
            !values.is_empty(),
            "distribution requires at least one sample"
        );
        values.sort_by(f64::total_cmp);
        let count = values.len();
        let sum: f64 = values.iter().sum();
        Self {
            samples: count,
            min: values[0],
            median: percentile(&values, 0.50),
            p95: percentile(&values, 0.95),
            max: values[count - 1],
            mean: sum / count as f64,
        }
    }
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.len() == 1 {
        return sorted[0];
    }
    let rank = fraction * (sorted.len() - 1) as f64;
    let lower = rank.floor() as usize;
    let upper = rank.ceil() as usize;
    if lower == upper {
        sorted[lower]
    } else {
        let weight = rank - lower as f64;
        sorted[lower] * (1.0 - weight) + sorted[upper] * weight
    }
}

/// One recorded metric in a benchmark report.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Metric {
    pub name: String,
    pub suite: String,
    pub unit: Unit,
    /// Primary comparable scalar (median for timings, exact number for bytes/counts/ratios).
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distribution: Option<Distribution>,
    /// True when higher numbers are better (e.g. `gc_orphan_reclaim_pct`); false means lower is better.
    #[serde(default)]
    pub higher_is_better: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Metric {
    pub fn timing(
        suite: impl Into<String>,
        name: impl Into<String>,
        samples_milliseconds: Vec<f64>,
        note: Option<String>,
    ) -> Self {
        let distribution = Distribution::from_samples(samples_milliseconds);
        Self {
            name: name.into(),
            suite: suite.into(),
            unit: Unit::Milliseconds,
            value: distribution.median,
            distribution: Some(distribution),
            higher_is_better: false,
            note,
        }
    }

    pub fn scalar(
        suite: impl Into<String>,
        name: impl Into<String>,
        unit: Unit,
        value: f64,
        higher_is_better: bool,
        note: Option<String>,
    ) -> Self {
        Self {
            name: name.into(),
            suite: suite.into(),
            unit,
            value,
            distribution: None,
            higher_is_better,
            note,
        }
    }
}

/// Metadata identifying the environment and build that produced a report.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Metadata {
    pub git_commit: String,
    pub git_branch: String,
    pub scale: String,
    pub iterations: usize,
    pub warmup: usize,
    pub timestamp_unix: u64,
    pub operating_system: String,
    pub architecture: String,
}

/// Complete serialized benchmark run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    pub metadata: Metadata,
    pub metrics: Vec<Metric>,
}

impl Report {
    pub const SCHEMA_VERSION: u32 = 1;

    pub fn write_json(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let content = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, format!("{content}\n"))
    }

    pub fn read_json(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        serde_json::from_str(&text)
            .map_err(|error| format!("cannot parse {}: {error}", path.display()))
    }
}

/// Prints a single report as an aligned terminal table grouped by suite.
pub fn print_report(report: &Report) {
    println!(
        "tx-bench  commit={} branch={} scale={} iterations={} ({}/{})",
        report.metadata.git_commit,
        report.metadata.git_branch,
        report.metadata.scale,
        report.metadata.iterations,
        report.metadata.operating_system,
        report.metadata.architecture,
    );
    println!();
    println!(
        "{:<36} {:>12} {:>12} {:>12}  NOTE",
        "METRIC", "VALUE/P50", "P95", "MAX"
    );
    println!("{}", "-".repeat(96));

    let mut current_suite = "";
    for metric in &report.metrics {
        if metric.suite != current_suite {
            if !current_suite.is_empty() {
                println!();
            }
            println!("[{}]", metric.suite);
            current_suite = &metric.suite;
        }
        let primary = metric.unit.format_value(metric.value);
        let (p95, max) = match &metric.distribution {
            Some(distribution) => (
                metric.unit.format_value(distribution.p95),
                metric.unit.format_value(distribution.max),
            ),
            None => ("—".to_owned(), "—".to_owned()),
        };
        let note = metric.note.as_deref().unwrap_or("");
        println!(
            "  {:<34} {:>12} {:>12} {:>12}  {}",
            metric.name, primary, p95, max, note
        );
    }
}

/// The smallest change, in percent, that a comparison calls faster or slower.
pub const NOTABLE_CHANGE_PERCENT: f64 = 5.0;

/// Outcome of comparing a candidate report against a saved baseline.
pub struct ComparisonSummary {
    pub regressions: Vec<(String, f64)>,
}

/// Prints a baseline-vs-candidate delta table and flags metrics exceeding `regression_limit_pct`.
pub fn print_comparison(
    baseline: &Report,
    candidate: &Report,
    regression_limit_pct: Option<f64>,
) -> ComparisonSummary {
    let baseline_map: BTreeMap<&str, &Metric> = baseline
        .metrics
        .iter()
        .map(|metric| (metric.name.as_str(), metric))
        .collect();

    println!();
    println!(
        "Comparison: baseline={} (scale={}) -> candidate={} (scale={})",
        baseline.metadata.git_commit,
        baseline.metadata.scale,
        candidate.metadata.git_commit,
        candidate.metadata.scale,
    );
    println!(
        "{:<36} {:>12} {:>12} {:>10}  STATUS",
        "METRIC", "BASELINE", "CANDIDATE", "DELTA"
    );
    println!("{}", "-".repeat(88));

    let mut regressions = Vec::new();
    for metric in &candidate.metrics {
        let Some(previous) = baseline_map.get(metric.name.as_str()) else {
            println!(
                "{:<36} {:>12} {:>12} {:>10}  new",
                metric.name,
                "—",
                metric.unit.format_value(metric.value),
                "—"
            );
            continue;
        };

        let delta_pct = relative_change_percent(previous.value, metric.value);
        let delta_text = match delta_pct {
            Some(percent) => format!("{percent:+.1}%"),
            None if (metric.value - previous.value).abs() < f64::EPSILON => "0.0%".to_owned(),
            None => format!("{:+.2}", metric.value - previous.value),
        };

        let is_regression = is_worse(previous.value, metric.value, metric.higher_is_better);
        let severity = match (is_regression, delta_pct, regression_limit_pct) {
            (true, Some(percent), Some(limit)) if percent.abs() > limit => {
                regressions.push((metric.name.clone(), percent));
                "REGRESSION"
            }
            (true, None, Some(_)) => {
                regressions.push((metric.name.clone(), f64::INFINITY));
                "REGRESSION"
            }
            (true, Some(percent), _) if percent.abs() >= NOTABLE_CHANGE_PERCENT => "slower/larger",
            (false, Some(percent), _) if percent.abs() >= NOTABLE_CHANGE_PERCENT => {
                "faster/smaller"
            }
            _ => "same",
        };

        println!(
            "{:<36} {:>12} {:>12} {:>10}  {}",
            metric.name,
            previous.unit.format_value(previous.value),
            metric.unit.format_value(metric.value),
            delta_text,
            severity
        );
    }

    ComparisonSummary { regressions }
}

/// How a metric moved against the same metric of a baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Better,
    Worse,
    Same,
}

/// The change of one metric against its baseline: in percent where the baseline is not zero,
/// and what the change means. A change under [`NOTABLE_CHANGE_PERCENT`] is `Same`.
#[derive(Clone, Copy, Debug)]
pub struct Delta {
    pub percent: Option<f64>,
    pub difference: f64,
    pub verdict: Verdict,
}

pub fn delta(previous: &Metric, current: &Metric) -> Delta {
    let percent = relative_change_percent(previous.value, current.value);
    let difference = current.value - previous.value;
    let notable = match percent {
        Some(percent) => percent.abs() >= NOTABLE_CHANGE_PERCENT,
        None => difference.abs() >= f64::EPSILON,
    };
    let verdict = match (
        notable,
        is_worse(previous.value, current.value, current.higher_is_better),
    ) {
        (false, _) => Verdict::Same,
        (true, true) => Verdict::Worse,
        (true, false) => Verdict::Better,
    };
    Delta {
        percent,
        difference,
        verdict,
    }
}

fn relative_change_percent(previous: f64, current: f64) -> Option<f64> {
    if previous.abs() < 1e-9 {
        return None;
    }
    Some(((current - previous) / previous) * 100.0)
}

fn is_worse(previous: f64, current: f64, higher_is_better: bool) -> bool {
    if higher_is_better {
        current < previous
    } else {
        current > previous
    }
}

pub fn format_bytes(bytes: f64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes;
    let mut index = 0;
    while value >= 1024.0 && index < UNITS.len() - 1 {
        value /= 1024.0;
        index += 1;
    }
    if index == 0 {
        format!("{value:.0} {}", UNITS[index])
    } else {
        format!("{value:.2} {}", UNITS[index])
    }
}
