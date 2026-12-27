use std::error::Error;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};

use clap::{Parser, Subcommand};
use paperpi::app::{self, Config};
use paperpi::calibrate::{self, Prompt};
use paperpi::calibration::{Area, Calibration, Margins};
use paperpi::display::PngFiles;
use paperpi::touch::Touch;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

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
    /// Find out where the touch panel sits on the display. The service has to be stopped.
    Calibrate {
        /// Settings as JSON, see the README.
        config: PathBuf,
    },
    /// Cut the power of the panel, after `run` was killed. The picture stays.
    Off,
    /// Turn the panel white, then cut its power. Checks the wiring, and prepares it for storage.
    ///
    /// Wait at least 120 seconds between two refreshes, to protect the panel.
    Clear,
}

fn main() -> ExitCode {
    match execute() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn execute() -> Result<()> {
    match Cli::parse().command {
        Command::Run { config, png } => run(&load(&config)?, png),
        Command::Calibrate { config } => calibrate(&load(&config)?),
        Command::Off => power_off(),
        Command::Clear => epaper::clear().map_err(|error| error.to_string().into()),
    }
}

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

fn load(path: &Path) -> Result<Config> {
    let content = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_slice(&content).map_err(|error| format!("{}: {error}", path.display()).into())
}

/// Is set once the program should end.
fn stop_signal() -> Result<Arc<AtomicBool>> {
    let should_stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        signal_hook::flag::register(signal, should_stop.clone())?;
    }
    Ok(should_stop)
}

/// The sender has to live as long as the receiver, even without a touch panel.
fn listen(config: &Config, calibration: Calibration) -> (Sender<Touch>, Receiver<Touch>) {
    let (sender, touches) = channel();
    #[cfg(target_os = "linux")]
    paperpi::touch::listen(config.touch.device.clone(), calibration, sender.clone());
    #[cfg(not(target_os = "linux"))]
    let _ = (config, calibration);
    (sender, touches)
}

fn run(config: &Config, png: Option<PathBuf>) -> Result<()> {
    let should_stop = stop_signal()?;
    let (_sender, touches) = listen(config, config.calibration()?);
    match png {
        Some(dir) => app::run(config, PngFiles::new(dir)?, &touches, &should_stop),
        None => app::run(config, panel(config)?, &touches, &should_stop),
    }
}

/// Like `println`, but goes on without a terminal, for example after a lost connection.
/// The panel has to be switched off then, too.
macro_rules! say {
    ($($text:tt)*) => {
        let _ = writeln!(std::io::stdout(), $($text)*);
    };
}

fn calibrate(config: &Config) -> Result<()> {
    let should_stop = stop_signal()?;
    let mut panel = panel(config)?;
    // Positions as the touch panel reports them
    let (_sender, touches) = listen(config, Calibration::default());
    let result = calibrate::run(config, &mut panel, &touches, &should_stop, &mut explain)?;
    let Some(findings) = result else {
        say!("Stopped, nothing was saved.");
        return Ok(());
    };
    say!("Saved. PaperPi uses it from now on.");
    let touch = &config.touch;
    if touch.calibration.is_some() || touch.margins.is_some() || config.strip.is_some() {
        say!("But your NixOS settings have another one, which comes first. Remove or replace it.");
    }
    let Calibration(matrix) = findings.calibration;
    // Nix needs parentheses around negative numbers in lists
    let numbers = matrix.map(|number| {
        if number < 0.0 {
            format!("({number:.5})")
        } else {
            format!("{number:.5}")
        }
    });
    say!("To keep it in your NixOS settings, also on a new SD card:");
    say!("  services.paperpi = {{");
    say!("    touch = {{");
    say!("      calibration = [{}];", numbers.join(" "));
    let Margins {
        top,
        right,
        bottom,
        left,
    } = findings.margins;
    say!("      margins = {{ top = {top}; right = {right}; bottom = {bottom}; left = {left}; }};");
    say!("    }};");
    if let Some(strip) = findings.strip {
        let Area {
            x,
            y,
            width,
            height,
        } = strip;
        say!("    strip = {{ x = {x}; y = {y}; width = {width}; height = {height}; }};");
    }
    say!("  }};");
    Ok(())
}

fn explain(prompt: Prompt) {
    match prompt {
        Prompt::Drawing => {
            say!("Drawing, please wait ...");
        }
        Prompt::Tap { number, total, .. } => {
            say!("Tap cross {number} of {total}");
        }
        Prompt::TapAgain => {
            say!("These taps don't fit to the crosses. Again, please:");
        }
        Prompt::TapOneAgain => {
            say!("One tap doesn't fit to the others. Again, please:");
        }
        Prompt::Precision(pixels) => {
            say!(
                "All taps were within {:.0} pixels of their cross.",
                pixels.ceil()
            );
        }
        Prompt::Page(area) => {
            say!("The page will be inside the frame on the display ({area}).");
            say!("Tap the arrows to move its borders, until you can see the whole frame and it is");
            say!("as large as possible. The thick line between two arrows shows which border they");
            say!("move. Then tap the check mark in the middle, or press Ctrl-C to change nothing.");
        }
        Prompt::Strip { strip, .. } => {
            say!("Now the strip above the touch panel, inside the frame at the top ({strip}).");
            say!("Move its borders in the same way, until you can see the whole frame.");
            say!("Tap the check mark in the middle to save, or press Ctrl-C to change nothing.");
        }
        Prompt::Border(side, strip) => {
            say!("{side:?} moved: {strip}");
        }
        Prompt::Missed(x, y) => {
            say!("Nothing to tap at {x} from the left and {y} from the top, please try again");
        }
        Prompt::Accepted => {
            say!("Accepted");
        }
    }
}

#[cfg(target_os = "linux")]
fn panel(config: &Config) -> Result<paperpi::display::Panel> {
    config.refresh.check()?;
    Ok(paperpi::display::Panel::default())
}

#[cfg(not(target_os = "linux"))]
fn panel(_: &Config) -> Result<PngFiles> {
    Err("the panel needs a Raspberry Pi".into())
}

#[cfg(target_os = "linux")]
fn power_off() -> Result<()> {
    paperpi::display::power_off()
}

#[cfg(not(target_os = "linux"))]
fn power_off() -> Result<()> {
    Err("the panel needs a Raspberry Pi".into())
}
