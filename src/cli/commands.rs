use std::process::ExitCode;
use std::time::Duration;

use comfy_table::{Cell, Color};
use usage_rs::{Args, RunWith};

use crate::cli::RunContext;
use crate::env;
use crate::error::Result;
use crate::mcp::adapters::SyncMcpOptions;
use crate::mcp::probe::ProbeOptions;
use crate::mcp::registry::{DEFAULT_MCP_SEARCH_LIMIT, McpSearchOptions, search_mcps};
use crate::mcp::types::{
    DEFAULT_PROBE_TIMEOUT_SECS, InstallScope, McpCheckReport, McpClient, McpListReport,
    McpSearchReport, McpServerConfig, McpServerHealth, McpSyncActionKind, McpSyncReport,
    McpTargetSyncState, McpTransport,
};
use crate::mcp::{
    CheckMcpOptions, add_mcp, check_mcps, list_mcps, parse_key_value_pairs, remove_mcp,
    set_mcp_enabled, sync_mcps,
};
use crate::ui;

fn mcp_list_schema() -> String {
    serde_json::to_string(&schemars::schema_for!(McpListReport))
        .expect("McpListReport JSON schema must serialize")
}

fn mcp_check_schema() -> String {
    serde_json::to_string(&schemars::schema_for!(McpCheckReport))
        .expect("McpCheckReport JSON schema must serialize")
}

fn mcp_sync_schema() -> String {
    serde_json::to_string(&schemars::schema_for!(McpSyncReport))
        .expect("McpSyncReport JSON schema must serialize")
}

fn mcp_search_schema() -> String {
    serde_json::to_string(&schemars::schema_for!(McpSearchReport))
        .expect("McpSearchReport JSON schema must serialize")
}

/// List configured MCP servers in mcp-cli.toml.
#[derive(Debug, Args)]
#[usage(
    effect = "read",
    output("text", default, help = "Human-readable table of configured MCP servers"),
    output(
        "json",
        media_type = "application/json",
        framing = "json",
        select = "--json",
        schema_fn = mcp_list_schema,
        help = "Structured JSON list of MCP servers"
    ),
    exit_code(0, "Listed MCP servers successfully"),
    exit_code(1, "Failed to read mcp-cli.toml or inspect client targets"),
    exit_code(2, "Invalid command-line arguments"),
)]
pub struct McpList {
    /// Emit structured JSON output
    #[usage(long)]
    pub json: bool,
}

impl RunWith<&RunContext> for McpList {
    type Output = Result<ExitCode>;

    fn run_with(self, ctx: &RunContext) -> Self::Output {
        let report = list_mcps(&ctx.cwd, ctx.scope)?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(ExitCode::SUCCESS);
        }
        if ctx.quiet {
            return Ok(ExitCode::SUCCESS);
        }
        if report.servers.is_empty() {
            println!(
                "No MCP servers configured in {} scope ({}).",
                report.scope, report.manifest_path
            );
            return Ok(ExitCode::SUCCESS);
        }

        let mut table = ui::borderless_table();
        if console::user_attended() {
            table.set_header(vec!["Name", "Transport", "Status", "Targets", "Scope"]);
        }
        for s in &report.servers {
            let (status_text, status_color) = health_cell(s.health, s.enabled);
            let targets = if s.targets.is_empty() {
                "-".to_string()
            } else {
                s.targets
                    .iter()
                    .map(|t| format!("{}({})", t.client, t.state))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            table.add_row(vec![
                Cell::new(&s.name),
                Cell::new(s.transport.label()),
                Cell::new(status_text).fg(status_color),
                Cell::new(targets),
                Cell::new(s.scope.to_string()),
            ]);
        }
        println!("{table}");
        Ok(ExitCode::SUCCESS)
    }
}

/// Add a new MCP server to mcp-cli.toml.
#[derive(Debug, Args)]
#[usage(
    effect = "write",
    exit_code(0, "Added MCP server successfully"),
    exit_code(1, "Invalid server definition, duplicate name, or sync conflict"),
    exit_code(2, "Invalid command-line arguments")
)]
pub struct McpAdd {
    /// Unique MCP server identifier ([A-Za-z0-9_-])
    #[usage(value_name = "NAME")]
    pub name: String,

    /// Explicit transport (stdio, http, or sse); inferred from --command vs --url if omitted
    #[usage(long, value_enum)]
    pub transport: Option<McpTransport>,

