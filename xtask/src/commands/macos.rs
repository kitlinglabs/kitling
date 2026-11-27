pub mod bundle;
pub mod package;

use anyhow::Result;
use clap::Subcommand;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Build and assemble target/Kitling.app.
    Bundle,
    /// Verify the assembled bundle.
    Verify,
    /// Bundle, then write the release ZIP, DMG, and dSYM ZIP under target/.
    Package,
}

pub fn run(command: Command) -> Result<()> {
    let root = crate::support::fs::repo_root()?;
    match command {
        Command::Bundle => bundle::run(&root),
        Command::Verify => bundle::verify(&root),
        Command::Package => package::run(&root),
    }
}
