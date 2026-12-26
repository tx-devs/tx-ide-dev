//! `tx bench ui`: the benchmarks and the live audit as a terminal screen. State and keys:
//! [`app`]; the saved runs a baseline is picked from: [`runs`]; the drawing: [`view`].
//!
//! The suites and the audit run on worker threads and answer over channels, so the screen never
//! waits for them. While a worker runs the loop wakes every [`TICK`] to animate; otherwise it
//! blocks on the next key and uses no CPU.

mod app;
mod runs;
mod view;

use std::io;
use std::time::Duration;

use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};

pub use app::Options;

use app::App;

const TICK: Duration = Duration::from_millis(100);

pub fn run(options: Options) -> Result<(), String> {
    let mut app = App::new(options)?;
    let mut terminal =
        ratatui::try_init().map_err(|error| format!("open the terminal: {error}"))?;
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result.map_err(|error| format!("terminal: {error}"))
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    while !app.quit {
        terminal.draw(|frame| view::render(app, frame))?;
        if (!app.busy() || event::poll(TICK)?)
            && let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            app.key(key);
        }
        app.receive();
    }
    Ok(())
}
