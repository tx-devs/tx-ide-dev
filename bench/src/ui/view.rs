//! The drawing: a header with the two tabs, the tab's body, a footer with the keys. Every colour
//! and glyph comes from the active tx theme, so the screen wears what the rest of tx-ide wears.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};
use tx_client::theme::{MARK, Role, active, titled};

use crate::live_audit::LiveAudit;
use crate::report::{self, Delta, Metric, Unit, Verdict, format_bytes};
use crate::ui::app::{App, Mode, Position, Suite, SuiteState, Tab};
use crate::ui::runs::SavedRun;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Before a metric's name: the suite header's glyph column, and one step in.
const INDENT: usize = 5;
const MINIMUM_NAME_WIDTH: usize = 24;
/// `1023.99 MiB`, the widest value.
const VALUE_WIDTH: usize = 11;
const DELTA_WIDTH: usize = 9;
const MINIMUM_BAR_WIDTH: usize = 8;
const MAXIMUM_BAR_WIDTH: usize = 28;
const PROGRESS_WIDTH: usize = 24;
const DETAIL_HEIGHT: u16 = 3;
const PICKER_WIDTH: u16 = 78;

fn style(role: Role) -> Style {
    active().style(role)
}

fn bold(role: Role) -> Style {
    active().bold(role)
}

/// ` · `, in the theme's separator.
fn separator() -> String {
    format!(" {} ", active().glyphs.separator)
}

fn spinner(since: Instant) -> &'static str {
    SPINNER[(since.elapsed().as_millis() / 100) as usize % SPINNER.len()]
}

/// `1:07`.
fn clock(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// `text` in at most `width` cells, its cut marked by the theme's ellipsis.
fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let ellipsis = active().glyphs.ellipsis;
    let kept = width.saturating_sub(ellipsis.chars().count());
    text.chars().take(kept).chain(ellipsis.chars()).collect()
}

/// `left` at the start of `width` cells and `right` at their end.
fn justify(mut left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let used: usize = left.iter().chain(&right).map(Span::width).sum();
    left.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    left.extend(right);
    Line::from(left)
}

/// A section's title, a rule to the end of the line, and what the section adds up to.
fn section(mut title: Vec<Span<'static>>, summary: Span<'static>, width: usize) -> Line<'static> {
    let used = title.iter().map(Span::width).sum::<usize>() + summary.width() + 3;
    title.push(Span::raw(" "));
    title.push(Span::styled(
        "─".repeat(width.saturating_sub(used)),
        style(Role::Rule),
    ));
    title.push(Span::raw(" "));
    title.push(summary);
    Line::from(title)
}

/// A part of a whole: `fraction` of `width` drawn heavy, the rest a light track.
fn gauge(fraction: f64, width: usize) -> [Span<'static>; 2] {
    let filled = ((fraction.clamp(0.0, 1.0) * width as f64).round() as usize)
        .max(usize::from(fraction > 0.0));
    [
        Span::styled("━".repeat(filled), style(Role::Text)),
        Span::styled("─".repeat(width - filled), style(Role::Rule)),
    ]
}

pub fn render(app: &mut App, frame: &mut Frame) {
    let [header, rule, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    frame.render_widget(header_line(app, usize::from(header.width)), header);
    frame.render_widget(
        Line::styled("─".repeat(usize::from(rule.width)), style(Role::Rule)),
        rule,
    );
    match app.tab {
        Tab::Benchmarks => render_benchmarks(app, frame, body),
        Tab::Audit => render_audit(app, frame, body),
    }
    frame.render_widget(footer_line(app), footer);
    if let Mode::Picking { saved, cursor } = &app.mode {
        render_picker(app, saved, *cursor, frame);
    }
}

fn header_line(app: &App, width: usize) -> Line<'static> {
    let theme = active();
    let tab = |tab: Tab, label: &'static str| {
        Span::styled(
            label,
            if app.tab == tab {
                bold(Role::Accent)
            } else {
                style(Role::Muted)
            },
        )
    };
    let left = vec![
        Span::raw(" "),
        Span::styled(format!(" {MARK} "), theme.on_accent_badge()),
        Span::styled(" bench", bold(Role::Text)),
        Span::raw("   "),
        tab(Tab::Benchmarks, "1 Benchmarks"),
        Span::raw("   "),
        tab(Tab::Audit, "2 Live Audit"),
    ];
    let right = vec![
        Span::styled("scale ", style(Role::Muted)),
        Span::styled(app.scale.as_str(), bold(Role::Text)),
        Span::styled(
            format!("{}{} iterations ", separator(), app.run_options.iterations),
            style(Role::Muted),
        ),
    ];
    justify(left, right, width)
}

