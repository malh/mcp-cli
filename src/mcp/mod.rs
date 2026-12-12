pub mod adapters;
mod amp_settings;
pub mod config;
pub mod probe;
pub mod redact;
pub mod registry;
pub mod types;

use std::collections::BTreeMap;
use std::path::Path;

use crate::env;
use crate::error::{McpError, Result};
use crate::mcp::adapters::{
    McpClientRoots, SyncMcpOptions, effective_default_targets, inspect_client_targets,
    sync_mcps_with_roots, validate_amp_autosync,
};
use crate::mcp::config::{
    get_mcp_manifest_path, normalized_mcp_name, read_mcp_manifest, validate_mcp_server,
    write_mcp_manifest,
};
use crate::mcp::probe::{ProbeOptions, probe_mcp_server};
use crate::mcp::redact::{collect_env_var_statuses, redact_map};
use crate::mcp::types::{
    InstallScope, McpCheckReport, McpListReport, McpManifest, McpProbeResult, McpServerConfig,
    McpServerHealth, McpServerSummary, McpSyncReport, McpTargetStatus, McpTargetSyncState,
    McpTransport,
};

pub(crate) fn path_to_slash_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CheckMcpOptions {
    pub probe: bool,
    pub probe_options: ProbeOptions,
}

#[derive(Debug, Clone)]
pub struct MutateMcpResult {
    pub name: String,
    pub scope: InstallScope,
    pub warnings: Vec<String>,
    pub sync_report: Option<McpSyncReport>,
}

/// Lists configured MCP servers in `workspace_dir` (`mcp-cli.toml`) with redacted secrets,
/// static health status, and per-client sync status.
pub fn list_mcps(workspace_dir: &Path, scope: InstallScope) -> Result<McpListReport> {
    list_mcps_with_roots(workspace_dir, scope, &McpClientRoots::from_env())
}

pub fn list_mcps_with_roots(
    workspace_dir: &Path,
    scope: InstallScope,
    roots: &McpClientRoots,
) -> Result<McpListReport> {
    let manifest_path = get_mcp_manifest_path(workspace_dir);
    let manifest = read_mcp_manifest(workspace_dir)?.unwrap_or_default();
    let default_targets = effective_default_targets(Some(&manifest), scope, workspace_dir, roots);
    let target_statuses = inspect_client_targets(workspace_dir, scope, &manifest, roots)?;

    let mut servers = Vec::with_capacity(manifest.servers.len());
    for (name, cfg) in &manifest.servers {
        let targets = target_statuses.get(name).cloned().unwrap_or_default();
        servers.push(build_server_summary(
            name,
            cfg,
            scope,
            workspace_dir,
            targets,
            None,
        ));
    }

    Ok(McpListReport {
        scope,
        manifest_path: path_to_slash_string(&manifest_path),
        default_targets,
        servers,
    })
}

/// Validates all configured MCP servers in `workspace_dir`, optionally running live
/// JSON-RPC `initialize` + `tools/list` probes.
pub fn check_mcps(
    workspace_dir: &Path,
    scope: InstallScope,
    options: CheckMcpOptions,
) -> Result<McpCheckReport> {
    check_mcps_with_roots(workspace_dir, scope, options, &McpClientRoots::from_env())
}

