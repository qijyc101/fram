//! Command line interface (`fram`, `fram ls`, `fram kill`, hidden `fram __server`).
//!
//! CLI output stays in English in M0; TUI strings go through [`crate::i18n`].

use clap::{Parser, Subcommand};

use crate::client::connect;
use crate::paths::Paths;
use crate::protocol::StatusInfo;

/// Parsed command line.
#[derive(Debug, Parser)]
#[command(name = "fram", version, about = "Cross-platform terminal multiplexer")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// fram subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum Commands {
    /// Attach to the fram server (default when no subcommand is given)
    Attach,
    /// Show the status of the running fram server
    Ls,
    /// Stop the running fram server and its shells
    Kill,
    /// Internal: run the fram server in the foreground
    #[command(name = "__server", hide = true)]
    Server,
}

/// Parses the process arguments, runs the selected command and returns the exit code.
pub fn run() -> i32 {
    let cli = Cli::parse();
    match execute(cli.command.unwrap_or(Commands::Attach)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("fram: {error}");
            1
        }
    }
}

fn execute(command: Commands) -> Result<(), String> {
    let paths = Paths::resolve()?;
    match command {
        Commands::Attach => crate::client::run_attach(paths),
        Commands::Ls => {
            let info = connect::request_status(&paths).map_err(|error| error.to_string())?;
            print_status(&info);
            Ok(())
        }
        Commands::Kill => {
            connect::request_kill(&paths).map_err(|error| error.to_string())?;
            println!("fram: server stopped");
            Ok(())
        }
        Commands::Server => cmd_server(paths),
    }
}

fn cmd_server(paths: Paths) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("fram-server")
        .build()
        .map_err(|error| format!("failed to start async runtime: {error}"))?;
    runtime.block_on(crate::server::run_server(paths))
}

/// Prints the `fram ls` listing.
pub fn print_status(info: &StatusInfo) {
    println!(
        "fram server pid {} version {} protocol {} uptime {}s",
        info.pid, info.version, info.protocol, info.uptime_secs
    );
    match &info.attached {
        Some(attached) => println!(
            "attached: pid {} {}x{} v{}",
            attached.pid, attached.cols, attached.rows, attached.version
        ),
        None => println!("attached: no"),
    }
    for workspace in &info.workspaces {
        let marker = if workspace.active { "*" } else { " " };
        println!("{marker} {}  {}", workspace.name, workspace.path);
        println!(
            "  tab: {}  tabs: {}",
            workspace.active_tab.as_deref().unwrap_or("-"),
            workspace.tabs
        );
        for pane in &workspace.panes {
            let mut line = format!(
                "    pane {}  {}  {}  pid={}",
                pane.id,
                pane.title,
                pane.cwd,
                pane.pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "-".to_string())
            );
            if pane.floating {
                line.push_str("  floating");
            }
            if pane.exited {
                line.push_str("  exited");
            }
            println!("{line}");
        }
    }
    println!("state: {}", info.state_path);
    println!("logs: {}", info.log_dir);
}