    /// Executable binary for stdio MCP servers
    #[usage(long, value_name = "BIN")]
    pub command: Option<String>,

    /// Repeatable argument passed to the stdio command
    #[usage(long = "arg", value_name = "ARG")]
    pub args: Vec<String>,

    /// Working directory for stdio MCP servers
    #[usage(long, value_name = "DIR", value_hint = ValueHint::DirPath)]
    pub cwd: Option<String>,

    /// Endpoint URL for HTTP/SSE MCP servers
    #[usage(long, value_name = "URL")]
    pub url: Option<String>,

    /// Environment variable (KEY=VALUE, prefer ${ENV_VAR} references)
    #[usage(short = 'e', long = "env", value_name = "KEY=VALUE")]
    pub env: Vec<String>,

    /// HTTP header (HEADER:VALUE, prefer ${ENV_VAR} references)
    #[usage(short = 'H', long = "header", value_name = "HEADER:VALUE")]
    pub header: Vec<String>,

    /// Override target coding-agent clients for this server
    #[usage(short = 't', long = "target", value_enum)]
    pub target: Vec<McpClient>,

    /// Human-readable server description
    #[usage(short = 'd', long = "description", value_name = "TEXT")]
    pub description: Option<String>,

    /// Add the server in a disabled state
    #[usage(long)]
    pub disabled: bool,

    /// Write mcp-cli.toml without syncing into target client configs
    #[usage(long = "no-sync")]
    pub no_sync: bool,
}

impl RunWith<&RunContext> for McpAdd {
    type Output = Result<ExitCode>;

    fn run_with(self, ctx: &RunContext) -> Self::Output {
        let env_map = parse_key_value_pairs("--env", &self.env, '=')?;
        let header_map = parse_key_value_pairs("--header", &self.header, ':')?;
        let targets = (!self.target.is_empty()).then_some(self.target);

        let cfg = McpServerConfig {
            transport: self.transport,
            command: self.command,
            args: self.args,
            cwd: self.cwd,
            url: self.url,
            headers: header_map,
            env: env_map,
            enabled: !self.disabled,
            targets,
            description: self.description,
        };

        let res = add_mcp(&ctx.cwd, ctx.scope, &self.name, cfg, !self.no_sync)?;
        if !ctx.quiet {
            println!("Added MCP server \"{}\" ({} scope).", res.name, res.scope);
            for w in &res.warnings {
                println!("  {} {w}", ui::warn("warning:"));
            }
            if let Some(ref sync) = res.sync_report {
                print_sync_summary_line(sync);
            }
        }
        let ok = res.sync_report.as_ref().is_none_or(|r| r.ok);
        Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

/// Remove an MCP server from mcp-cli.toml and prune managed client entries.
#[derive(Debug, Args)]
#[usage(
    effect = "destructive",
    exit_code(0, "Removed MCP server successfully"),
    exit_code(1, "Server not found or sync conflict while pruning"),
    exit_code(2, "Invalid command-line arguments")
)]
pub struct McpRemove {
    /// Name of the MCP server to remove
    #[usage(value_name = "NAME")]
    pub name: String,

    /// Remove from mcp-cli.toml without pruning client configs
    #[usage(long = "no-sync")]
    pub no_sync: bool,
}

impl RunWith<&RunContext> for McpRemove {
    type Output = Result<ExitCode>;

    fn run_with(self, ctx: &RunContext) -> Self::Output {
        let res = remove_mcp(&ctx.cwd, ctx.scope, &self.name, !self.no_sync)?;
        if !ctx.quiet {
            println!("Removed MCP server \"{}\" ({} scope).", res.name, res.scope);
            if let Some(ref sync) = res.sync_report {
                print_sync_summary_line(sync);
            }
        }
        let ok = res.sync_report.as_ref().is_none_or(|r| r.ok);
        Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

/// Enable a configured MCP server.
#[derive(Debug, Args)]
#[usage(
    effect = "write",
    exit_code(0, "Enabled MCP server successfully"),
    exit_code(1, "Server not found or sync conflict"),
    exit_code(2, "Invalid command-line arguments")
)]
pub struct McpEnable {
    /// Name of the MCP server to enable
    #[usage(value_name = "NAME")]
    pub name: String,

    /// Update mcp-cli.toml without syncing client configs
    #[usage(long = "no-sync")]
    pub no_sync: bool,
}