fn footer_line(app: &App) -> Line<'static> {
    let keys = |keys: &[(&'static str, &'static str)]| {
        let mut spans = vec![Span::raw(" ")];
        for (index, (key, action)) in keys.iter().enumerate() {
            if index > 0 {
                spans.push(Span::styled(separator(), style(Role::Rule)));
            }
            spans.push(Span::styled(*key, bold(Role::Text)));
            spans.push(Span::styled(format!(" {action}"), style(Role::Muted)));
        }
        Line::from(spans)
    };
    match (&app.mode, &app.status, app.tab) {
        (Mode::Naming(name), ..) => Line::from(vec![
            Span::styled(
                format!(" save as {} ", active().glyphs.prompt),
                style(Role::Muted),
            ),
            Span::styled(name.clone(), bold(Role::Text)),
            Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED)),
            Span::raw("   "),
            Span::styled("Enter", bold(Role::Text)),
            Span::styled(" save", style(Role::Muted)),
            Span::styled(separator(), style(Role::Rule)),
            Span::styled("Esc", bold(Role::Text)),
            Span::styled(" cancel", style(Role::Muted)),
        ]),
        (Mode::Picking { .. }, ..) => keys(&[
            ("j/k", "move"),
            ("Enter", "compare against it"),
            ("Esc", "cancel"),
        ]),
        (Mode::Normal, Some(status), _) => Line::styled(format!(" {status}"), style(Role::Text)),
        (Mode::Normal, None, Tab::Benchmarks) => keys(&[
            ("r", "run all"),
            ("R", "run suite"),
            ("S", "scale"),
            ("s", "save"),
            ("b", "baseline"),
            ("j/k", "inspect"),
            ("Tab", "audit"),
            ("q", "quit"),
        ]),
        (Mode::Normal, None, Tab::Audit) => {
            keys(&[("r", "refresh"), ("Tab", "benchmarks"), ("q", "quit")])
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Benchmarks
// ---------------------------------------------------------------------------------------------

/// How the table shares the width: the names, the bar (none on a narrow screen), and the delta
/// column a baseline adds.
struct Columns {
    name: usize,
    bar: usize,
    delta: bool,
}

impl Columns {
    fn of(app: &App, width: usize) -> Self {
        let name = app
            .suites
            .iter()
            .flat_map(|suite| {
                suite
                    .metrics
                    .iter()
                    .map(|metric| short_name(suite, metric).len())
            })
            .max()
            .unwrap_or(0)
            .max(MINIMUM_NAME_WIDTH);
        let delta = app.baseline.is_some();
        let fixed =
            INDENT + name + 3 * (VALUE_WIDTH + 1) + if delta { DELTA_WIDTH + 2 } else { 0 } + 1;
        let bar = width.saturating_sub(fixed + 2).min(MAXIMUM_BAR_WIDTH);
        Self {
            name,
            bar: if bar < MINIMUM_BAR_WIDTH { 0 } else { bar },
            delta,
        }
    }
}

/// A metric's name without its suite: the suite is the header it sits under.
fn short_name<'a>(suite: &Suite, metric: &'a Metric) -> &'a str {
    metric
        .name
        .strip_prefix(suite.name.as_str())
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(&metric.name)
}

fn describe(suite: &str) -> &'static str {
    match suite {
        "cli" => "latency of the tx commands",
        "hooks" => "the engine hook pipeline",
        "idle" => "what tx-ide costs every second while nothing happens",
        "interactive" => "smoothness of the picker and the transcript mirror",
        "storage" => "disk footprint and what gc reclaims",
        "memory" => "resident memory and leaked processes",
        _ => "",
    }
}

fn render_benchmarks(app: &mut App, frame: &mut Frame, area: Rect) {
    let [progress, _, heading, table, rule, detail] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(DETAIL_HEIGHT),
    ])
    .areas(area);
    let width = usize::from(area.width);
    let columns = Columns::of(app, width);

    frame.render_widget(progress_line(app, width), progress);
    frame.render_widget(heading_line(&columns), heading);

    let rows = table_rows(app, &columns, width);
    let height = usize::from(table.height);
    let selected = rows
        .iter()
        .position(|(position, _)| *position == Some(app.selected))
        .expect("the selection is a row");
    // A selected first metric keeps its suite's header on screen.
    let top = selected.saturating_sub(usize::from(app.selected.metric == Some(0)));
    if top < app.scroll {
        app.scroll = top;
    } else if selected >= app.scroll + height {
        app.scroll = selected + 1 - height;
    }
    app.scroll = app.scroll.min(rows.len().saturating_sub(height));
    let lines: Vec<Line> = rows
        .into_iter()
        .skip(app.scroll)
        .take(height)
        .map(|(_, line)| line)
        .collect();
    frame.render_widget(Paragraph::new(lines), table);
    if (app.scroll..app.scroll + height).contains(&selected) {
        frame.buffer_mut().set_style(
            Rect {
                y: table.y + (selected - app.scroll) as u16,
                height: 1,
                ..table
            },
            active().selection_style(),
        );
    }

    frame.render_widget(Line::styled("─".repeat(width), style(Role::Rule)), rule);
    frame.render_widget(
        Paragraph::new(detail_lines(app)).wrap(Wrap { trim: false }),
        detail,
    );
}

