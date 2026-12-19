//! Command line interface (`fram`, `fram ls`, `fram kill`, hidden `fram __server`).
//!
//! CLI output stays in English in M0; TUI strings go through [`crate::i18n`].

use clap::{Parser, Subcommand};

use crate::client::connect::{self, ConnectError};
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
    match cli.command.unwrap_or(Commands::Attach) {
        Commands::Attach => cmd_attach(),
        Commands::Ls => cmd_ls(),
        Commands::Kill => cmd_kill(),
        Commands::Server => cmd_server(),
    }
}

fn resolve_paths() -> Result<Paths, i32> {
    Paths::resolve().map_err(|error| {
        eprintln!("fram: {error}");
        1
    })
}

fn cmd_attach() -> i32 {
    let paths = match resolve_paths() {
        Ok(paths) => paths,
        Err(code) => return code,
    };
    if let Err(error) = paths.ensure_dirs() {
        eprintln!(
            "fram: failed to create {}: {error}",
            paths.config_dir().display()
        );
        return 1;
    }

    match crate::client::run_attach(paths) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("fram: {error}");
            1
        }
    }
}

fn cmd_ls() -> i32 {
    let paths = match resolve_paths() {
        Ok(paths) => paths,
        Err(code) => return code,
    };

    match connect::request_status(&paths) {
        Ok(info) => {
            print_status(&info);
            0
        }
        Err(ConnectError::NotRunning) => {
            eprintln!("fram: no server running");
            1
        }
        Err(ConnectError::Other(message)) => {
            eprintln!("fram: {message}");
            1
        }
    }
}

fn cmd_kill() -> i32 {
    let paths = match resolve_paths() {
        Ok(paths) => paths,
        Err(code) => return code,
    };

    match connect::request_kill(&paths) {
        Ok(()) => {
            println!("fram: server stopped");
            0
        }
        Err(ConnectError::NotRunning) => {
            eprintln!("fram: no server running");
            1
        }
        Err(ConnectError::Other(message)) => {
            eprintln!("fram: {message}");
            1
        }
    }
}

fn cmd_server() -> i32 {
    let paths = match resolve_paths() {
        Ok(paths) => paths,
        Err(code) => return code,
    };
    if let Err(error) = paths.ensure_dirs() {
        eprintln!(
            "fram: failed to create {}: {error}",
            paths.config_dir().display()
        );
        return 1;
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("fram-server")
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("fram: failed to start async runtime: {error}");
            return 1;
        }
    };

    match runtime.block_on(crate::server::run_server(paths)) {
        Ok(()) => 0,
        Err(error) => {
            tracing::error!(error = %error, "server exited with an error");
            eprintln!("fram: {error}");
            1
        }
    }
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