impl RunWith<&RunContext> for McpEnable {
    type Output = Result<ExitCode>;

    fn run_with(self, ctx: &RunContext) -> Self::Output {
        let res = set_mcp_enabled(&ctx.cwd, ctx.scope, &self.name, true, !self.no_sync)?;
        if !ctx.quiet {
            println!("Enabled MCP server \"{}\" ({} scope).", res.name, res.scope);
            if let Some(ref sync) = res.sync_report {
                print_sync_summary_line(sync);
            }
        }
        let ok = res.sync_report.as_ref().is_none_or(|r| r.ok);
        Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

/// Disable a configured MCP server without removing its config.
#[derive(Debug, Args)]
#[usage(
    effect = "write",
    exit_code(0, "Disabled MCP server successfully"),
    exit_code(1, "Server not found or sync conflict"),
    exit_code(2, "Invalid command-line arguments")
)]
pub struct McpDisable {
    /// Name of the MCP server to disable
    #[usage(value_name = "NAME")]
    pub name: String,

    /// Update mcp-cli.toml without pruning client configs
    #[usage(long = "no-sync")]
    pub no_sync: bool,
}

impl RunWith<&RunContext> for McpDisable {
    type Output = Result<ExitCode>;

    fn run_with(self, ctx: &RunContext) -> Self::Output {
        let res = set_mcp_enabled(&ctx.cwd, ctx.scope, &self.name, false, !self.no_sync)?;
        if !ctx.quiet {
            println!(
                "Disabled MCP server \"{}\" ({} scope).",
                res.name, res.scope
            );
            if let Some(ref sync) = res.sync_report {
                print_sync_summary_line(sync);
            }
        }
        let ok = res.sync_report.as_ref().is_none_or(|r| r.ok);
        Ok(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

/// Sync managed MCP servers into configured coding-agent client configs.
#[derive(Debug, Args)]
#[usage(
    effect = "write",
    output("text", default, help = "Human-readable sync action table"),
    output(
        "json",
        media_type = "application/json",
        framing = "json",
        select = "--json",
        schema_fn = mcp_sync_schema,
        help = "Structured JSON sync report"
    ),
    exit_code(0, "Synced all target MCP configs without conflicts"),
    exit_code(1, "Sync failed or detected unmanaged collisions / external drift"),
    exit_code(2, "Invalid command-line arguments"),
)]
pub struct McpSync {
    /// Limit or explicitly select target coding-agent clients to sync
    #[usage(short = 't', long = "target", value_enum)]
    pub target: Vec<McpClient>,

    /// Preview sync actions without modifying any client config files
    #[usage(long = "dry-run")]
    pub dry_run: bool,

    /// Adopt unmanaged collisions and overwrite externally drifted managed entries
    #[usage(long)]
    pub force: bool,

    /// Emit structured JSON output
    #[usage(long)]
    pub json: bool,
}

impl RunWith<&RunContext> for McpSync {
    type Output = Result<ExitCode>;

    fn run_with(self, ctx: &RunContext) -> Self::Output {
        let report = sync_mcps(
            &ctx.cwd,
            ctx.scope,
            SyncMcpOptions {
                targets: self.target,
                dry_run: self.dry_run,
                force: self.force,
            },
        )?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else if !ctx.quiet {
            if report.actions.is_empty() {
                println!(
                    "No MCP target actions ({} scope{}).",
                    report.scope,
                    if report.dry_run { ", dry-run" } else { "" }
                );
            } else {
                let mut table = ui::borderless_table();
                if console::user_attended() {
                    table.set_header(vec!["Client", "Server", "Action", "Path"]);
                }
                for a in &report.actions {
                    let color = match a.action {
                        McpSyncActionKind::Created
                        | McpSyncActionKind::Updated
                        | McpSyncActionKind::Unchanged
                        | McpSyncActionKind::Pruned => ui::TABLE_OK,
                        McpSyncActionKind::Skipped => ui::TABLE_WARN,
                        McpSyncActionKind::Collision | McpSyncActionKind::Drifted => {
                            ui::TABLE_ERROR
                        }
                    };
                    let action_str = match &a.detail {
                        Some(d) => format!("{} ({d})", a.action),
                        None => a.action.to_string(),
                    };
                    table.add_row(vec![
                        Cell::new(a.client.label()),
                        Cell::new(&a.server),
                        Cell::new(action_str).fg(color),
                        Cell::new(&a.path),
                    ]);
                }
                println!("{table}");
            }
            for w in &report.warnings {
                println!("{} {w}", ui::warn("warning:"));
            }
        }
        Ok(if report.ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

/// Validate MCP server configs, binaries, env vars, synced targets, and optional live probe.
#[derive(Debug, Args)]
#[usage(
    effect = "read",
    output("text", default, help = "Human-readable MCP health diagnostics"),
    output(
        "json",
        media_type = "application/json",
        framing = "json",
        select = "--json",
        schema_fn = mcp_check_schema,
        help = "Structured JSON MCP health check report"
    ),
    exit_code(0, "All enabled MCP servers are healthy"),
    exit_code(1, "One or more MCP servers failed validation, sync, or live probe"),
    exit_code(2, "Invalid command-line arguments"),
)]
pub struct McpCheck {
    /// Run bounded JSON-RPC initialize + tools/list live probes against enabled servers
    #[usage(long)]
    pub probe: bool,