/// What is happening, or what the metrics on screen are; at the end of the line, the baseline
/// and how the metrics stand against it.
fn progress_line(app: &App, width: usize) -> Line<'static> {
    let measured: usize = app.suites.iter().map(|suite| suite.metrics.len()).sum();
    let left = match (&app.run, &app.failure, &app.metadata) {
        (Some(run), ..) => {
            let stage = match app
                .suites
                .iter()
                .find(|suite| matches!(suite.state, SuiteState::Running(_)))
            {
                Some(suite) => format!("running {}", suite.name),
                None if run.finished == 0 => "seeding the sandbox".to_owned(),
                None => "removing the sandbox".to_owned(),
            };
            let mut spans = vec![
                Span::styled(format!(" {} ", spinner(run.started)), style(Role::Working)),
                Span::styled(format!("{stage}  "), bold(Role::Text)),
            ];
            spans.extend(gauge(
                run.finished as f64 / run.total as f64,
                PROGRESS_WIDTH,
            ));
            spans.push(Span::styled(
                format!(
                    "  {}/{} suites{}{}",
                    run.finished,
                    run.total,
                    separator(),
                    clock(run.started.elapsed())
                ),
                style(Role::Muted),
            ));
            spans
        }
        (None, Some(failure), _) => vec![Span::styled(
            format!(" {} {failure}", active().glyphs.failed),
            style(Role::Failed),
        )],
        (None, None, Some(metadata)) => vec![Span::styled(
            format!(
                " {measured} metrics{separator}scale {}{separator}{} {}{separator}took {}",
                metadata.scale,
                metadata.git_commit,
                metadata.git_branch,
                clock(app.last_duration.unwrap_or_default()),
                separator = separator(),
            ),
            style(Role::Muted),
        )],
        (None, None, None) => vec![
            Span::styled(" no results yet", style(Role::Muted)),
            Span::styled(separator(), style(Role::Rule)),
            Span::styled("r", bold(Role::Text)),
            Span::styled(
                format!(" runs every suite at scale {}", app.scale.as_str()),
                style(Role::Muted),
            ),
        ],
    };
    justify(left, baseline_summary(app), width)
}

fn baseline_summary(app: &App) -> Vec<Span<'static>> {
    let Some(baseline) = &app.baseline else {
        return vec![Span::styled("no baseline ", style(Role::Muted))];
    };
    let mut spans = vec![
        Span::styled("vs ", style(Role::Muted)),
        Span::styled(baseline.name.clone(), bold(Role::Text)),
    ];
    let verdicts: Vec<Verdict> = app
        .suites
        .iter()
        .flat_map(|suite| &suite.metrics)
        .filter_map(|metric| {
            Some(report::delta(app.baseline_metric(&metric.name)?, metric).verdict)
        })
        .collect();
    for (verdict, word, role) in [
        (Verdict::Better, "better", Role::Working),
        (Verdict::Worse, "worse", Role::Failed),
        (Verdict::Same, "same", Role::Muted),
    ] {
        let count = verdicts.iter().filter(|found| **found == verdict).count();
        if count > 0 {
            spans.push(Span::styled(separator(), style(Role::Rule)));
            spans.push(Span::styled(format!("{count} {word}"), style(role)));
        }
    }
    let scale = &baseline.report.metadata.scale;
    if app
        .metadata
        .as_ref()
        .is_some_and(|metadata| metadata.scale != *scale)
    {
        spans.push(Span::styled(separator(), style(Role::Rule)));
        spans.push(Span::styled(format!("scale {scale}"), style(Role::Signal)));
    }
    spans.push(Span::raw(" "));
    spans
}

fn heading_line(columns: &Columns) -> Line<'static> {
    let mut text = format!(
        "{:INDENT$}{:<name$} {:>VALUE_WIDTH$} {:>VALUE_WIDTH$} {:>VALUE_WIDTH$}",
        "",
        "METRIC",
        "VALUE/P50",
        "P95",
        "MAX",
        name = columns.name,
    );
    if columns.bar > 0 {
        text.push_str(&" ".repeat(columns.bar + 2));
    }
    if columns.delta {
        text.push_str(&format!("  {:>DELTA_WIDTH$}", "Δ BASE"));
    }
    Line::styled(text, style(Role::Muted))
}