pub fn check_mcps_with_roots(
    workspace_dir: &Path,
    scope: InstallScope,
    options: CheckMcpOptions,
    roots: &McpClientRoots,
) -> Result<McpCheckReport> {
    let manifest_path = get_mcp_manifest_path(workspace_dir);
    let manifest = read_mcp_manifest(workspace_dir)?.unwrap_or_default();
    let target_statuses = inspect_client_targets(workspace_dir, scope, &manifest, roots)?;

    let mut servers = Vec::with_capacity(manifest.servers.len());
    let mut warnings = Vec::new();
    let mut all_ok = true;

    for (name, cfg) in &manifest.servers {
        let targets = target_statuses.get(name).cloned().unwrap_or_default();
        let probe = if options.probe && cfg.enabled {
            Some(probe_mcp_server(
                name,
                cfg,
                workspace_dir,
                options.probe_options,
            ))
        } else {
            None
        };
        let summary = build_server_summary(name, cfg, scope, workspace_dir, targets, probe);
        if !matches!(
            summary.health,
            McpServerHealth::Ok | McpServerHealth::Disabled
        ) {
            all_ok = false;
        }
        for w in &summary.warnings {
            warnings.push(format!("{name}: {w}"));
        }
        servers.push(summary);
    }

    Ok(McpCheckReport {
        ok: all_ok,
        scope,
        manifest_path: path_to_slash_string(&manifest_path),
        servers,
        warnings,
    })
}

/// Syncs configured MCP servers in `workspace_dir` into target coding-agent client configs.
pub fn sync_mcps(
    workspace_dir: &Path,
    scope: InstallScope,
    options: SyncMcpOptions,
) -> Result<McpSyncReport> {
    sync_mcps_with_roots(workspace_dir, scope, &McpClientRoots::from_env(), options)
}

/// Adds a new MCP server to `mcp-cli.toml` and optionally syncs target clients.
pub fn add_mcp(
    workspace_dir: &Path,
    scope: InstallScope,
    name: &str,
    cfg: McpServerConfig,
    auto_sync: bool,
) -> Result<MutateMcpResult> {
    add_mcp_with_roots(
        workspace_dir,
        scope,
        name,
        cfg,
        auto_sync,
        &McpClientRoots::from_env(),
    )
}

pub fn add_mcp_with_roots(
    workspace_dir: &Path,
    scope: InstallScope,
    name: &str,
    cfg: McpServerConfig,
    auto_sync: bool,
    roots: &McpClientRoots,
) -> Result<MutateMcpResult> {
    validate_mcp_server(name, &cfg)?;
    let mut manifest = read_mcp_manifest(workspace_dir)?.unwrap_or_default();

    if manifest.servers.contains_key(name) {
        return Err(McpError::McpServerAlreadyExists {
            name: name.to_string(),
        });
    }
    let norm = normalized_mcp_name(name);
    if let Some(existing) = manifest
        .servers
        .keys()
        .find(|k| normalized_mcp_name(k) == norm)
    {
        return Err(McpError::McpServerNameCollision {
            name: name.to_string(),
            existing: existing.clone(),
        });
    }

    let (_, mut warnings) = redact_map(&cfg.env, false);
    let (_, header_warnings) = redact_map(&cfg.headers, true);
    warnings.extend(header_warnings);

    if auto_sync {
        validate_amp_autosync(name, &cfg, &manifest)?;
    }
    manifest.servers.insert(name.to_string(), cfg);
    write_mcp_manifest(workspace_dir, &manifest)?;

    let sync_report = if auto_sync {
        Some(sync_mcps_with_roots(
            workspace_dir,
            scope,
            roots,
            SyncMcpOptions::default(),
        )?)
    } else {
        None
    };

    Ok(MutateMcpResult {
        name: name.to_string(),
        scope,
        warnings,
        sync_report,
    })
}

/// Updates an existing MCP server (supporting optional rename) and optionally syncs target clients.
pub fn update_mcp(
    workspace_dir: &Path,
    scope: InstallScope,
    original_name: &str,
    new_name: &str,
    cfg: McpServerConfig,
    auto_sync: bool,
) -> Result<MutateMcpResult> {
    update_mcp_with_roots(
        workspace_dir,
        scope,
        original_name,
        new_name,
        cfg,
        auto_sync,
        &McpClientRoots::from_env(),
    )
}

