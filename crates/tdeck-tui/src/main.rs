//! Standalone `tdeck-tui` binary: discover the deck, bootstrap it and run the
//! terminal cockpit.

use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("tdeck-tui: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let paths = tdeck_core::DeckPaths::discover()?;
    tdeck_core::auto_bootstrap(&paths)?;
    tdeck_tui::run(paths)?;
    Ok(())
}