/// The table, top to bottom: each suite's header, then its metrics, or why it has none. A row
/// that can be selected carries its position.
fn table_rows(
    app: &App,
    columns: &Columns,
    width: usize,
) -> Vec<(Option<Position>, Line<'static>)> {
    let mut rows = Vec::new();
    for (index, suite) in app.suites.iter().enumerate() {
        rows.push((
            Some(Position {
                suite: index,
                metric: None,
            }),
            suite_line(suite, width),
        ));
        if let SuiteState::Failed(message) = &suite.state {
            rows.push((
                None,
                Line::styled(
                    format!(
                        "{:INDENT$}{}",
                        "",
                        truncate(message, width.saturating_sub(INDENT + 1))
                    ),
                    style(Role::Failed),
                ),
            ));
        }
        for (metric_index, metric) in suite.metrics.iter().enumerate() {
            rows.push((
                Some(Position {
                    suite: index,
                    metric: Some(metric_index),
                }),
                metric_line(app, suite, metric, columns),
            ));
        }
    }
    rows
}

fn suite_line(suite: &Suite, width: usize) -> Line<'static> {
    let glyphs = active().glyphs;
    let (glyph, glyph_style) = match &suite.state {
        SuiteState::Running(since) => (spinner(*since), style(Role::Working)),
        SuiteState::Queued => (glyphs.starting, style(Role::Muted)),
        SuiteState::Failed(_) => (glyphs.failed, style(Role::Failed)),
        SuiteState::Idle | SuiteState::Done(_) => (" ", Style::new()),
    };
    let summary = match &suite.state {
        SuiteState::Idle => "not run".to_owned(),
        SuiteState::Queued => "queued".to_owned(),
        SuiteState::Running(since) => format!("running {}", clock(since.elapsed())),
        SuiteState::Done(elapsed) => format!(
            "{} metrics{}{:.1}s",
            suite.metrics.len(),
            separator(),
            elapsed.as_secs_f64()
        ),
        SuiteState::Failed(_) => "failed".to_owned(),
    };
    section(
        vec![
            Span::raw(" "),
            Span::styled(glyph, glyph_style),
            Span::raw(" "),
            Span::styled(suite.name.clone(), bold(Role::Text)),
        ],
        Span::styled(summary, style(Role::Muted)),
        width,
    )
}

fn metric_line(app: &App, suite: &Suite, metric: &Metric, columns: &Columns) -> Line<'static> {
    let empty = active().glyphs.empty;
    let (p95, max) = match &metric.distribution {
        Some(distribution) => (
            metric.unit.format_value(distribution.p95),
            metric.unit.format_value(distribution.max),
        ),
        None => (empty.to_owned(), empty.to_owned()),
    };
    let baseline = app.baseline_metric(&metric.name);
    let mut spans = vec![
        Span::styled(
            format!(
                "{:INDENT$}{:<name$}",
                "",
                short_name(suite, metric),
                name = columns.name
            ),
            style(Role::Text),
        ),
        Span::styled(
            format!(" {:>VALUE_WIDTH$}", metric.unit.format_value(metric.value)),
            bold(Role::Text),
        ),
        Span::styled(
            format!(" {p95:>VALUE_WIDTH$} {max:>VALUE_WIDTH$}"),
            style(Role::Muted),
        ),
    ];
    if columns.bar > 0 {
        spans.push(Span::raw("  "));
        spans.extend(bar(
            metric.value,
            reach(metric),
            baseline.map(|previous| previous.value),
            full_scale(app, suite, metric.unit),
            columns.bar,
        ));
    }
    if columns.delta {
        let (text, role) = match baseline {
            Some(previous) => {
                let delta = report::delta(previous, metric);
                (delta_text(&delta), verdict_role(delta.verdict))
            }
            None => ("new".to_owned(), Role::Muted),
        };
        spans.push(Span::styled(format!("  {text:>DELTA_WIDTH$}"), style(role)));
    }
    Line::from(spans)
}

/// How far a metric's samples go: the slowest one, or the value where there is one number.
fn reach(metric: &Metric) -> f64 {
    metric
        .distribution
        .as_ref()
        .map_or(metric.value, |distribution| distribution.max)
}

/// What a full bar stands for among the metrics of `unit` in `suite`: a hundred for a
/// percentage, else the largest reach and the largest baseline value, so every bar and every
/// baseline mark of the group fits. Zero, which draws no bar, for a metric with nothing to be
/// measured against: alone in its unit and without a baseline, its bar would always be full.
fn full_scale(app: &App, suite: &Suite, unit: Unit) -> f64 {
    let amounts: Vec<f64> = suite
        .metrics
        .iter()
        .filter(|metric| metric.unit == unit)
        .flat_map(|metric| {
            [
                Some(reach(metric)),
                app.baseline_metric(&metric.name)
                    .map(|previous| previous.value),
            ]
        })
        .flatten()
        .collect();
    let largest = amounts.iter().copied().fold(0.0, f64::max);
    match unit {
        Unit::Percent => largest.max(100.0),
        _ if amounts.len() < 2 => 0.0,
        _ => largest,
    }
}

