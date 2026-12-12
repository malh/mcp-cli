use std::io::IsTerminal;
use std::process::ExitCode;

use log::LevelFilter;
use mcp_cli::cli::{Cli, RunContext, dispatch};
use mcp_cli::env;
use mcp_cli::error::McpError;
use mcp_cli::logger;
use mcp_cli::mcp::types::InstallScope;
use mcp_cli::tui::{TuiOptions, run_tui_with_scope};

fn main() -> ExitCode {
    restore_sigpipe();
    miette::set_panic_hook();
    logger::init();

    let cli = Cli::parse();

    let no_color = cli.no_color || *env::NO_COLOR;
    if no_color {
        console::set_colors_enabled(false);
        console::set_colors_enabled_stderr(false);
    }

    let quiet = cli.quiet || (cli.verbose == 0 && *env::MCP_QUIET);
    if cli.verbose >= 2 {
        logger::set_level(LevelFilter::Trace);
    } else if cli.verbose == 1 {
        logger::set_level(LevelFilter::Debug);
    } else if quiet {
        logger::set_level(LevelFilter::Error);
    }

    let project_dir = match cli.cd {
        Some(dir) => match std::fs::canonicalize(&dir) {
            Ok(real) if real.is_dir() => real,
            Ok(_) => {
                let err = McpError::InvalidWorkingDir {
                    path: dir,
                    reason: "path is not a directory".to_string(),
                };
                eprintln!("{:?}", miette::Report::new(err));
                return ExitCode::from(1);
            }
            Err(err) => {
                let err = McpError::InvalidWorkingDir {
                    path: dir,
                    reason: err.to_string(),
                };
                eprintln!("{:?}", miette::Report::new(err));
                return ExitCode::from(1);
            }
        },
        None => match env::current_dir() {
            Ok(dir) => std::fs::canonicalize(&dir).unwrap_or(dir),
            Err(err) => {
                let err = McpError::io("determining current working directory", err);
                eprintln!("{:?}", miette::Report::new(err));
                return ExitCode::from(1);
            }
        },
    };

    let global_dir = env::global_mcp_dir();
    let (scope, cwd) = if cli.global {
        (InstallScope::Global, global_dir.clone())
    } else {
        (InstallScope::Project, project_dir.clone())
    };

    match cli.command {
        Some(command) => {
            let ctx = RunContext {
                cwd,
                project_dir,
                scope,
                quiet,
                no_color,
            };
            match dispatch(command, &ctx) {
                Ok(code) => code,
                Err(err) => {
                    eprintln!("{:?}", miette::Report::new(err));
                    ExitCode::from(1)
                }
            }
        }
        None => {
            if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
                if let Err(err) = run_tui_with_scope(
                    &project_dir,
                    &global_dir,
                    scope,
                    TuiOptions {
                        offline: *env::MCP_OFFLINE,
                        no_color,
                    },
                ) {
                    eprintln!("{:?}", miette::Report::new(err));
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            } else {
                if let Some(page) = usage_rs::help::render(Cli::spec(), Cli::command(), false) {
                    print!("{page}");
                }
                ExitCode::SUCCESS
            }
        }
    }
}

#[cfg(unix)]
fn restore_sigpipe() {
    // SAFETY: Setting SIGPIPE to SIG_DFL restores standard Unix pipe-close termination.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn restore_sigpipe() {}
