//! The screen's state: what the suites measured, the run in progress, the baseline, the audit,
//! and what each key does. Workers only send; everything here changes on the screen's thread.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::live_audit::{self, LiveAudit};
use crate::report::{Metadata, Metric, Report};
use crate::sandbox::{Sandbox, Scale};
use crate::suites::{RunOptions, run_suite};
use crate::ui::runs::{self, SavedRun};

/// What `tx bench ui` was started with: the flags the plain run takes.
pub struct Options {
    pub scale: Scale,
    pub run_options: RunOptions,
    pub binaries_directory: PathBuf,
    pub bundles_directory: PathBuf,
    pub suites: Vec<String>,
    /// `--compare`: a report to start with as the baseline.
    pub baseline: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Benchmarks,
    Audit,
}

pub enum SuiteState {
    /// Not measured: never run, or its run did not get to it.
    Idle,
    Queued,
    Running(Instant),
    Done(Duration),
    Failed(String),
}

pub struct Suite {
    pub name: String,
    pub state: SuiteState,
    pub metrics: Vec<Metric>,
}

/// The selected row: a suite's header, or one of its metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub suite: usize,
    pub metric: Option<usize>,
}

/// A run in progress. It is over when its worker hangs up.
pub struct Run {
    pub started: Instant,
    pub total: usize,
    pub finished: usize,
    pub receiver: Receiver<Progress>,
}

/// What a run's worker reports.
pub enum Progress {
    Started(String),
    Finished(String, Result<Vec<Metric>, String>, Duration),
    SandboxFailed(String),
}

pub enum Mode {
    Normal,
    /// `s`: typing the name the run is saved under.
    Naming(String),
    /// `b`: choosing the baseline. Row 0 is no baseline, the saved runs follow.
    Picking {
        saved: Vec<SavedRun>,
        cursor: usize,
    },
}

pub struct App {
    pub tab: Tab,
    pub mode: Mode,
    pub quit: bool,
    /// The scale of the next run.
    pub scale: Scale,
    pub run_options: RunOptions,
    pub suites: Vec<Suite>,
    /// What produced the metrics on screen: the last run's metadata.
    pub metadata: Option<Metadata>,
    pub selected: Position,
    /// First table row on screen; the view keeps the selection inside the window.
    pub scroll: usize,
    pub run: Option<Run>,
    pub last_duration: Option<Duration>,
    /// Why the last run measured nothing: its sandbox could not be seeded.
    pub failure: Option<String>,
    pub baseline: Option<SavedRun>,
    /// One line of feedback for the last key, gone at the next.
    pub status: Option<String>,
    pub audit: Option<Result<LiveAudit, String>>,
    pub audit_loading: Option<(Instant, Receiver<Result<LiveAudit, String>>)>,
    binaries_directory: PathBuf,
    bundles_directory: PathBuf,
    runs_directory: PathBuf,
}

impl App {
    pub fn new(options: Options) -> Result<Self, String> {
        let baseline = options
            .baseline
            .as_deref()
            .map(SavedRun::read)
            .transpose()?;
        Ok(Self {
            tab: Tab::Benchmarks,
            mode: Mode::Normal,
            quit: false,
            scale: options.scale,
            run_options: options.run_options,
            suites: options
                .suites
                .into_iter()
                .map(|name| Suite {
                    name,
                    state: SuiteState::Idle,
                    metrics: Vec::new(),
                })
                .collect(),
            metadata: None,
            selected: Position {
                suite: 0,
                metric: None,
            },
            scroll: 0,
            run: None,
            last_duration: None,
            failure: None,
            baseline,
            status: None,
            audit: None,
            audit_loading: None,
            binaries_directory: options.binaries_directory,
            bundles_directory: options.bundles_directory,
            runs_directory: runs::directory()?,
        })
    }

    /// Whether a worker is running, so the screen has something to animate and to receive.
    pub fn busy(&self) -> bool {
        self.run.is_some() || self.audit_loading.is_some()
    }

    /// Every selectable row, top to bottom.
    pub fn positions(&self) -> Vec<Position> {
        self.suites
            .iter()
            .enumerate()
            .flat_map(|(suite, entry)| {
                std::iter::once(None)
                    .chain((0..entry.metrics.len()).map(Some))
                    .map(move |metric| Position { suite, metric })
            })
            .collect()
    }

    pub fn baseline_metric(&self, name: &str) -> Option<&Metric> {
        self.baseline
            .as_ref()?
            .report
            .metrics
            .iter()
            .find(|metric| metric.name == name)
    }