pub fn update_mcp_with_roots(
    workspace_dir: &Path,
    scope: InstallScope,
    original_name: &str,
    new_name: &str,
    cfg: McpServerConfig,
    auto_sync: bool,
    roots: &McpClientRoots,
) -> Result<MutateMcpResult> {
    validate_mcp_server(new_name, &cfg)?;
    let mut manifest = read_mcp_manifest(workspace_dir)?.unwrap_or_default();
    if !manifest.servers.contains_key(original_name) {
        return Err(McpError::McpServerNotFound {
            name: original_name.to_string(),
        });
    }

    if new_name != original_name {
        if manifest.servers.contains_key(new_name) {
            return Err(McpError::McpServerAlreadyExists {
                name: new_name.to_string(),
            });
        }
        let norm = normalized_mcp_name(new_name);
        if let Some(existing) = manifest
            .servers
            .keys()
            .find(|k| k.as_str() != original_name && normalized_mcp_name(k) == norm)
        {
            return Err(McpError::McpServerNameCollision {
                name: new_name.to_string(),
                existing: existing.clone(),
            });
        }
        manifest.servers.remove(original_name);
    }

    let (_, mut warnings) = redact_map(&cfg.env, false);
    let (_, header_warnings) = redact_map(&cfg.headers, true);
    warnings.extend(header_warnings);

    if auto_sync {
        validate_amp_autosync(new_name, &cfg, &manifest)?;
    }
    manifest.servers.insert(new_name.to_string(), cfg);
    write_mcp_manifest(workspace_dir, &manifest)?;

    let sync_report = if auto_sync {
        Some(sync_mcps_with_roots(
            workspace_dir,
            scope,
            roots,
            SyncMcpOptions::default(),
        )?)
    } else {
        None
    };

    Ok(MutateMcpResult {
        name: new_name.to_string(),
        scope,
        warnings,
        sync_report,
    })
}

/// Removes an MCP server from `mcp-cli.toml` and optionally prunes managed client entries.
pub fn remove_mcp(
    workspace_dir: &Path,
    scope: InstallScope,
    name: &str,
    auto_sync: bool,
) -> Result<MutateMcpResult> {
    remove_mcp_with_roots(
        workspace_dir,
        scope,
        name,
        auto_sync,
        &McpClientRoots::from_env(),
    )
}

pub fn remove_mcp_with_roots(
    workspace_dir: &Path,
    scope: InstallScope,
    name: &str,
    auto_sync: bool,
    roots: &McpClientRoots,
) -> Result<MutateMcpResult> {
    let mut manifest = read_mcp_manifest(workspace_dir)?.unwrap_or_default();
    if manifest.servers.remove(name).is_none() {
        return Err(McpError::McpServerNotFound {
            name: name.to_string(),
        });
    }
    write_mcp_manifest(workspace_dir, &manifest)?;

    let sync_report = if auto_sync {
        Some(sync_mcps_with_roots(
            workspace_dir,
            scope,
            roots,
            SyncMcpOptions::default(),
        )?)
    } else {
        None
    };

    Ok(MutateMcpResult {
        name: name.to_string(),
        scope,
        warnings: Vec::new(),
        sync_report,
    })
}

/// Enables or disables a configured MCP server and optionally syncs target clients.
pub fn set_mcp_enabled(
    workspace_dir: &Path,
    scope: InstallScope,
    name: &str,
    enabled: bool,
    auto_sync: bool,
) -> Result<MutateMcpResult> {
    set_mcp_enabled_with_roots(
        workspace_dir,
        scope,
        name,
        enabled,
        auto_sync,
        &McpClientRoots::from_env(),
    )
}

pub fn set_mcp_enabled_with_roots(
    workspace_dir: &Path,
    scope: InstallScope,
    name: &str,
    enabled: bool,
    auto_sync: bool,
    roots: &McpClientRoots,
) -> Result<MutateMcpResult> {
    let mut manifest = read_mcp_manifest(workspace_dir)?.unwrap_or_default();
    let Some(server) = manifest.servers.get_mut(name) else {
        return Err(McpError::McpServerNotFound {
            name: name.to_string(),
        });
    };
    server.enabled = enabled;
    if auto_sync && let Some(server) = manifest.servers.get(name) {
        validate_amp_autosync(name, server, &manifest)?;
    }
    write_mcp_manifest(workspace_dir, &manifest)?;

    let sync_report = if auto_sync {
        Some(sync_mcps_with_roots(
            workspace_dir,
            scope,
            roots,
            SyncMcpOptions::default(),
        )?)
    } else {
        None
    };

    Ok(MutateMcpResult {
        name: name.to_string(),
        scope,
        warnings: Vec::new(),
        sync_report,
    })
}

