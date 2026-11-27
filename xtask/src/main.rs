mod commands;
mod support;

use clap::Parser;

fn main() {
    let cli = commands::Cli::parse();
    if let Err(error) = commands::run(cli.command) {
        eprintln!("{error:#}");
        std::process::exit(commands::error_code(&error));
    }
}
