use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;

use clap::{Parser, Subcommand};
use paperpi::app::{self, Config};
use paperpi::display::PngFiles;
use signal_hook::consts::{SIGINT, SIGTERM};

/// Shows a web dashboard on an e-paper panel.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show a page, and update it when it changes.
    Run {
        /// Settings as JSON, see the README.
        config: PathBuf,
        /// Write pictures to this folder instead of using the panel.
        #[arg(long, value_name = "DIR")]
        png: Option<PathBuf>,
    },
    /// Cut the power of the panel, after `run` was killed. The picture stays.
    Off,
    /// Turn the panel white, then cut its power. Checks the wiring, and prepares it for storage.
    ///
    /// Wait at least 180 seconds between two refreshes, to protect the panel.
    Clear,
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    match Cli::parse().command {
        Command::Run { config, png } => run(&config, png),
        Command::Off => power_off(),
        Command::Clear => epaper::clear().map_err(|error| error.to_string().into()),
    }
}

fn run(path: &PathBuf, png: Option<PathBuf>) -> Result<(), Box<dyn Error + Send + Sync>> {
    let content = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let config: Config =
        serde_json::from_slice(&content).map_err(|error| format!("{}: {error}", path.display()))?;

    let should_stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        signal_hook::flag::register(signal, should_stop.clone())?;
    }
    // Without a touch panel, nothing is ever sent
    let (sender, touches) = channel();
    #[cfg(target_os = "linux")]
    paperpi::touch::listen(config.touch.clone(), sender.clone());

    let result = match png {
        Some(dir) => app::run(&config, PngFiles::new(dir)?, &touches, &should_stop),
        None => run_on_panel(&config, &touches, &should_stop),
    };
    drop(sender);
    result
}

#[cfg(target_os = "linux")]
fn run_on_panel(
    config: &Config,
    touches: &std::sync::mpsc::Receiver<paperpi::touch::Touch>,
    should_stop: &AtomicBool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    config.refresh.check()?;
    app::run(
        config,
        paperpi::display::Panel::default(),
        touches,
        should_stop,
    )
}

#[cfg(target_os = "linux")]
fn power_off() -> Result<(), Box<dyn Error + Send + Sync>> {
    paperpi::display::power_off()
}

#[cfg(not(target_os = "linux"))]
fn power_off() -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("the panel needs a Raspberry Pi".into())
}

#[cfg(not(target_os = "linux"))]
fn run_on_panel(
    _: &Config,
    _: &std::sync::mpsc::Receiver<paperpi::touch::Touch>,
    _: &AtomicBool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("the panel needs a Raspberry Pi, use --png".into())
}