/// Loads raw server configs keyed by name for editing in the TUI.
pub fn load_mcp_manifest_or_default(workspace_dir: &Path) -> Result<McpManifest> {
    Ok(read_mcp_manifest(workspace_dir)?.unwrap_or_default())
}

fn build_server_summary(
    name: &str,
    cfg: &McpServerConfig,
    scope: InstallScope,
    workspace_dir: &Path,
    targets: Vec<McpTargetStatus>,
    probe: Option<McpProbeResult>,
) -> McpServerSummary {
    let validation = validate_mcp_server(name, cfg);
    let transport = validation
        .as_ref()
        .copied()
        .or_else(|_| {
            cfg.inferred_transport()
                .ok_or_else(|| McpError::McpInvalidServer {
                    name: name.to_string(),
                    reason: "unknown transport".to_string(),
                })
        })
        .unwrap_or(McpTransport::Stdio);

    let (redacted_env, mut warnings) = redact_map(&cfg.env, false);
    let (redacted_headers, header_warnings) = redact_map(&cfg.headers, true);
    warnings.extend(header_warnings);

    let env_vars = collect_env_var_statuses(cfg);

    let resolved_command = if transport == McpTransport::Stdio {
        cfg.command
            .as_deref()
            .and_then(|cmd| env::resolve_executable(cmd, workspace_dir))
            .map(|p| path_to_slash_string(&p))
    } else {
        None
    };

    let missing_binary = transport == McpTransport::Stdio && resolved_command.is_none();
    let missing_env = env_vars.iter().any(|v| !v.set);
    let has_drift_or_collision = targets.iter().any(|t| {
        matches!(
            t.state,
            McpTargetSyncState::Drifted | McpTargetSyncState::Collision
        )
    });
    let probe_failed = probe.as_ref().is_some_and(|p| !p.ok);

    let health = if !cfg.enabled {
        McpServerHealth::Disabled
    } else if validation.is_err() {
        McpServerHealth::InvalidConfig
    } else if missing_binary {
        McpServerHealth::MissingBinary
    } else if missing_env {
        McpServerHealth::MissingEnv
    } else if probe_failed {
        McpServerHealth::ProbeFailed
    } else if has_drift_or_collision {
        McpServerHealth::Drift
    } else {
        McpServerHealth::Ok
    };

    McpServerSummary {
        name: name.to_string(),
        scope,
        transport,
        enabled: cfg.enabled,
        description: cfg.description.clone(),
        command: cfg.command.clone(),
        args: cfg.args.clone(),
        cwd: cfg.cwd.clone(),
        resolved_command,
        url: cfg.url.clone(),
        env: redacted_env,
        headers: redacted_headers,
        env_vars,
        warnings,
        targets,
        health,
        probe,
    }
}

/// Parses repeatable `KEY=VALUE` flags into a map.
pub fn parse_key_value_pairs(
    flag: &str,
    items: &[String],
    sep: char,
) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    let expected = if sep == '=' {
        "KEY=VALUE"
    } else {
        "HEADER:VALUE"
    };
    for raw in items {
        let Some((k, v)) = raw.split_once(sep) else {
            return Err(McpError::McpInvalidFlag {
                flag: flag.to_string(),
                value: raw.clone(),
                expected: expected.to_string(),
            });
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(McpError::McpInvalidFlag {
                flag: flag.to_string(),
                value: raw.clone(),
                expected: expected.to_string(),
            });
        }
        map.insert(key.to_string(), v.trim().to_string());
    }
    Ok(map)
}