    /// Timeout in seconds for each live probe (default: 5)
    #[usage(long, value_name = "SECS")]
    pub timeout: Option<u64>,

    /// Skip remote HTTP/SSE probes without touching the network
    #[usage(long)]
    pub offline: bool,

    /// Emit structured JSON output
    #[usage(long)]
    pub json: bool,
}

impl RunWith<&RunContext> for McpCheck {
    type Output = Result<ExitCode>;

    fn run_with(self, ctx: &RunContext) -> Self::Output {
        let timeout_secs = self.timeout.unwrap_or(DEFAULT_PROBE_TIMEOUT_SECS).max(1);
        let report = check_mcps(
            &ctx.cwd,
            ctx.scope,
            CheckMcpOptions {
                probe: self.probe,
                probe_options: ProbeOptions {
                    timeout: Duration::from_secs(timeout_secs),
                    offline: self.offline || *env::MCP_OFFLINE,
                },
            },
        )?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else if !ctx.quiet {
            if report.servers.is_empty() {
                println!(
                    "No MCP servers configured in {} scope ({}).",
                    report.scope, report.manifest_path
                );
            } else {
                let mut table = ui::borderless_table();
                if console::user_attended() {
                    table.set_header(vec!["Name", "Transport", "Health", "Details"]);
                }
                for s in &report.servers {
                    let (status_text, status_color) = health_cell(s.health, s.enabled);
                    let mut details = Vec::new();
                    if let Some(ref resolved) = s.resolved_command {
                        details.push(format!("bin={resolved}"));
                    } else if s.transport == McpTransport::Stdio
                        && let Some(ref cmd) = s.command
                    {
                        details.push(format!("missing bin `{cmd}`"));
                    }
                    let missing_vars: Vec<&str> = s
                        .env_vars
                        .iter()
                        .filter(|v| !v.set)
                        .map(|v| v.name.as_str())
                        .collect();
                    if !missing_vars.is_empty() {
                        details.push(format!("unset env: {}", missing_vars.join(", ")));
                    }
                    let bad_targets: Vec<String> = s
                        .targets
                        .iter()
                        .filter(|t| {
                            matches!(
                                t.state,
                                McpTargetSyncState::Drifted | McpTargetSyncState::Collision
                            )
                        })
                        .map(|t| format!("{}({})", t.client, t.state))
                        .collect();
                    if !bad_targets.is_empty() {
                        details.push(format!("targets: {}", bad_targets.join(", ")));
                    }
                    if let Some(ref probe) = s.probe {
                        if probe.ok {
                            details.push(format!(
                                "probe ok ({} tools, {}ms)",
                                probe.tools.len(),
                                probe.latency_ms
                            ));
                        } else if let Some(ref err) = probe.error {
                            details.push(format!("probe: {err}"));
                        }
                    }
                    table.add_row(vec![
                        Cell::new(&s.name),
                        Cell::new(s.transport.label()),
                        Cell::new(status_text).fg(status_color),
                        Cell::new(if details.is_empty() {
                            "-".to_string()
                        } else {
                            details.join("; ")
                        }),
                    ]);
                }
                println!("{table}");
            }
            for w in &report.warnings {
                println!("{} {w}", ui::warn("warning:"));
            }
        }
        Ok(if report.ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}

/// Search the official MCP Registry and GitHub for MCP servers.
#[derive(Debug, Args)]
#[usage(
    effect = "read",
    output("text", default, help = "Human-readable table of matching MCP servers"),
    output(
        "json",
        media_type = "application/json",
        framing = "json",
        select = "--json",
        schema_fn = mcp_search_schema,
        help = "Structured JSON MCP registry search report"
    ),
    exit_code(0, "Search completed successfully"),
    exit_code(1, "Search failed (offline or registry error)"),
    exit_code(2, "Invalid command-line arguments"),
)]
pub struct McpSearch {
    /// Optional search query (omit to list popular MCP servers)
    #[usage(value_name = "QUERY")]
    pub query: Vec<String>,