/// A metric in `width` cells where `full` fills them all: heavy up to `value`, light on to
/// `reach` (the spread of the samples), and a mark where the baseline's value lies.
fn bar(
    value: f64,
    reach: f64,
    baseline: Option<f64>,
    full: f64,
    width: usize,
) -> Vec<Span<'static>> {
    let cells = |amount: f64| {
        if full > 0.0 {
            (((amount / full) * width as f64).round() as usize)
                .max(usize::from(amount > 0.0))
                .min(width)
        } else {
            0
        }
    };
    let filled = cells(value);
    let reached = cells(reach);
    let mark = baseline.map(|amount| cells(amount).saturating_sub(1));
    (0..width)
        .map(|cell| {
            if Some(cell) == mark {
                Span::styled("┃", bold(Role::Info))
            } else if cell < filled {
                Span::styled("━", style(Role::Text))
            } else if cell < reached {
                Span::styled("─", style(Role::Muted))
            } else {
                Span::raw(" ")
            }
        })
        .collect()
}

/// `-12.4%`, or the plain difference where the baseline is zero and a percentage has no meaning.
fn delta_text(delta: &Delta) -> String {
    match delta.percent {
        Some(percent) if percent.abs() >= 0.05 => format!("{percent:+.1}%"),
        Some(_) => "0.0%".to_owned(),
        None if delta.verdict == Verdict::Same => "0.0%".to_owned(),
        None => format!("{:+.2}", delta.difference),
    }
}

fn verdict_role(verdict: Verdict) -> Role {
    match verdict {
        Verdict::Better => Role::Working,
        Verdict::Worse => Role::Failed,
        Verdict::Same => Role::Muted,
    }
}

/// The selected row in full: a suite's state and error, or a metric's note, its distribution
/// and its baseline.
fn detail_lines(app: &App) -> Vec<Line<'static>> {
    let suite = &app.suites[app.selected.suite];
    let Some(index) = app.selected.metric else {
        let state = match &suite.state {
            SuiteState::Idle => Line::styled(" not run", style(Role::Muted)),
            SuiteState::Queued => Line::styled(" queued", style(Role::Muted)),
            SuiteState::Running(_) => Line::styled(" running", style(Role::Working)),
            SuiteState::Done(elapsed) => Line::styled(
                format!(
                    " {} metrics in {:.1}s",
                    suite.metrics.len(),
                    elapsed.as_secs_f64()
                ),
                style(Role::Muted),
            ),
            SuiteState::Failed(message) => Line::styled(format!(" {message}"), style(Role::Failed)),
        };
        return vec![
            Line::from(vec![
                Span::styled(format!(" {}", suite.name), bold(Role::Text)),
                Span::styled(format!("  {}", describe(&suite.name)), style(Role::Muted)),
            ]),
            state,
        ];
    };
    let metric = &suite.metrics[index];
    let unit = metric.unit;
    let pair = |label: &'static str, value: f64| {
        [
            Span::styled(format!(" {label} "), style(Role::Muted)),
            Span::styled(format!("{} ", unit.format_value(value)), style(Role::Text)),
        ]
    };
    let mut title = vec![Span::styled(format!(" {}", metric.name), bold(Role::Text))];
    if let Some(note) = &metric.note {
        title.push(Span::styled(format!("  {note}"), style(Role::Muted)));
    }
    let direction = if metric.higher_is_better {
        "higher is better"
    } else {
        "lower is better"
    };
    let numbers = match &metric.distribution {
        Some(distribution) => {
            let mut spans = Vec::new();
            for (label, value) in [
                ("min", distribution.min),
                ("p50", distribution.median),
                ("mean", distribution.mean),
                ("p95", distribution.p95),
                ("max", distribution.max),
            ] {
                spans.extend(pair(label, value));
            }
            spans.push(Span::styled(
                format!(
                    "{} {} samples",
                    active().glyphs.separator,
                    distribution.samples
                ),
                style(Role::Muted),
            ));
            spans
        }
        None => {
            let mut spans = pair("value", metric.value).to_vec();
            spans.push(Span::styled(
                format!("{} {direction}", active().glyphs.separator),
                style(Role::Muted),
            ));
            spans
        }
    };
    vec![
        Line::from(title),
        Line::from(numbers),
        baseline_line(app, metric),
    ]
}