    /// The metrics on screen as one report, if there are any.
    fn report(&self) -> Option<Report> {
        let metrics: Vec<Metric> = self
            .suites
            .iter()
            .flat_map(|suite| suite.metrics.iter().cloned())
            .collect();
        if metrics.is_empty() {
            return None;
        }
        Some(Report {
            schema_version: Report::SCHEMA_VERSION,
            metadata: self.metadata.clone()?,
            metrics,
        })
    }

    pub fn key(&mut self, key: KeyEvent) {
        self.status = None;
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => self.normal_key(key),
            Mode::Naming(name) => self.naming_key(key.code, name),
            Mode::Picking { saved, cursor } => self.picking_key(key.code, saved, cursor),
        }
    }

    fn normal_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.quit = true;
            }
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Tab | KeyCode::BackTab => self.show(match self.tab {
                Tab::Benchmarks => Tab::Audit,
                Tab::Audit => Tab::Benchmarks,
            }),
            KeyCode::Char('1') => self.show(Tab::Benchmarks),
            KeyCode::Char('2') => self.show(Tab::Audit),
            code => match self.tab {
                Tab::Benchmarks => self.benchmarks_key(code),
                Tab::Audit if code == KeyCode::Char('r') => self.refresh_audit(),
                Tab::Audit => {}
            },
        }
    }

    fn benchmarks_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('r') => {
                self.start_run(self.suites.iter().map(|suite| suite.name.clone()).collect());
            }
            KeyCode::Char('R') => {
                self.start_run(vec![self.suites[self.selected.suite].name.clone()]);
            }
            KeyCode::Char('S') => {
                self.scale = match self.scale {
                    Scale::Small => Scale::Realistic,
                    Scale::Realistic => Scale::Heavy,
                    Scale::Heavy => Scale::Small,
                };
            }
            KeyCode::Char('s') => self.name_the_run(),
            KeyCode::Char('b') => self.pick_baseline(),
            KeyCode::Char('j') | KeyCode::Down => self.step(1),
            KeyCode::Char('k') | KeyCode::Up => self.step(-1),
            KeyCode::Char('g') | KeyCode::Home => self.step(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => self.step(isize::MAX),
            _ => {}
        }
    }

    fn show(&mut self, tab: Tab) {
        self.tab = tab;
        if tab == Tab::Audit && self.audit.is_none() {
            self.refresh_audit();
        }
    }

    /// Moves the selection `by` rows, stopping at the first and the last.
    fn step(&mut self, by: isize) {
        let positions = self.positions();
        let current = positions
            .iter()
            .position(|position| *position == self.selected)
            .expect("the selection is a row");
        let target = current.saturating_add_signed(by).min(positions.len() - 1);
        self.selected = positions[target];
    }

    /// Runs `names` in a fresh sandbox on a worker thread. A run at another scale than the
    /// metrics on screen replaces them all: one report holds one scale.
    fn start_run(&mut self, names: Vec<String>) {
        if self.run.is_some() {
            self.status = Some("a run is in progress".to_owned());
            return;
        }
        let other_scale = self
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.scale != self.scale.as_str());
        for suite in &mut self.suites {
            let asked = names.contains(&suite.name);
            if asked || other_scale {
                suite.metrics.clear();
                suite.state = if asked {
                    SuiteState::Queued
                } else {
                    SuiteState::Idle
                };
            }
        }
        self.selected.metric = self
            .selected
            .metric
            .filter(|_| !self.suites[self.selected.suite].metrics.is_empty());
        self.metadata = Some(crate::collect_metadata(self.scale, &self.run_options));
        self.failure = None;

        let (sender, receiver) = mpsc::channel();
        self.run = Some(Run {
            started: Instant::now(),
            total: names.len(),
            finished: 0,
            receiver,
        });
        let scale = self.scale;
        let run_options = self.run_options;
        let binaries_directory = self.binaries_directory.clone();
        let bundles_directory = self.bundles_directory.clone();
        std::thread::spawn(move || {
            run_suites(
                &sender,
                scale,
                &binaries_directory,
                &bundles_directory,
                names,
                &run_options,
            );
        });
    }

    fn refresh_audit(&mut self) {
        if self.audit_loading.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.audit_loading = Some((Instant::now(), receiver));
        std::thread::spawn(move || {
            let _ = sender.send(live_audit::collect());
        });
    }

    /// Takes in what the workers sent since the last frame.
    pub fn receive(&mut self) {
        self.receive_progress();
        if let Some((_, receiver)) = &self.audit_loading {
            let answer = match receiver.try_recv() {
                Ok(answer) => answer,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("the audit stopped".to_owned()),
            };
            self.audit = Some(answer);
            self.audit_loading = None;
        }
    }

    fn receive_progress(&mut self) {
        let Some(run) = &mut self.run else {
            return;
        };
        loop {
            match run.receiver.try_recv() {
                Ok(Progress::Started(name)) => {
                    suite_named(&mut self.suites, &name).state =
                        SuiteState::Running(Instant::now());
                }
                Ok(Progress::Finished(name, outcome, elapsed)) => {
                    run.finished += 1;
                    let suite = suite_named(&mut self.suites, &name);
                    match outcome {
                        Ok(metrics) => {
                            suite.metrics = metrics;
                            suite.state = SuiteState::Done(elapsed);
                        }
                        Err(message) => suite.state = SuiteState::Failed(message),
                    }
                }
                Ok(Progress::SandboxFailed(message)) => self.failure = Some(message),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        for suite in &mut self.suites {
            match suite.state {
                SuiteState::Queued => suite.state = SuiteState::Idle,
                SuiteState::Running(_) => {
                    suite.state =
                        SuiteState::Failed("the run stopped inside this suite".to_owned());
                }
                _ => {}
            }
        }
        self.last_duration = Some(run.started.elapsed());
        self.run = None;
    }

    /// `s`: asks for the name to save the metrics on screen under.
    fn name_the_run(&mut self) {
        if self.run.is_some() {
            self.status = Some("a run is in progress: save it when it ends".to_owned());
            return;
        }
        let Some(report) = self.report() else {
            self.status = Some("nothing to save yet: r runs the suites".to_owned());
            return;
        };
        let stem = format!("{}-{}", report.metadata.scale, report.metadata.git_commit);
        self.mode = Mode::Naming(runs::free_name(&self.runs_directory, &stem));
    }

    fn naming_key(&mut self, code: KeyCode, mut name: String) {
        match code {
            KeyCode::Esc => {}
            KeyCode::Enter if name.is_empty() => {}
            KeyCode::Enter => {
                let report = self.report().expect("naming starts from a report");
                self.status = Some(match runs::save(&self.runs_directory, &name, &report) {
                    Ok(path) => format!("saved {}", path.display()),
                    Err(error) => format!("cannot save {name}: {error}"),
                });
            }
            KeyCode::Backspace => {
                name.pop();
                self.mode = Mode::Naming(name);
            }
            // A name is a file name: nothing that could leave the runs directory.
            KeyCode::Char(character)
                if character.is_ascii_alphanumeric() || "._-".contains(character) =>
            {
                name.push(character);
                self.mode = Mode::Naming(name);
            }
            _ => self.mode = Mode::Naming(name),
        }
    }

    /// `b`: opens the saved runs, on the baseline in use or else on the newest run.
    fn pick_baseline(&mut self) {
        let saved = runs::list(&self.runs_directory);
        if saved.is_empty() && self.baseline.is_none() {
            self.status = Some(format!(
                "no saved runs in {}: s saves this one",
                self.runs_directory.display()
            ));
            return;
        }
        let cursor = match &self.baseline {
            Some(baseline) => saved
                .iter()
                .position(|run| run.name == baseline.name)
                .map_or(0, |index| index + 1),
            None => 1,
        };
        self.mode = Mode::Picking { saved, cursor };
    }

    fn picking_key(&mut self, code: KeyCode, mut saved: Vec<SavedRun>, cursor: usize) {
        let cursor = match code {
            KeyCode::Esc | KeyCode::Char('q' | 'b') => return,
            KeyCode::Enter => {
                self.baseline = cursor.checked_sub(1).map(|index| saved.swap_remove(index));
                return;
            }
            KeyCode::Char('j') | KeyCode::Down => (cursor + 1).min(saved.len()),
            KeyCode::Char('k') | KeyCode::Up => cursor.saturating_sub(1),
            _ => cursor,
        };
        self.mode = Mode::Picking { saved, cursor };
    }
}

fn suite_named<'a>(suites: &'a mut [Suite], name: &str) -> &'a mut Suite {
    suites
        .iter_mut()
        .find(|suite| suite.name == name)
        .expect("a worker runs the suites it was given")
}

/// The worker: seeds one sandbox, runs `names` in it, reports each suite as it starts and ends.
/// A suite that fails is reported and the rest still run. Dropping the sender ends the run.
fn run_suites(
    sender: &Sender<Progress>,
    scale: Scale,
    binaries_directory: &std::path::Path,
    bundles_directory: &std::path::Path,
    names: Vec<String>,
    run_options: &RunOptions,
) {
    let sandbox = match Sandbox::create(scale, binaries_directory, bundles_directory) {
        Ok(sandbox) => sandbox,
        Err(message) => {
            let _ = sender.send(Progress::SandboxFailed(message));
            return;
        }
    };
    for name in names {
        let _ = sender.send(Progress::Started(name.clone()));
        let started = Instant::now();
        let outcome = run_suite(&name, &sandbox, run_options);
        let _ = sender.send(Progress::Finished(name, outcome, started.elapsed()));
    }
}