    /// Maximum number of results to display (1-100)
    #[usage(short = 'l', long = "limit", value_name = "N")]
    pub limit: Option<usize>,

    /// Fail without performing network requests
    #[usage(long)]
    pub offline: bool,

    /// Emit structured JSON output
    #[usage(long)]
    pub json: bool,
}

impl RunWith<&RunContext> for McpSearch {
    type Output = Result<ExitCode>;

    fn run_with(self, ctx: &RunContext) -> Self::Output {
        let query = self.query.join(" ");
        let global_dir = env::global_mcp_dir();
        let global_opt = (ctx.scope == InstallScope::Project && global_dir != ctx.project_dir)
            .then_some(global_dir.as_path());
        let report = search_mcps(
            &ctx.project_dir,
            global_opt,
            &query,
            McpSearchOptions {
                limit: self.limit.unwrap_or(DEFAULT_MCP_SEARCH_LIMIT),
                offline: self.offline,
            },
        )?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(ExitCode::SUCCESS);
        }
        if ctx.quiet {
            return Ok(ExitCode::SUCCESS);
        }
        if report.results.is_empty() {
            println!("No MCP servers found for \"{}\".", report.query);
        } else {
            let mut table = ui::borderless_table();
            if console::user_attended() {
                table.set_header(vec!["Name", "Transport", "Source", "Status", "Add Command"]);
            }
            for item in &report.results {
                let status = if item.already_configured {
                    Cell::new("configured").fg(ui::TABLE_OK)
                } else {
                    Cell::new("-")
                };
                table.add_row(vec![
                    Cell::new(&item.name),
                    Cell::new(item.transport.label()),
                    Cell::new(item.provider.to_string()),
                    status,
                    Cell::new(&item.add_command),
                ]);
            }
            println!("{table}");
        }
        for w in &report.warnings {
            println!("{} [{}] {}", ui::warn("warning:"), w.provider, w.message);
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn health_cell(health: McpServerHealth, enabled: bool) -> (&'static str, Color) {
    if !enabled {
        return ("disabled", ui::TABLE_MUTED);
    }
    match health {
        McpServerHealth::Ok => ("ok", ui::TABLE_OK),
        McpServerHealth::Disabled => ("disabled", ui::TABLE_MUTED),
        McpServerHealth::MissingBinary => ("missing-binary", ui::TABLE_ERROR),
        McpServerHealth::MissingEnv => ("missing-env", ui::TABLE_WARN),
        McpServerHealth::InvalidConfig => ("invalid", ui::TABLE_ERROR),
        McpServerHealth::Drift => ("drift", ui::TABLE_WARN),
        McpServerHealth::ProbeFailed => ("probe-failed", ui::TABLE_ERROR),
    }
}

fn print_sync_summary_line(report: &McpSyncReport) {
    let changed = report
        .actions
        .iter()
        .filter(|a| {
            matches!(
                a.action,
                McpSyncActionKind::Created | McpSyncActionKind::Updated | McpSyncActionKind::Pruned
            )
        })
        .count();
    let conflicts = report
        .actions
        .iter()
        .filter(|a| {
            matches!(
                a.action,
                McpSyncActionKind::Collision | McpSyncActionKind::Drifted
            )
        })
        .count();
    let rejected = report
        .actions
        .iter()
        .filter(|a| a.client == McpClient::Amp && a.action == McpSyncActionKind::Skipped)
        .count();
    if !report.ok {
        println!(
            "  {} synced {} change(s), {} conflict(s), {} rejected (run `mcp-cli sync` for details)",
            ui::warn("sync:"),
            changed,
            conflicts,
            rejected
        );
    } else if !report.targets.is_empty() {
        let targets: Vec<&str> = report.targets.iter().map(|t| t.label()).collect();
        println!(
            "  synced {} change(s) across {}",
            changed,
            targets.join(", ")
        );
    }
}
