#[cfg(any(target_os = "macos", test))]
mod bulk;
#[cfg(any(target_os = "macos", test))]
mod ident;
#[cfg(target_os = "macos")]
mod mac;
mod report;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

/// Find out what is filling your disk.
///
/// Without a command, summarises the last 24 hours.
#[derive(Parser)]
#[command(name = "culprit", version, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    window: Window,
    /// Read history from another file
    #[arg(long, global = true, value_name = "FILE")]
    db: Option<PathBuf>,
}

#[derive(Args, Clone)]
pub struct Window {
    /// How far back to look: 30m, 24h, 7d
    #[arg(long, default_value = "24h", value_name = "AGE")]
    since: String,
    /// Stop this long ago instead of now
    #[arg(long, value_name = "AGE")]
    until: Option<String>,
    /// Rows to show
    #[arg(short = 'n', long, default_value_t = 10)]
    limit: usize,
    /// Print JSON; sizes are in bytes
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Processes, by bytes written to disk
    Top {
        #[command(flatten)]
        window: Window,
        /// Rank by disk space taken instead of bytes written
        #[arg(long)]
        grew: bool,
        /// Only what grew or shrank inside this folder (implies --grew)
        #[arg(long = "in", value_name = "FOLDER")]
        folder: Option<PathBuf>,
    },
    /// Folders, by how much they grew or shrank
    Folders {
        #[command(flatten)]
        window: Window,
        /// Only changes made by processes whose name contains this
        #[arg(long, value_name = "NAME")]
        by: Option<String>,
    },
    /// Whether the recorder is running and what it covers
    Status,
    /// Start recording in the background, now and at every boot (needs sudo)
    Install,
    /// Stop recording (needs sudo)
    Uninstall {
        /// Also delete recorded history
        #[arg(long)]
        purge: bool,
    },
    /// Check that every macOS interface works on this Mac (needs sudo)
    Doctor,
    /// Record in the foreground; launchd runs this
    #[command(hide = true)]
    Record,
    /// Write a synthetic history file
    #[command(hide = true)]
    Demo { file: PathBuf },
}

fn main() -> std::process::ExitCode {
    // SAFETY: restores the default so `culprit | head` exits quietly.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    match run(Cli::parse()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("culprit: {e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let db = cli.db.unwrap_or_else(culprit_core::default_db);
    match cli.command {
        None => report::summary(&db, &cli.window),
        Some(Command::Top { window, grew, folder }) => report::top(&db, &window, grew, folder),
        Some(Command::Folders { window, by }) => report::folders(&db, &window, by.as_deref()),
        Some(Command::Status) => report::status(&db),
        Some(Command::Demo { file }) => culprit_core::demo::write(&file),
        #[cfg(target_os = "macos")]
        Some(Command::Install) => mac::install::install(),
        #[cfg(target_os = "macos")]
        Some(Command::Uninstall { purge }) => mac::install::uninstall(purge),
        #[cfg(target_os = "macos")]
        Some(Command::Doctor) => mac::doctor::run(),
        #[cfg(target_os = "macos")]
        Some(Command::Record) => mac::recorder::run(std::path::Path::new(culprit_core::DATA_DIR)),
        #[cfg(not(target_os = "macos"))]
        Some(_) => anyhow::bail!("recording is only supported on macOS"),
    }
}