fn baseline_line(app: &App, metric: &Metric) -> Line<'static> {
    let Some(baseline) = &app.baseline else {
        return Line::styled(" no baseline", style(Role::Muted));
    };
    let Some(previous) = app.baseline_metric(&metric.name) else {
        return Line::styled(
            format!(" not measured in {}", baseline.name),
            style(Role::Muted),
        );
    };
    let delta = report::delta(previous, metric);
    let rose = delta.difference > 0.0;
    let word = match (delta.verdict, metric.unit, rose) {
        (Verdict::Same, ..) => "same",
        (_, Unit::Milliseconds, true) => "slower",
        (_, Unit::Milliseconds, false) => "faster",
        (_, _, true) => "larger",
        (_, _, false) => "smaller",
    };
    Line::from(vec![
        Span::styled(format!(" {} ", baseline.name), style(Role::Muted)),
        Span::styled(
            previous.unit.format_value(previous.value),
            style(Role::Text),
        ),
        Span::styled(
            format!(" {} ", active().glyphs.arrow_right),
            style(Role::Muted),
        ),
        Span::styled(metric.unit.format_value(metric.value), style(Role::Text)),
        Span::styled(
            format!("  {} {word}", delta_text(&delta)),
            style(verdict_role(delta.verdict)),
        ),
    ])
}

/// `b`: the saved runs over the table, newest first under "no baseline".
fn render_picker(app: &App, saved: &[SavedRun], cursor: usize, frame: &mut Frame) {
    let area = frame.area();
    let width = area.width.saturating_sub(4).min(PICKER_WIDTH);
    let height = (saved.len() as u16 + 3).min(area.height.saturating_sub(4));
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(style(Role::RuleActive))
        .title(titled("baseline"));
    let inner = block.inner(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    // Beside the name: the scale, the commit, the metric count and the age.
    let name_width = usize::from(inner.width).saturating_sub(1 + 10 + 9 + 12 + 5 + 1);
    let mut lines = vec![Line::styled(" no baseline", style(Role::Muted))];
    for run in saved {
        let metadata = &run.report.metadata;
        let in_use = app
            .baseline
            .as_ref()
            .is_some_and(|baseline| baseline.name == run.name);
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {:<name_width$}", truncate(&run.name, name_width)),
                if in_use {
                    bold(Role::Accent)
                } else {
                    style(Role::Text)
                },
            ),
            Span::styled(
                format!(
                    " {:<9} {:<8} {:>3} metrics {:>4}",
                    metadata.scale,
                    truncate(&metadata.git_commit, 8),
                    run.report.metrics.len(),
                    age(now.saturating_sub(metadata.timestamp_unix)),
                ),
                style(Role::Muted),
            ),
        ]));
    }
    let height = usize::from(inner.height);
    let first = (cursor + 1).saturating_sub(height);
    let visible: Vec<Line> = lines.into_iter().skip(first).take(height).collect();
    frame.render_widget(Paragraph::new(visible), inner);
    frame.buffer_mut().set_style(
        Rect {
            y: inner.y + (cursor - first) as u16,
            height: 1,
            ..inner
        },
        active().selection_style(),
    );
}

/// `now`, `12m`, `3h`, `5d`.
fn age(seconds: u64) -> String {
    match seconds {
        0..60 => "now".to_owned(),
        60..3_600 => format!("{}m", seconds / 60),
        3_600..86_400 => format!("{}h", seconds / 3_600),
        _ => format!("{}d", seconds / 86_400),
    }
}

// ---------------------------------------------------------------------------------------------
// Live audit
// ---------------------------------------------------------------------------------------------

const AUDIT_LABEL_WIDTH: usize = 12;
const AUDIT_GAUGE_WIDTH: usize = 48;

