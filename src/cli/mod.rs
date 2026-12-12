use std::path::PathBuf;
use std::process::ExitCode;

use usage_rs::{Cli as DeriveCli, RunWith, Subcommands};

use crate::error::Result;
use crate::mcp::types::InstallScope;

#[cfg(test)]
mod command_effects;
pub mod commands;
pub mod completion;
pub mod tui;
pub mod usage;

/// Shared execution context passed to every subcommand via `RunWith<&RunContext>`.
#[derive(Debug, Clone)]
pub struct RunContext {
    pub cwd: PathBuf,
    pub project_dir: PathBuf,
    pub scope: InstallScope,
    pub quiet: bool,
    pub no_color: bool,
}

/// Declarative MCP server manager across coding-agent clients.
///
/// Manages MCP servers in `mcp-cli.toml` (project or global `~/.agents/mcp-cli.toml`) and
/// idempotently syncs them into Claude Code, Cursor, Pi, Codex, OpenCode, VS Code,
/// Antigravity, and Amp without clobbering unmanaged user entries.
#[derive(Debug, DeriveCli)]
#[usage(
    name = "mcp-cli",
    bin = "mcp-cli",
    version = env!("CARGO_PKG_VERSION"),
    about = env!("CARGO_PKG_DESCRIPTION"),
    unknown_flags = "error",
    completion,
    exit_code(0, "Command succeeded"),
    exit_code(1, "Operation failed or MCP servers are out of sync"),
    exit_code(2, "Invalid command-line arguments"),
    example("mcp-cli list", header = "List configured MCP servers and target status"),
    example("mcp-cli add filesystem --command npx --arg=-y --arg @modelcontextprotocol/server-filesystem --arg .", header = "Add a stdio MCP server"),
    example("mcp-cli add docs --url https://example.com/mcp --header \"Authorization: Bearer ${DOCS_TOKEN}\"", header = "Add an HTTP MCP server with env-ref auth"),
    example("mcp-cli -g sync", header = "Sync global MCP servers into user-level coding agents"),
    example("mcp-cli check --probe", header = "Validate MCP configs and run live JSON-RPC probes"),
)]
pub struct Cli {
    /// Run as if started in <DIR>
    #[usage(short = 'C', long = "cd", global, value_name = "DIR", value_hint = ValueHint::DirPath, overrides("--global"))]
    pub cd: Option<PathBuf>,

    /// Operate on the global user workspace (~/.agents or $MCP_GLOBAL_DIR)
    #[usage(short = 'g', long = "global", global, overrides("--cd"))]
    pub global: bool,

    /// Enable verbose (debug) output; pass twice for trace output
    #[usage(short, long, global, count, overrides("--quiet"))]
    pub verbose: u8,

    /// Minimize non-error output
    #[usage(short = 'q', long, global, overrides("--verbose"))]
    pub quiet: bool,

    /// Disable colored output
    #[usage(long = "no-color", global)]
    pub no_color: bool,

    /// Subcommand to run (launches interactive TUI when invoked in a terminal)
    #[usage(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommands)]
#[usage(run_with)]
pub enum Commands {
    /// List configured MCP servers, transport, health, targets, and scope
    #[usage(alias = "ls")]
    List(commands::McpList),

    /// Add a stdio, HTTP, or SSE MCP server to mcp-cli.toml
    Add(commands::McpAdd),

    /// Remove an MCP server from mcp-cli.toml and prune managed client entries
    #[usage(alias = "rm")]
    Remove(commands::McpRemove),

    /// Enable a configured MCP server and sync it into target clients
    Enable(commands::McpEnable),

    /// Disable a configured MCP server without deleting its config
    Disable(commands::McpDisable),

    /// Idempotently sync managed MCP servers into coding-agent client configs
    Sync(commands::McpSync),

    /// Validate MCP server binaries, env vars, synced targets, and optional live probe
    Check(commands::McpCheck),

    /// Search the official MCP Registry and GitHub for MCP servers
    #[usage(alias = "find")]
    Search(commands::McpSearch),

    /// Open the interactive Ratatui MCP dashboard
    Tui(tui::Tui),

    /// Generate or install shell completion scripts
    Completion(completion::Completion),

    /// Emit the Usage KDL specification for this CLI
    #[usage(hide)]
    Usage(usage::Usage),
}

pub fn dispatch(command: Commands, ctx: &RunContext) -> Result<ExitCode> {
    command.run_with(ctx)
}
