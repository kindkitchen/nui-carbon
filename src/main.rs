use clap::Parser;
use nui_carbon::cli::{run_cli, Cli};
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run_cli(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("nui-carbon: {err}");
            ExitCode::FAILURE
        }
    }
}