fn render_audit(app: &App, frame: &mut Frame, area: Rect) {
    let width = usize::from(area.width);
    let mut lines = vec![audit_state_line(app, width), Line::default()];
    match &app.audit {
        Some(Ok(audit)) => lines.extend(audit_lines(audit, width)),
        Some(Err(message)) => lines.push(Line::styled(
            format!(" {} {message}", active().glyphs.failed),
            style(Role::Failed),
        )),
        None => {}
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// The directory the audit read, and at the end of the line whether it is reading now.
fn audit_state_line(app: &App, width: usize) -> Line<'static> {
    let left = match &app.audit {
        Some(Ok(audit)) => vec![
            Span::styled(" data directory ", style(Role::Muted)),
            Span::styled(
                audit.data_directory.display().to_string(),
                style(Role::Text),
            ),
        ],
        _ => vec![Span::styled(
            " read-only audit of the live data directory and the tx processes",
            style(Role::Muted),
        )],
    };
    let right = match &app.audit_loading {
        Some((since, _)) => vec![
            Span::styled(format!("{} ", spinner(*since)), style(Role::Working)),
            Span::styled(
                format!("auditing {} ", clock(since.elapsed())),
                style(Role::Muted),
            ),
        ],
        None => Vec::new(),
    };
    justify(left, right, width)
}

fn audit_lines(audit: &LiveAudit, width: usize) -> Vec<Line<'static>> {
    let title = |text: &'static str| vec![Span::styled(format!(" {text}"), bold(Role::Text))];
    let gauge_width = width
        .saturating_sub(3 + AUDIT_LABEL_WIDTH + 1 + VALUE_WIDTH + 2 + 2 + 6 + 1)
        .min(AUDIT_GAUGE_WIDTH);
    // One part of a whole: its label, its amount, its share as a gauge and in percent.
    let share = |label: &str, amount: String, part: u64, whole: u64| {
        let fraction = if whole == 0 {
            0.0
        } else {
            part as f64 / whole as f64
        };
        let mut spans = vec![
            Span::styled(format!("   {label:<AUDIT_LABEL_WIDTH$}"), style(Role::Text)),
            Span::styled(format!(" {amount:>VALUE_WIDTH$}  "), bold(Role::Text)),
        ];
        spans.extend(gauge(fraction, gauge_width));
        spans.push(Span::styled(
            format!("  {:>5.1}%", fraction * 100.0),
            style(Role::Muted),
        ));
        Line::from(spans)
    };

    let stored: u64 = audit.storage.iter().map(|(_, bytes)| bytes).sum();
    let mut lines = vec![section(
        title("Storage"),
        Span::styled(format_bytes(stored as f64), style(Role::Muted)),
        width,
    )];
    for (label, bytes) in audit.storage {
        lines.push(share(label, format_bytes(bytes as f64), bytes, stored));
    }

    let agents = (audit.live_agents + audit.ended_agents) as u64;
    lines.push(Line::default());
    lines.push(section(
        title("Agents"),
        Span::styled(format!("{agents} records"), style(Role::Muted)),
        width,
    ));
    for (label, count) in [("live", audit.live_agents), ("ended", audit.ended_agents)] {
        lines.push(share(label, count.to_string(), count as u64, agents));
    }

    lines.push(Line::default());
    lines.push(section(
        title("Processes"),
        Span::styled("resident memory", style(Role::Muted)),
        width,
    ));
    // Orphans are a leak: they wear the signal colour when there are any.
    for (label, count, rss_kilobytes, role) in [
        (
            "orphaned nvim --embed",
            audit.orphan_nvim_count,
            audit.orphan_nvim_rss_kilobytes,
            if audit.orphan_nvim_count > 0 {
                Role::Signal
            } else {
                Role::Text
            },
        ),
        (
            "resident TUI plugins",
            audit.resident_tui_count,
            audit.resident_tui_rss_kilobytes,
            Role::Text,
        ),
    ] {
        lines.push(Line::from(vec![
            Span::styled(format!("   {label:<24}"), style(Role::Text)),
            Span::styled(format!(" {count:>4}"), bold(role)),
            Span::styled(
                format!(
                    "  {:>VALUE_WIDTH$}",
                    format_bytes(rss_kilobytes as f64 * 1024.0)
                ),
                style(Role::Muted),
            ),
        ]));
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};

    use super::*;
    use crate::report::{Metadata, Report};
    use crate::sandbox::Scale;
    use crate::suites::{ALL_SUITES, RunOptions};
    use crate::ui::app::{Options, Run};

    fn app() -> App {
        App::new(Options {
            scale: Scale::Small,
            run_options: RunOptions {
                iterations: 15,
                warmup: 3,
            },
            binaries_directory: PathBuf::new(),
            bundles_directory: PathBuf::new(),
            suites: ALL_SUITES.iter().map(|suite| (*suite).to_owned()).collect(),
            baseline: None,
        })
        .unwrap()
    }

    fn metadata() -> Metadata {
        Metadata {
            git_commit: "5899883".to_owned(),
            git_branch: "main".to_owned(),
            scale: "small".to_owned(),
            iterations: 15,
            warmup: 3,
            timestamp_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            operating_system: "macos".to_owned(),
            architecture: "aarch64".to_owned(),
        }
    }

    fn cli_metrics(tx_ls: Vec<f64>) -> Vec<Metric> {
        vec![
            Metric::timing(
                "cli",
                "cli.tx_ls",
                tx_ls,
                Some("ls over every agent".into()),
            ),
            Metric::timing("cli", "cli.tx_whoami", vec![4.0, 5.0, 9.0], None),
            Metric::scalar("cli", "cli.plugin_spawns", Unit::Count, 0.0, false, None),
        ]
    }

    /// One frame at 110 × 30, as plain text with trailing blanks trimmed.
    fn frame(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
        terminal.draw(|frame| render(app, frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let text = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n");
        println!("{text}\n");
        text
    }

    fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::from(code));
    }

    #[test]
    fn the_benchmarks_tab_shows_a_run_in_progress() {
        let mut app = app();
        assert!(frame(&mut app).contains("no results yet"));

        let (_sender, receiver) = mpsc::channel();
        app.metadata = Some(metadata());
        app.run = Some(Run {
            started: Instant::now(),
            total: 6,
            finished: 1,
            receiver,
        });
        app.suites[0].metrics = cli_metrics(vec![10.0, 12.0, 20.0]);
        app.suites[0].state = SuiteState::Done(Duration::from_millis(3_210));
        app.suites[1].state = SuiteState::Running(Instant::now());
        for suite in &mut app.suites[2..] {
            suite.state = SuiteState::Queued;
        }
        press(&mut app, KeyCode::Char('j'));
        let text = frame(&mut app);
        assert!(text.contains("running hooks"), "{text}");
        assert!(text.contains("1/6 suites"), "{text}");
        assert!(text.contains("3 metrics · 3.2s"), "{text}");
        assert!(text.contains("tx_ls"), "{text}");
        assert!(text.contains("queued"), "{text}");
        // The selected metric in full: its note and its distribution.
        assert!(text.contains("cli.tx_ls  ls over every agent"), "{text}");
        assert!(text.contains("min 10.00 ms"), "{text}");
        assert!(text.contains("3 samples"), "{text}");

        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.status.as_deref(), Some("a run is in progress"));
    }

    #[test]
    fn a_baseline_adds_the_delta_of_every_metric() {
        let mut app = app();
        app.metadata = Some(metadata());
        app.suites[0].metrics = cli_metrics(vec![10.0, 12.0, 20.0]);
        app.suites[0].state = SuiteState::Done(Duration::from_millis(3_210));
        app.suites[1].state = SuiteState::Failed("hooks.claude_stop: exited with 1".to_owned());
        let mut baseline = cli_metrics(vec![14.0, 16.0, 30.0]);
        baseline.remove(1);
        app.baseline = Some(SavedRun {
            name: "before".to_owned(),
            report: Report {
                schema_version: Report::SCHEMA_VERSION,
                metadata: Metadata {
                    scale: "realistic".to_owned(),
                    ..metadata()
                },
                metrics: baseline,
            },
        });
        press(&mut app, KeyCode::Char('j'));
        let text = frame(&mut app);
        assert!(text.contains("Δ BASE"), "{text}");
        assert!(text.contains("-25.0%"), "{text}");
        assert!(text.contains("new"), "{text}");
        assert!(
            text.contains("vs before · 1 better · 1 same · scale realistic"),
            "{text}"
        );
        assert!(
            text.contains("before 16.00 ms → 12.00 ms  -25.0% faster"),
            "{text}"
        );
        assert!(text.contains("hooks.claude_stop: exited with 1"), "{text}");

        // The picker: no baseline, then the saved runs.
        app.mode = Mode::Picking {
            saved: vec![SavedRun {
                name: "before".to_owned(),
                report: app.baseline.as_ref().unwrap().report.clone(),
            }],
            cursor: 1,
        };
        let text = frame(&mut app);
        assert!(text.contains("╭ baseline"), "{text}");
        assert!(text.contains("no baseline"), "{text}");
        assert!(
            text.contains("realistic 5899883    2 metrics  now"),
            "{text}"
        );
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        assert!(app.baseline.is_none());
        assert!(!frame(&mut app).contains("Δ BASE"));
    }

    #[test]
    fn the_audit_tab_shows_storage_agents_and_processes() {
        let mut app = app();
        app.tab = Tab::Audit;
        app.audit = Some(Ok(LiveAudit {
            data_directory: PathBuf::from("/home/operator/.local/share/tx-ide"),
            storage: [
                ("worktrees/", 3 << 30),
                ("agents/", 1 << 29),
                ("shipped/", 1 << 28),
                ("plugins/", 1 << 28),
                ("log.jsonl", 0),
            ],
            live_agents: 5,
            ended_agents: 95,
            orphan_nvim_count: 2,
            orphan_nvim_rss_kilobytes: 204_800,
            resident_tui_count: 4,
            resident_tui_rss_kilobytes: 81_920,
        }));
        let text = frame(&mut app);
        assert!(
            text.contains("data directory /home/operator/.local/share/tx-ide"),
            "{text}"
        );
        assert!(text.contains("4.00 GiB"), "{text}");
        assert!(text.contains("worktrees/      3.00 GiB"), "{text}");
        assert!(text.contains("75.0%"), "{text}");
        assert!(text.contains("100 records"), "{text}");
        assert!(text.contains("95.0%"), "{text}");
        assert!(
            text.contains("orphaned nvim --embed       2   200.00 MiB"),
            "{text}"
        );
        assert!(
            text.contains("resident TUI plugins        4    80.00 MiB"),
            "{text}"
        );
        assert!(text.contains("r refresh"), "{text}");
    }
}
