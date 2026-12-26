use std::error::Error;

use clap::{Parser, Subcommand};

/// Shows a web dashboard on an e-paper panel.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Turn the panel white, then cut its power. Checks the wiring, and prepares it for storage.
    ///
    /// Wait at least 180 seconds between two refreshes, to protect the panel.
    Clear,
}

fn main() -> Result<(), Box<dyn Error>> {
    match Cli::parse().command {
        Command::Clear => epaper::clear(),
    }
}
