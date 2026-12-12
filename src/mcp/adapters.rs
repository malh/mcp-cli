use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use sha2::{Digest, Sha256};
use strum::VariantArray;
use toml_edit::{Array, DocumentMut, Item, Table, Value as TomlValue, value};

use crate::env;
use crate::error::{McpError, Result};
use crate::mcp::amp_settings::{self, ProjectAmpSettings};
use crate::mcp::config::{
    dedup_clients, normalize_server, read_mcp_manifest, substitute_url_placeholders,
    validate_mcp_server,
};
use crate::mcp::path_to_slash_string;
use crate::mcp::redact::{
    convert_env_refs_to_opencode, is_amp_credential_ref, is_amp_sensitive_key,
};
use crate::mcp::types::{
    InstallScope, MCP_STATE_FILE, McpClient, McpManifest, McpServerConfig, McpSyncAction,
    McpSyncActionKind, McpSyncReport, McpTargetStatus, McpTargetSyncState, McpTransport,
};

const STATE_VERSION: u32 = 1;

/// Injectable user-level config directories so tests never touch real home configs.
#[derive(Debug, Clone)]
pub struct McpClientRoots {
    pub home_dir: PathBuf,
    pub xdg_config_home: PathBuf,
}

impl McpClientRoots {
    pub fn from_env() -> Self {
        Self {
            home_dir: env::HOME_DIR.clone(),
            xdg_config_home: env::XDG_CONFIG_HOME.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(root: &Path) -> Self {
        Self {
            home_dir: root.join("home"),
            xdg_config_home: root.join("home/.config"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SyncMcpOptions {
    pub targets: Vec<McpClient>,
    pub dry_run: bool,
    pub force: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct McpSyncState {
    #[serde(default = "default_state_version")]
    version: u32,
    #[serde(default)]
    managed: BTreeMap<String, BTreeMap<String, String>>,
}

impl McpSyncState {
    fn amp_identity_key(file_key: &str) -> String {
        // Keep this in `managed` so pre-Amp binaries preserve it when updating state.
        format!("{file_key}:identity")
    }

    fn matches_amp_identity(&self, file_key: &str, identity: Option<&str>) -> bool {
        identity.is_some_and(|identity| {
            self.managed
                .get(&Self::amp_identity_key(file_key))
                .and_then(|record| record.get("file"))
                .is_some_and(|saved| saved == identity)
        })
    }
}

fn default_state_version() -> u32 {
    STATE_VERSION
}

pub(crate) fn state_file_path(workspace_dir: &Path, scope: InstallScope) -> PathBuf {
    match scope {
        InstallScope::Project => workspace_dir.join(".agents").join(MCP_STATE_FILE),
        InstallScope::Global => workspace_dir.join(MCP_STATE_FILE),
    }
}

fn read_sync_state(workspace_dir: &Path, scope: InstallScope) -> Result<McpSyncState> {
    let path = state_file_path(workspace_dir, scope);
    if !path.exists() {
        return Ok(McpSyncState {
            version: STATE_VERSION,
            ..McpSyncState::default()
        });
    }
    let content = xx::file::read_to_string(&path)?;
    let state: McpSyncState =
        serde_json::from_str(&content).map_err(|e| McpError::McpClientJson {
            path,
            reason: e.to_string(),
        })?;
    Ok(state)
}

fn write_sync_state(workspace_dir: &Path, scope: InstallScope, state: &McpSyncState) -> Result<()> {
    let path = state_file_path(workspace_dir, scope);
    if state.managed.is_empty() && !path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        xx::file::mkdirp(parent)?;
    }
    let mut rendered = serde_json::to_string_pretty(state)?;
    rendered.push('\n');
    xx::file::write(&path, rendered)?;
    Ok(())
}

/// Resolves the on-disk config path for a coding-agent client in the given scope.
pub fn resolve_client_config_path(
    client: McpClient,
    scope: InstallScope,
    workspace_dir: &Path,
    roots: &McpClientRoots,
) -> Option<PathBuf> {
    match (client, scope) {
        (McpClient::Claude, InstallScope::Project) => Some(workspace_dir.join(".mcp.json")),
        (McpClient::Claude, InstallScope::Global) => Some(roots.home_dir.join(".claude.json")),
        (McpClient::Cursor, InstallScope::Project) => Some(workspace_dir.join(".cursor/mcp.json")),
        (McpClient::Cursor, InstallScope::Global) => Some(roots.home_dir.join(".cursor/mcp.json")),
        (McpClient::Pi, InstallScope::Project) => Some(workspace_dir.join(".pi/mcp.json")),
        (McpClient::Pi, InstallScope::Global) => Some(roots.home_dir.join(".pi/agent/mcp.json")),
        (McpClient::Codex, InstallScope::Project) => Some(workspace_dir.join(".codex/config.toml")),
        (McpClient::Codex, InstallScope::Global) => Some(roots.home_dir.join(".codex/config.toml")),
        (McpClient::Opencode, InstallScope::Project) => Some(workspace_dir.join("opencode.json")),
        (McpClient::Opencode, InstallScope::Global) => {
            Some(roots.xdg_config_home.join("opencode/opencode.json"))
        }
        (McpClient::Vscode, InstallScope::Project) => Some(workspace_dir.join(".vscode/mcp.json")),
        (McpClient::Vscode, InstallScope::Global) => None,
        (McpClient::Antigravity, InstallScope::Project) => {
            Some(workspace_dir.join(".agents/mcp_config.json"))
        }
        (McpClient::Antigravity, InstallScope::Global) => {
            Some(roots.home_dir.join(".gemini/config/mcp_config.json"))
        }
        (McpClient::Amp, InstallScope::Project) => Some(workspace_dir.join(".amp/settings.json")),
        (McpClient::Amp, InstallScope::Global) => {
            Some(roots.xdg_config_home.join("amp/settings.json"))
        }
    }
}

/// Auto-detects coding-agent clients that already have a config file or directory in `scope`.
pub fn detect_present_clients(
    scope: InstallScope,
    workspace_dir: &Path,
    roots: &McpClientRoots,
) -> Vec<McpClient> {
    let mut detected = Vec::new();
    for &client in McpClient::VARIANTS {
        if !client.supports_scope(scope) {
            continue;
        }
        let present = match (client, scope) {
            (McpClient::Claude, InstallScope::Project) => {
                workspace_dir.join(".mcp.json").exists() || workspace_dir.join(".claude").is_dir()
            }
            (McpClient::Claude, InstallScope::Global) => {
                roots.home_dir.join(".claude.json").exists()
                    || roots.home_dir.join(".claude").is_dir()
            }
            (McpClient::Cursor, InstallScope::Project) => workspace_dir.join(".cursor").is_dir(),
            (McpClient::Cursor, InstallScope::Global) => roots.home_dir.join(".cursor").is_dir(),
            (McpClient::Pi, InstallScope::Project) => workspace_dir.join(".pi").is_dir(),
            (McpClient::Pi, InstallScope::Global) => roots.home_dir.join(".pi").is_dir(),
            (McpClient::Codex, InstallScope::Project) => workspace_dir.join(".codex").is_dir(),
            (McpClient::Codex, InstallScope::Global) => roots.home_dir.join(".codex").is_dir(),
            (McpClient::Opencode, InstallScope::Project) => {
                workspace_dir.join("opencode.json").exists()
                    || workspace_dir.join(".opencode").is_dir()
            }
            (McpClient::Opencode, InstallScope::Global) => {
                roots.xdg_config_home.join("opencode").is_dir()
            }
            (McpClient::Vscode, InstallScope::Project) => workspace_dir.join(".vscode").is_dir(),
            (McpClient::Vscode, InstallScope::Global) => false,
            (McpClient::Antigravity, InstallScope::Project) => {
                workspace_dir.join(".agents").is_dir()
            }
            (McpClient::Antigravity, InstallScope::Global) => {
                roots.home_dir.join(".gemini/config").is_dir()
                    || roots.home_dir.join(".gemini/antigravity-cli").is_dir()
                    || roots.home_dir.join(".gemini/antigravity").is_dir()
            }
            (McpClient::Amp, _) => resolve_client_config_path(client, scope, workspace_dir, roots)
                .is_some_and(|path| path.is_file() || path.with_extension("jsonc").is_file()),
        };
        if present {
            detected.push(client);
        }
    }
    detected
}

/// Computes the effective default targets for a scope from `mcp-cli.toml` or auto-detection.
pub(crate) fn effective_default_targets(
    manifest: Option<&McpManifest>,
    scope: InstallScope,
    workspace_dir: &Path,
    roots: &McpClientRoots,
) -> Vec<McpClient> {
    if let Some(m) = manifest
        && !m.targets.is_empty()
    {
        return dedup_clients(&m.targets);
    }
    // A pre-existing Amp settings file is not permission to sync inherited servers into it.
    detect_present_clients(scope, workspace_dir, roots)
        .into_iter()
        .filter(|&client| client != McpClient::Amp)
        .collect()
}

fn server_targets(cfg: &McpServerConfig, defaults: &[McpClient]) -> Vec<McpClient> {
    match &cfg.targets {
        Some(t) if !t.is_empty() => dedup_clients(t),
        _ => defaults.to_vec(),
    }
}

fn hash_json_value(val: &JsonValue) -> String {
    let serialized = serde_json::to_string(val).unwrap_or_default();
    let digest = Sha256::digest(serialized.as_bytes());
    hex::encode(digest)
}

fn config_file_key(path: &Path) -> String {
    path_to_slash_string(path)
}

fn amp_file_key(path: &Path) -> String {
    // Treat Amp's JSON section as a separate ownership namespace even when another
    // adapter shares the file. Preserve OS path bytes rather than normalizing them.
    format!("amp:{}", hex::encode(path.as_os_str().as_encoded_bytes()))
}

fn managed_file_key(client: McpClient, path: &Path, scope: InstallScope) -> Result<String> {
    match (client, scope) {
        (McpClient::Amp, InstallScope::Global) => {
            amp_settings::global_destination(path).map(|destination| amp_file_key(&destination))
        }
        (McpClient::Amp, InstallScope::Project) => Ok(amp_file_key(path)),
        _ => Ok(config_file_key(path)),
    }
}

fn json_section_key(client: McpClient) -> &'static str {
    match client {
        McpClient::Claude | McpClient::Cursor | McpClient::Pi | McpClient::Antigravity => {
            "mcpServers"
        }
        McpClient::Opencode => "mcp",
        McpClient::Vscode => "servers",
        McpClient::Codex => "mcp_servers",
        McpClient::Amp => "amp.mcpServers",
    }
}

pub(super) fn validate_amp_autosync(
    name: &str,
    cfg: &McpServerConfig,
    manifest: &McpManifest,
) -> Result<()> {
    // Amp is never an auto-detected default; only the manifest can opt into it here.
    if cfg.enabled && server_targets(cfg, &manifest.targets).contains(&McpClient::Amp) {
        let cfg = normalize_server(cfg);
        check_amp_server(name, &cfg, validate_mcp_server(name, &cfg)?)?;
    }
    Ok(())
}

fn check_amp_server(name: &str, cfg: &McpServerConfig, transport: McpTransport) -> Result<()> {
    let is_header = transport != McpTransport::Stdio;
    if !is_header && cfg.cwd.is_some() {
        return Err(McpError::AmpUnsupportedCwd {
            server: name.into(),
        });
    }
    if is_header && let Some(url) = &cfg.url {
        // A literal password can match one marker, but cannot follow both substitutions.
        // Equal-length markers keep validation linear even with many placeholders.
        let normalized = url.replace(['\t', '\r', '\n'], "");
        let parse = |marker| {
            let probe = substitute_url_placeholders(&normalized, |placeholder| {
                if is_amp_credential_ref(placeholder, false) {
                    marker
                } else {
                    "invalid-placeholder"
                }
            });
            url::Url::parse(&probe).map_err(|err| McpError::McpInvalidServer {
                name: name.into(),
                reason: format!("invalid URL: {err}"),
            })
        };
        const FIRST: &str = "amp-env-reference-a";
        const SECOND: &str = "amp-env-reference-b";
        let first = parse(FIRST)?;
        let second = parse(SECOND)?;
        if let Some(password) = first.password()
            && (password != FIRST || second.password() != Some(SECOND))
        {
            return Err(McpError::AmpLiteralCredential {
                server: name.into(),
                key: "URL password".into(),
            });
        }
        for ((key, value), (second_key, second_value)) in
            first.query_pairs().zip(second.query_pairs())
        {
            if (is_amp_sensitive_key(&key) || is_amp_sensitive_key(&second_key))
                && !value.is_empty()
                && (value != FIRST || second_value != SECOND)
            {
                return Err(McpError::AmpLiteralCredential {
                    server: name.into(),
                    key: "URL query parameter".into(),
                });
            }
        }
    }
    let values = if is_header { &cfg.headers } else { &cfg.env };
    for (key, value) in values {
        if is_amp_sensitive_key(key) && !is_amp_credential_ref(value, is_header) {
            return Err(McpError::AmpLiteralCredential {
                server: name.into(),
                key: key.clone(),
            });
        }
    }
    Ok(())
}

fn render_json_entry(
    client: McpClient,
    cfg: &McpServerConfig,
    transport: McpTransport,
) -> Option<JsonValue> {
    if !client.supports_transport(transport) {
        return None;
    }

    let mut obj = JsonMap::new();
    match client {
        McpClient::Claude => match transport {
            McpTransport::Stdio => {
                if let Some(cmd) = &cfg.command {
                    obj.insert("command".to_string(), JsonValue::String(cmd.clone()));
                }
                if !cfg.args.is_empty() {
                    obj.insert(
                        "args".to_string(),
                        JsonValue::Array(
                            cfg.args
                                .iter()
                                .map(|a| JsonValue::String(a.clone()))
                                .collect(),
                        ),
                    );
                }
                if let Some(cwd) = &cfg.cwd {
                    obj.insert("cwd".to_string(), JsonValue::String(cwd.clone()));
                }
                if !cfg.env.is_empty() {
                    obj.insert("env".to_string(), string_map_to_json(&cfg.env, false));
                }
            }
            McpTransport::Http | McpTransport::Sse => {
                obj.insert(
                    "type".to_string(),
                    JsonValue::String(transport.label().to_string()),
                );
                if let Some(url) = &cfg.url {
                    obj.insert("url".to_string(), JsonValue::String(url.clone()));
                }
                if !cfg.headers.is_empty() {
                    obj.insert(
                        "headers".to_string(),
                        string_map_to_json(&cfg.headers, false),
                    );
                }
            }
        },
        McpClient::Cursor => match transport {
            McpTransport::Stdio => {
                if let Some(cmd) = &cfg.command {
                    obj.insert("command".to_string(), JsonValue::String(cmd.clone()));
                }
                if !cfg.args.is_empty() {
                    obj.insert(
                        "args".to_string(),
                        JsonValue::Array(
                            cfg.args
                                .iter()
                                .map(|a| JsonValue::String(a.clone()))
                                .collect(),
                        ),
                    );
                }
                if let Some(cwd) = &cfg.cwd {
                    obj.insert("cwd".to_string(), JsonValue::String(cwd.clone()));
                }
                if !cfg.env.is_empty() {
                    obj.insert("env".to_string(), string_map_to_json(&cfg.env, false));
                }
            }
            McpTransport::Http | McpTransport::Sse => {
                if transport == McpTransport::Sse {
                    obj.insert("type".to_string(), JsonValue::String("sse".to_string()));
                }
                if let Some(url) = &cfg.url {
                    obj.insert("url".to_string(), JsonValue::String(url.clone()));
                }
                if !cfg.headers.is_empty() {
                    obj.insert(
                        "headers".to_string(),
                        string_map_to_json(&cfg.headers, false),
                    );
                }
            }
        },
        McpClient::Pi => match transport {
            McpTransport::Stdio => {
                if let Some(cmd) = &cfg.command {
                    obj.insert("command".to_string(), JsonValue::String(cmd.clone()));
                }
                if !cfg.args.is_empty() {
                    obj.insert(
                        "args".to_string(),
                        JsonValue::Array(
                            cfg.args
                                .iter()
                                .map(|a| JsonValue::String(a.clone()))
                                .collect(),
                        ),
                    );
                }
                if let Some(cwd) = &cfg.cwd {
                    obj.insert("cwd".to_string(), JsonValue::String(cwd.clone()));
                }
                if !cfg.env.is_empty() {
                    obj.insert("env".to_string(), string_map_to_json(&cfg.env, false));
                }
                if let Some(desc) = &cfg.description {
                    obj.insert("description".to_string(), JsonValue::String(desc.clone()));
                }
            }
            McpTransport::Http => {
                if let Some(url) = &cfg.url {
                    obj.insert("url".to_string(), JsonValue::String(url.clone()));
                }
                if !cfg.headers.is_empty() {
                    obj.insert(
                        "headers".to_string(),
                        string_map_to_json(&cfg.headers, false),
                    );
                }
                if let Some(desc) = &cfg.description {
                    obj.insert("description".to_string(), JsonValue::String(desc.clone()));
                }
            }
            McpTransport::Sse => return None,
        },
        McpClient::Opencode => match transport {
            McpTransport::Stdio => {
                obj.insert("type".to_string(), JsonValue::String("local".to_string()));
                let mut cmd_vec = Vec::with_capacity(1 + cfg.args.len());
                if let Some(cmd) = &cfg.command {
                    cmd_vec.push(JsonValue::String(cmd.clone()));
                }
                for a in &cfg.args {
                    cmd_vec.push(JsonValue::String(convert_env_refs_to_opencode(a)));
                }
                obj.insert("command".to_string(), JsonValue::Array(cmd_vec));
                if !cfg.env.is_empty() {
                    obj.insert(
                        "environment".to_string(),
                        string_map_to_json(&cfg.env, true),
                    );
                }
                obj.insert("enabled".to_string(), JsonValue::Bool(true));
            }
            McpTransport::Http | McpTransport::Sse => {
                obj.insert("type".to_string(), JsonValue::String("remote".to_string()));
                if let Some(url) = &cfg.url {
                    obj.insert(
                        "url".to_string(),
                        JsonValue::String(convert_env_refs_to_opencode(url)),
                    );
                }
                if !cfg.headers.is_empty() {
                    obj.insert(
                        "headers".to_string(),
                        string_map_to_json(&cfg.headers, true),
                    );
                }
                obj.insert("enabled".to_string(), JsonValue::Bool(true));
            }
        },
        McpClient::Vscode => match transport {
            McpTransport::Stdio => {
                obj.insert("type".to_string(), JsonValue::String("stdio".to_string()));
                if let Some(cmd) = &cfg.command {
                    obj.insert("command".to_string(), JsonValue::String(cmd.clone()));
                }
                if !cfg.args.is_empty() {
                    obj.insert(
                        "args".to_string(),
                        JsonValue::Array(
                            cfg.args
                                .iter()
                                .map(|a| JsonValue::String(a.clone()))
                                .collect(),
                        ),
                    );
                }
                if let Some(cwd) = &cfg.cwd {
                    obj.insert("cwd".to_string(), JsonValue::String(cwd.clone()));
                }
                if !cfg.env.is_empty() {
                    obj.insert("env".to_string(), string_map_to_json(&cfg.env, false));
                }
            }
            McpTransport::Http | McpTransport::Sse => {
                obj.insert(
                    "type".to_string(),
                    JsonValue::String(transport.label().to_string()),
                );
                if let Some(url) = &cfg.url {
                    obj.insert("url".to_string(), JsonValue::String(url.clone()));
                }
                if !cfg.headers.is_empty() {
                    obj.insert(
                        "headers".to_string(),
                        string_map_to_json(&cfg.headers, false),
                    );
                }
            }
        },
        McpClient::Antigravity => match transport {
            McpTransport::Stdio => {
                if let Some(cmd) = &cfg.command {
                    obj.insert("command".to_string(), JsonValue::String(cmd.clone()));
                }
                if !cfg.args.is_empty() {
                    obj.insert(
                        "args".to_string(),
                        JsonValue::Array(
                            cfg.args
                                .iter()
                                .map(|a| JsonValue::String(a.clone()))
                                .collect(),
                        ),
                    );
                }
                if let Some(cwd) = &cfg.cwd {
                    obj.insert("cwd".to_string(), JsonValue::String(cwd.clone()));
                }
                if !cfg.env.is_empty() {
                    obj.insert("env".to_string(), string_map_to_json(&cfg.env, false));
                }
            }
            McpTransport::Http => {
                if let Some(url) = &cfg.url {
                    obj.insert("url".to_string(), JsonValue::String(url.clone()));
                }
                if !cfg.headers.is_empty() {
                    obj.insert(
                        "headers".to_string(),
                        string_map_to_json(&cfg.headers, false),
                    );
                }
            }
            McpTransport::Sse => return None,
        },
        McpClient::Amp => match transport {
            McpTransport::Stdio => {
                if let Some(cmd) = &cfg.command {
                    obj.insert("command".to_string(), JsonValue::String(cmd.clone()));
                }
                if !cfg.args.is_empty() {
                    obj.insert(
                        "args".to_string(),
                        JsonValue::Array(
                            cfg.args
                                .iter()
                                .map(|a| JsonValue::String(a.clone()))
                                .collect(),
                        ),
                    );
                }
                if !cfg.env.is_empty() {
                    obj.insert("env".to_string(), string_map_to_json(&cfg.env, false));
                }
            }
            McpTransport::Http | McpTransport::Sse => {
                if transport == McpTransport::Sse {
                    obj.insert(
                        "transport".to_string(),
                        JsonValue::String("sse".to_string()),
                    );
                }
                if let Some(url) = &cfg.url {
                    obj.insert("url".to_string(), JsonValue::String(url.clone()));
                }
                if !cfg.headers.is_empty() {
                    obj.insert(
                        "headers".to_string(),
                        string_map_to_json(&cfg.headers, false),
                    );
                }
            }
        },
        McpClient::Codex => {
            // Canonical JSON shape mirroring the Codex TOML `[mcp_servers.<name>]` table.
            match transport {
                McpTransport::Stdio => {
                    if let Some(cmd) = &cfg.command {
                        obj.insert("command".to_string(), JsonValue::String(cmd.clone()));
                    }
                    if !cfg.args.is_empty() {
                        obj.insert(
                            "args".to_string(),
                            JsonValue::Array(
                                cfg.args
                                    .iter()
                                    .map(|a| JsonValue::String(a.clone()))
                                    .collect(),
                            ),
                        );
                    }
                    if let Some(cwd) = &cfg.cwd {
                        obj.insert("cwd".to_string(), JsonValue::String(cwd.clone()));
                    }
                    if !cfg.env.is_empty() {
                        obj.insert("env".to_string(), string_map_to_json(&cfg.env, false));
                    }
                }
                McpTransport::Http | McpTransport::Sse => {
                    if let Some(url) = &cfg.url {
                        obj.insert("url".to_string(), JsonValue::String(url.clone()));
                    }
                    if !cfg.headers.is_empty() {
                        obj.insert(
                            "http_headers".to_string(),
                            string_map_to_json(&cfg.headers, false),
                        );
                    }
                }
            }
        }
    }
    Some(JsonValue::Object(obj))
}

fn string_map_to_json(map: &BTreeMap<String, String>, opencode_env: bool) -> JsonValue {
    let mut obj = JsonMap::new();
    for (k, v) in map {
        let rendered = if opencode_env {
            convert_env_refs_to_opencode(v)
        } else {
            v.clone()
        };
        obj.insert(k.clone(), JsonValue::String(rendered));
    }
    JsonValue::Object(obj)
}

fn json_to_codex_table(val: &JsonValue) -> Table {
    let mut table = Table::new();
    let Some(obj) = val.as_object() else {
        return table;
    };
    for (k, v) in obj {
        match v {
            JsonValue::String(s) => {
                table[k.as_str()] = value(s.as_str());
            }
            JsonValue::Bool(b) => {
                table[k.as_str()] = value(*b);
            }
            JsonValue::Array(items) => {
                let mut arr = Array::new();
                for item in items {
                    if let Some(s) = item.as_str() {
                        arr.push(s);
                    }
                }
                table[k.as_str()] = value(arr);
            }
            JsonValue::Object(map) => {
                let mut sub = Table::new();
                for (sk, sv) in map {
                    if let Some(s) = sv.as_str() {
                        sub[sk.as_str()] = value(s);
                    }
                }
                table[k.as_str()] = Item::Table(sub);
            }
            _ => {}
        }
    }
    table
}

fn toml_item_to_json(item: &Item) -> JsonValue {
    match item {
        Item::Value(v) => toml_value_to_json(v),
        Item::Table(t) => {
            let mut obj = JsonMap::new();
            for (k, v) in t {
                obj.insert(k.to_string(), toml_item_to_json(v));
            }
            JsonValue::Object(obj)
        }
        Item::ArrayOfTables(arr) => JsonValue::Array(
            arr.iter()
                .map(|t| {
                    let mut obj = JsonMap::new();
                    for (k, v) in t {
                        obj.insert(k.to_string(), toml_item_to_json(v));
                    }
                    JsonValue::Object(obj)
                })
                .collect(),
        ),
        Item::None => JsonValue::Null,
    }
}

fn toml_value_to_json(v: &TomlValue) -> JsonValue {
    match v {
        TomlValue::String(s) => JsonValue::String(s.value().clone()),
        TomlValue::Integer(i) => JsonValue::Number((*i.value()).into()),
        TomlValue::Float(f) => serde_json::Number::from_f64(*f.value())
            .map(JsonValue::Number)
            .unwrap_or(JsonValue::Null),
        TomlValue::Boolean(b) => JsonValue::Bool(*b.value()),
        TomlValue::Datetime(dt) => JsonValue::String(dt.value().to_string()),
        TomlValue::Array(arr) => JsonValue::Array(arr.iter().map(toml_value_to_json).collect()),
        TomlValue::InlineTable(tbl) => {
            let mut obj = JsonMap::new();
            for (k, val) in tbl {
                obj.insert(k.to_string(), toml_value_to_json(val));
            }
            JsonValue::Object(obj)
        }
    }
}

enum ClientDocument {
    Json {
        value: JsonValue,
        snapshot: Option<amp_settings::Snapshot>,
        project_amp: Option<ProjectAmpSettings>,
        global_amp: Option<PathBuf>,
    },
    Toml(DocumentMut),
}

impl ClientDocument {
    fn load(client: McpClient, path: &Path, scope: InstallScope, workspace: &Path) -> Result<Self> {
        let project_amp = (client == McpClient::Amp && scope == InstallScope::Project)
            .then(|| ProjectAmpSettings::open(workspace))
            .transpose()?;
        let global_amp = (client == McpClient::Amp && scope == InstallScope::Global)
            .then(|| amp_settings::global_destination(path))
            .transpose()?;
        let snapshot = if let Some(project) = &project_amp {
            project.read()?
        } else if let Some(destination) = &global_amp {
            amp_settings::read_global(path, destination)?
        } else {
            None
        };
        let raw;
        let text = if client == McpClient::Amp {
            snapshot
                .as_ref()
                .map_or("", |snapshot| snapshot.raw.as_str())
        } else if path.exists() {
            raw = xx::file::read_to_string(path)?;
            &raw
        } else {
            ""
        };
        if client == McpClient::Codex {
            let doc = text
                .parse()
                .map_err(|e| McpError::toml_edit(path, text, e))?;
            return Ok(Self::Toml(doc));
        }
        let value: JsonValue = if text.trim().is_empty() {
            JsonValue::Object(JsonMap::new())
        } else {
            serde_json::from_str(text).map_err(|e| McpError::McpClientJson {
                path: path.to_path_buf(),
                reason: e.to_string(),
            })?
        };
        if !value.is_object() {
            return Err(McpError::McpClientJson {
                path: path.to_path_buf(),
                reason: "top-level JSON value must be an object".to_string(),
            });
        }
        Ok(Self::Json {
            value,
            snapshot,
            project_amp,
            global_amp,
        })
    }

    fn file_key(&self, path: &Path) -> String {
        match self {
            Self::Json {
                global_amp: Some(destination),
                ..
            } => amp_file_key(destination),
            Self::Json {
                project_amp: Some(_),
                ..
            } => amp_file_key(path),
            _ => config_file_key(path),
        }
    }

    fn amp_identity(&self) -> Option<&str> {
        match self {
            Self::Json {
                snapshot: Some(snapshot),
                ..
            } => Some(&snapshot.identity),
            _ => None,
        }
    }

    fn get_entry_hash(&self, client: McpClient, server: &str) -> Option<String> {
        let sec = json_section_key(client);
        match self {
            Self::Json { value, .. } => value
                .as_object()
                .and_then(|o| o.get(sec))
                .and_then(JsonValue::as_object)
                .and_then(|m| m.get(server))
                .map(hash_json_value),
            Self::Toml(doc) => doc
                .get(sec)
                .and_then(Item::as_table)
                .and_then(|t| t.get(server))
                .map(|item| hash_json_value(&toml_item_to_json(item))),
        }
    }

    fn set_entry(&mut self, client: McpClient, server: &str, entry: JsonValue) {
        let sec = json_section_key(client);
        match self {
            Self::Json { value, .. } => {
                if let Some(root) = value.as_object_mut() {
                    let section = root
                        .entry(sec.to_string())
                        .or_insert_with(|| JsonValue::Object(JsonMap::new()));
                    if !section.is_object() {
                        *section = JsonValue::Object(JsonMap::new());
                    }
                    if let Some(map) = section.as_object_mut() {
                        map.insert(server.to_string(), entry);
                    }
                }
            }
            Self::Toml(doc) => {
                if !doc.get(sec).is_some_and(Item::is_table) {
                    let mut tbl = Table::new();
                    tbl.set_implicit(true);
                    doc[sec] = Item::Table(tbl);
                }
                if let Some(tbl) = doc.get_mut(sec).and_then(Item::as_table_mut) {
                    tbl[server] = Item::Table(json_to_codex_table(&entry));
                }
            }
        }
    }

    fn remove_entry(&mut self, client: McpClient, server: &str) -> bool {
        let sec = json_section_key(client);
        match self {
            Self::Json { value, .. } => value
                .as_object_mut()
                .and_then(|root| root.get_mut(sec))
                .and_then(JsonValue::as_object_mut)
                .is_some_and(|map| map.remove(server).is_some()),
            Self::Toml(doc) => doc
                .get_mut(sec)
                .and_then(Item::as_table_mut)
                .is_some_and(|tbl| tbl.remove(server).is_some()),
        }
    }

    fn save(&self, client: McpClient, path: &Path) -> Result<Option<String>> {
        let mut rendered = match self {
            Self::Json { value, .. } => serde_json::to_string_pretty(value)?,
            Self::Toml(doc) => doc.to_string(),
        };
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        if let Self::Json {
            snapshot,
            project_amp,
            global_amp,
            ..
        } = self
            && client == McpClient::Amp
        {
            if let Some(project) = project_amp {
                return project.save(snapshot.as_ref(), &rendered).map(Some);
            }
            if let Some(destination) = global_amp {
                return amp_settings::save_global(path, destination, snapshot.as_ref(), &rendered)
                    .map(Some);
            }
        }
        if let Some(parent) = path.parent() {
            xx::file::mkdirp(parent)?;
        }
        xx::file::write(path, rendered)?;
        Ok(None)
    }
}

/// Idempotently syncs declared MCP servers from `mcp-cli.toml` into target coding-agent configs.
/// Never overwrites or prunes unmanaged user entries; refuses drifted managed entries unless `--force`.
pub fn sync_mcps_with_roots(
    workspace_dir: &Path,
    scope: InstallScope,
    roots: &McpClientRoots,
    options: SyncMcpOptions,
) -> Result<McpSyncReport> {
    let manifest = read_mcp_manifest(workspace_dir)?.unwrap_or_default();
    let mut state = read_sync_state(workspace_dir, scope)?;
    let default_targets = effective_default_targets(Some(&manifest), scope, workspace_dir, roots);

    // Build the full set of clients we need to inspect:
    // explicit `--target` override (if provided), otherwise all referenced targets + previously managed clients.
    let explicit_filter: Option<BTreeSet<McpClient>> = if options.targets.is_empty() {
        None
    } else {
        Some(options.targets.iter().copied().collect())
    };

    let mut active_clients: BTreeSet<McpClient> = BTreeSet::new();
    if let Some(filter) = &explicit_filter {
        active_clients.extend(filter.iter().copied());
    } else {
        active_clients.extend(default_targets.iter().copied());
        for cfg in manifest.servers.values() {
            if let Some(ts) = &cfg.targets {
                active_clients.extend(ts.iter().copied());
            }
        }
        // Also include any client whose config path has previously managed entries so removals prune cleanly.
        for &client in McpClient::VARIANTS {
            if let Some(path) = resolve_client_config_path(client, scope, workspace_dir, roots)
                && let Ok(key) = managed_file_key(client, &path, scope)
                && state.managed.get(&key).is_some_and(|m| !m.is_empty())
            {
                active_clients.insert(client);
            }
        }
    }

    let mut warnings = Vec::new();
    let mut actions = Vec::new();
    let mut ok = true;

    if active_clients.is_empty() && !manifest.servers.is_empty() {
        warnings.push(
            "No target clients configured or detected; set `targets = [...]` in mcp-cli.toml or pass `--target <client>`"
                .to_string(),
        );
    }

    for &client in &active_clients {
        let Some(config_path) = resolve_client_config_path(client, scope, workspace_dir, roots)
        else {
            warnings.push(format!(
                "{} does not support {} scope; skipped",
                client.label(),
                scope
            ));
            continue;
        };

        let path_display = config_path.display().to_string();
        let mut desired_for_client: BTreeMap<String, (JsonValue, String)> = BTreeMap::new();
        let mut rejected = BTreeSet::new();
        for (name, cfg) in &manifest.servers {
            let targets_for_server = if explicit_filter.is_some() {
                vec![client]
            } else {
                server_targets(cfg, &default_targets)
            };
            if !targets_for_server.contains(&client) {
                continue;
            }
            if !cfg.enabled {
                continue;
            }
            let transport = validate_mcp_server(name, cfg)?;
            if client == McpClient::Amp
                && let Err(err) = check_amp_server(name, cfg, transport)
            {
                ok = false;
                rejected.insert(name.as_str());
                actions.push(McpSyncAction {
                    client,
                    path: path_display.clone(),
                    server: name.clone(),
                    action: McpSyncActionKind::Skipped,
                    detail: Some(err.to_string()),
                });
                continue;
            }
            let Some(rendered) = render_json_entry(client, cfg, transport) else {
                actions.push(McpSyncAction {
                    client,
                    path: path_display.clone(),
                    server: name.clone(),
                    action: McpSyncActionKind::Skipped,
                    detail: Some(format!(
                        "{} does not support `{}` transport",
                        client.label(),
                        transport
                    )),
                });
                continue;
            };
            let digest = hash_json_value(&rendered);
            desired_for_client.insert(name.clone(), (rendered, digest));
        }

        let file_key = match managed_file_key(client, &config_path, scope) {
            Ok(key) => key,
            Err(_)
                if explicit_filter.is_none()
                    && desired_for_client.is_empty()
                    && rejected.is_empty() =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut old_managed = state.managed.get(&file_key).cloned().unwrap_or_default();
        // A detected client with nothing to create or prune cannot block unrelated targets.
        if old_managed.is_empty() && (desired_for_client.is_empty() || !rejected.is_empty()) {
            continue;
        }
        let mut doc = ClientDocument::load(client, &config_path, scope, workspace_dir)?;
        if doc.file_key(&config_path) != file_key {
            return Err(McpError::AmpSettingsChanged { path: config_path });
        }
        let mut dirty = false;
        let stale_ownership = client == McpClient::Amp
            && !old_managed.is_empty()
            && !state.matches_amp_identity(&file_key, doc.amp_identity());
        let managed_map = state.managed.entry(file_key.clone()).or_default();
        if stale_ownership {
            warnings.push(format!("{path_display}: Amp settings file identity changed or was not recorded; previous entries will not be treated as managed"));
            managed_map.clear();
            old_managed.clear();
        }

        // 1. Prune servers we previously managed that are no longer desired for this client.
        let previously_managed: Vec<(String, String)> = managed_map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        for (server_name, prev_hash) in previously_managed {
            if desired_for_client.contains_key(&server_name)
                || rejected.contains(server_name.as_str())
            {
                continue;
            }
            let existing_hash = doc.get_entry_hash(client, &server_name);
            match existing_hash {
                None => {
                    managed_map.remove(&server_name);
                }
                Some(ref cur_hash) if *cur_hash == prev_hash || options.force => {
                    if !options.dry_run && doc.remove_entry(client, &server_name) {
                        dirty = true;
                    }
                    if !options.dry_run {
                        managed_map.remove(&server_name);
                    }
                    actions.push(McpSyncAction {
                        client,
                        path: path_display.clone(),
                        server: server_name,
                        action: McpSyncActionKind::Pruned,
                        detail: None,
                    });
                }
                Some(_) => {
                    ok = false;
                    actions.push(McpSyncAction {
                        client,
                        path: path_display.clone(),
                        server: server_name,
                        action: McpSyncActionKind::Drifted,
                        detail: Some(
                            "managed entry modified externally; pass --force to prune".to_string(),
                        ),
                    });
                }
            }
        }

        // Preserve independent updates to existing managed entries, but defer new entries
        // when any declaration is rejected.
        if !rejected.is_empty() {
            desired_for_client.retain(|name, _| old_managed.contains_key(name));
        }
        // 2. Create or update desired entries, respecting unmanaged collisions & drift.
        for (server_name, (rendered, desired_hash)) in desired_for_client {
            let existing_hash = doc.get_entry_hash(client, &server_name);
            let managed_prev = managed_map.get(&server_name).cloned();

            match (existing_hash, managed_prev) {
                (None, _) => {
                    if !options.dry_run {
                        doc.set_entry(client, &server_name, rendered);
                        managed_map.insert(server_name.clone(), desired_hash);
                        dirty = true;
                    }
                    actions.push(McpSyncAction {
                        client,
                        path: path_display.clone(),
                        server: server_name,
                        action: McpSyncActionKind::Created,
                        detail: None,
                    });
                }
                (Some(cur_hash), Some(prev_hash)) => {
                    if cur_hash == desired_hash {
                        if !options.dry_run && prev_hash != desired_hash {
                            managed_map.insert(server_name.clone(), desired_hash);
                        }
                        actions.push(McpSyncAction {
                            client,
                            path: path_display.clone(),
                            server: server_name,
                            action: McpSyncActionKind::Unchanged,
                            detail: None,
                        });
                    } else if cur_hash == prev_hash || options.force {
                        if !options.dry_run {
                            doc.set_entry(client, &server_name, rendered);
                            managed_map.insert(server_name.clone(), desired_hash);
                            dirty = true;
                        }
                        actions.push(McpSyncAction {
                            client,
                            path: path_display.clone(),
                            server: server_name,
                            action: McpSyncActionKind::Updated,
                            detail: None,
                        });
                    } else {
                        ok = false;
                        actions.push(McpSyncAction {
                            client,
                            path: path_display.clone(),
                            server: server_name,
                            action: McpSyncActionKind::Drifted,
                            detail: Some(
                                "externally modified; pass --force to overwrite".to_string(),
                            ),
                        });
                    }
                }
                (Some(cur_hash), None) => {
                    if options.force {
                        let kind = if cur_hash == desired_hash {
                            McpSyncActionKind::Unchanged
                        } else {
                            McpSyncActionKind::Updated
                        };
                        if !options.dry_run {
                            doc.set_entry(client, &server_name, rendered);
                            managed_map.insert(server_name.clone(), desired_hash);
                            dirty = true;
                        }
                        actions.push(McpSyncAction {
                            client,
                            path: path_display.clone(),
                            server: server_name,
                            action: kind,
                            detail: Some("adopted existing entry via --force".to_string()),
                        });
                    } else {
                        ok = false;
                        actions.push(McpSyncAction {
                            client,
                            path: path_display.clone(),
                            server: server_name,
                            action: McpSyncActionKind::Collision,
                            detail: Some(
                                "unmanaged entry exists in client config; pass --force to adopt"
                                    .to_string(),
                            ),
                        });
                    }
                }
            }
        }

        let ownership_changed = stale_ownership || *managed_map != old_managed;
        if managed_map.is_empty() {
            state.managed.remove(&file_key);
            if client == McpClient::Amp {
                state
                    .managed
                    .remove(&McpSyncState::amp_identity_key(&file_key));
            }
        }

        if !options.dry_run {
            let published = if dirty {
                doc.save(client, &config_path)?
            } else {
                None
            };
            let amp_replaced = published.is_some();
            if let Some(identity) = published
                && state.managed.contains_key(&file_key)
            {
                state.managed.insert(
                    McpSyncState::amp_identity_key(&file_key),
                    BTreeMap::from([("file".to_string(), identity)]),
                );
            }
            // Record completed clients before another client can fail to load or save.
            if ownership_changed || amp_replaced {
                write_sync_state(workspace_dir, scope, &state)?;
            }
        }
    }

    Ok(McpSyncReport {
        ok,
        scope,
        dry_run: options.dry_run,
        targets: active_clients.into_iter().collect(),
        actions,
        warnings,
    })
}

/// Read-only inspection of every server's sync status across its configured target clients.
pub(crate) fn inspect_client_targets(
    workspace_dir: &Path,
    scope: InstallScope,
    manifest: &McpManifest,
    roots: &McpClientRoots,
) -> Result<BTreeMap<String, Vec<McpTargetStatus>>> {
    let state = read_sync_state(workspace_dir, scope)?;
    let defaults = effective_default_targets(Some(manifest), scope, workspace_dir, roots);

    // Cache loaded client documents so we only read each file once.
    let mut loaded_docs: BTreeMap<McpClient, Option<(PathBuf, Result<ClientDocument>)>> =
        BTreeMap::new();
    let mut out: BTreeMap<String, Vec<McpTargetStatus>> = BTreeMap::new();

    for (name, cfg) in &manifest.servers {
        let targets = server_targets(cfg, &defaults);
        let transport = validate_mcp_server(name, cfg)?;
        let mut statuses = Vec::with_capacity(targets.len());

        for client in targets {
            let entry = loaded_docs.entry(client).or_insert_with(|| {
                resolve_client_config_path(client, scope, workspace_dir, roots).map(|p| {
                    let loaded = ClientDocument::load(client, &p, scope, workspace_dir);
                    (p, loaded)
                })
            });

            let Some((path, doc_res)) = entry.as_ref() else {
                statuses.push(McpTargetStatus {
                    client,
                    path: String::new(),
                    state: McpTargetSyncState::Skipped,
                    detail: Some(format!("{} is project-only", client.label())),
                });
                continue;
            };

            let path_str = path.display().to_string();
            let doc = match doc_res {
                Ok(d) => d,
                Err(e) => {
                    statuses.push(McpTargetStatus {
                        client,
                        path: path_str,
                        state: McpTargetSyncState::Drifted,
                        detail: Some(e.to_string()),
                    });
                    continue;
                }
            };

            let file_key = doc.file_key(path);
            let matching_file = client != McpClient::Amp
                || state.matches_amp_identity(&file_key, doc.amp_identity());
            let managed_prev = state
                .managed
                .get(&file_key)
                .filter(|_| matching_file)
                .and_then(|managed| managed.get(name))
                .cloned();
            let existing_hash = doc.get_entry_hash(client, name);

            if !cfg.enabled {
                let (sync_state, detail) = match (existing_hash, managed_prev) {
                    (Some(_), Some(_)) => (
                        McpTargetSyncState::Pending,
                        Some(
                            "disabled in mcp-cli.toml — run `skills mcp sync` to prune".to_string(),
                        ),
                    ),
                    (Some(_), None) if client == McpClient::Amp => (
                        McpTargetSyncState::Collision,
                        Some("disabled in mcp-cli.toml but still configured in Amp; remove the unmanaged entry from Amp settings".to_string()),
                    ),
                    _ => (McpTargetSyncState::Disabled, None),
                };
                statuses.push(McpTargetStatus {
                    client,
                    path: path_str,
                    state: sync_state,
                    detail,
                });
                continue;
            }

            if client == McpClient::Amp
                && let Err(err) = check_amp_server(name, cfg, transport)
            {
                statuses.push(McpTargetStatus {
                    client,
                    path: path_str,
                    state: McpTargetSyncState::Drifted,
                    detail: Some(err.to_string()),
                });
                continue;
            }
            let Some(rendered) = render_json_entry(client, cfg, transport) else {
                statuses.push(McpTargetStatus {
                    client,
                    path: path_str,
                    state: McpTargetSyncState::Skipped,
                    detail: Some(format!(
                        "{} does not support `{}` transport",
                        client.label(),
                        transport
                    )),
                });
                continue;
            };
            let desired_hash = hash_json_value(&rendered);

            let (sync_state, detail) = match (existing_hash, managed_prev) {
                (None, _) => (
                    McpTargetSyncState::Pending,
                    Some("not yet synced".to_string()),
                ),
                (Some(cur), Some(prev)) if cur == desired_hash => {
                    let _ = prev;
                    (McpTargetSyncState::Synced, None)
                }
                (Some(cur), Some(prev)) if cur == prev => (
                    McpTargetSyncState::Pending,
                    Some("mcp-cli.toml changed — run `skills mcp sync`".to_string()),
                ),
                (Some(_), Some(_)) => (
                    McpTargetSyncState::Drifted,
                    Some("modified externally in client config".to_string()),
                ),
                (Some(_), None) => (
                    McpTargetSyncState::Collision,
                    Some("unmanaged entry with same name exists".to_string()),
                ),
            };
            statuses.push(McpTargetStatus {
                client,
                path: path_str,
                state: sync_state,
                detail,
            });
        }

        out.insert(name.clone(), statuses);
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    use super::*;
    use crate::mcp::config::write_mcp_manifest;

    fn sample_manifest(targets: Vec<McpClient>) -> McpManifest {
        McpManifest {
            targets,
            servers: BTreeMap::from([
                (
                    "filesystem".to_string(),
                    McpServerConfig {
                        command: Some("npx".to_string()),
                        args: vec![
                            "-y".to_string(),
                            "@modelcontextprotocol/server-filesystem".to_string(),
                            ".".to_string(),
                        ],
                        env: BTreeMap::from([("FS_TOKEN".to_string(), "${FS_TOKEN}".to_string())]),
                        description: Some("Local filesystem".to_string()),
                        ..Default::default()
                    },
                ),
                (
                    "docs".to_string(),
                    McpServerConfig {
                        transport: Some(McpTransport::Http),
                        url: Some("https://example.com/mcp".to_string()),
                        headers: BTreeMap::from([(
                            "Authorization".to_string(),
                            "Bearer ${DOCS_TOKEN}".to_string(),
                        )]),
                        ..Default::default()
                    },
                ),
            ]),
        }
    }

    #[test]
    fn sync_preserves_unmanaged_entries_and_unrelated_keys_across_json_and_toml() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("project");
        let roots = McpClientRoots::for_test(dir.path());
        xx::file::mkdirp(&workspace).unwrap();
        xx::file::mkdirp(&roots.home_dir).unwrap();

        // Seed existing Claude global config with unrelated keys + unmanaged MCP server.
        fs::write(
            roots.home_dir.join(".claude.json"),
            r#"{
  "theme": "dark",
  "numStartups": 42,
  "mcpServers": {
    "user-custom": {
      "command": "my-custom-mcp"
    }
  }
}
"#,
        )
        .unwrap();

        // Seed existing Codex global config with comments, model settings, and unmanaged server.
        xx::file::mkdirp(roots.home_dir.join(".codex")).unwrap();
        fs::write(
            roots.home_dir.join(".codex/config.toml"),
            concat!(
                "# User Codex config\n",
                "model = \"gpt-5\"\n\n",
                "[mcp_servers.user-custom]\n",
                "command = \"my-codex-mcp\"\n",
            ),
        )
        .unwrap();

        let global_ws = dir.path().join("global-agents");
        xx::file::mkdirp(&global_ws).unwrap();
        let manifest = sample_manifest(vec![
            McpClient::Claude,
            McpClient::Cursor,
            McpClient::Pi,
            McpClient::Codex,
            McpClient::Opencode,
        ]);
        write_mcp_manifest(&global_ws, &manifest).unwrap();

        let report = sync_mcps_with_roots(
            &global_ws,
            InstallScope::Global,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(report.ok);

        // Claude global keeps theme, numStartups, and user-custom!
        let claude_json: JsonValue =
            serde_json::from_str(&fs::read_to_string(roots.home_dir.join(".claude.json")).unwrap())
                .unwrap();
        assert_eq!(claude_json["theme"], "dark");
        assert_eq!(claude_json["numStartups"], 42);
        assert_eq!(
            claude_json["mcpServers"]["user-custom"]["command"],
            "my-custom-mcp"
        );
        assert_eq!(claude_json["mcpServers"]["filesystem"]["command"], "npx");
        assert_eq!(
            claude_json["mcpServers"]["docs"]["url"],
            "https://example.com/mcp"
        );

        // Codex global preserves header comment, model, and user-custom!
        let codex_raw = fs::read_to_string(roots.home_dir.join(".codex/config.toml")).unwrap();
        assert!(codex_raw.contains("# User Codex config"));
        assert!(codex_raw.contains("model = \"gpt-5\""));
        assert!(codex_raw.contains("[mcp_servers.user-custom]"));
        assert!(codex_raw.contains("[mcp_servers.filesystem]"));

        // OpenCode converts ${VAR} -> {env:VAR} and local command array!
        let oc_json: JsonValue = serde_json::from_str(
            &fs::read_to_string(roots.xdg_config_home.join("opencode/opencode.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(oc_json["mcp"]["filesystem"]["type"], "local");
        assert_eq!(
            oc_json["mcp"]["filesystem"]["environment"]["FS_TOKEN"],
            "{env:FS_TOKEN}"
        );
        assert_eq!(
            oc_json["mcp"]["docs"]["headers"]["Authorization"],
            "Bearer {env:DOCS_TOKEN}"
        );

        // Removing `filesystem` prunes ONLY `filesystem`, leaving `user-custom` untouched!
        let mut reduced = manifest;
        reduced.servers.remove("filesystem");
        write_mcp_manifest(&global_ws, &reduced).unwrap();

        let prune_report = sync_mcps_with_roots(
            &global_ws,
            InstallScope::Global,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(prune_report.ok);
        assert!(
            prune_report
                .actions
                .iter()
                .any(|a| a.server == "filesystem" && a.action == McpSyncActionKind::Pruned)
        );

        let claude_after: JsonValue =
            serde_json::from_str(&fs::read_to_string(roots.home_dir.join(".claude.json")).unwrap())
                .unwrap();
        assert!(claude_after["mcpServers"].get("filesystem").is_none());
        assert_eq!(
            claude_after["mcpServers"]["user-custom"]["command"],
            "my-custom-mcp"
        );
    }

    #[test]
    fn sync_refuses_unmanaged_collision_and_external_drift_without_force() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("project");
        let roots = McpClientRoots::for_test(dir.path());
        xx::file::mkdirp(&workspace).unwrap();

        // Pre-existing unmanaged `.mcp.json` with `docs`
        fs::write(
            workspace.join(".mcp.json"),
            r#"{"mcpServers":{"docs":{"type":"http","url":"https://unmanaged.local/mcp"}}}"#,
        )
        .unwrap();

        let manifest = sample_manifest(vec![McpClient::Claude]);
        write_mcp_manifest(&workspace, &manifest).unwrap();

        let first = sync_mcps_with_roots(
            &workspace,
            InstallScope::Project,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(!first.ok);
        assert!(
            first
                .actions
                .iter()
                .any(|a| a.server == "docs" && a.action == McpSyncActionKind::Collision)
        );
        // Unmanaged entry must NOT have been overwritten!
        let claude_json: JsonValue =
            serde_json::from_str(&fs::read_to_string(workspace.join(".mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            claude_json["mcpServers"]["docs"]["url"],
            "https://unmanaged.local/mcp"
        );
        // Meanwhile managed `filesystem` was created cleanly.
        assert_eq!(claude_json["mcpServers"]["filesystem"]["command"], "npx");

        // Now externally mutate managed `filesystem` in `.mcp.json` -> should report Drifted!
        let mut mutated = claude_json;
        mutated["mcpServers"]["filesystem"]["command"] = JsonValue::String("bunx".to_string());
        fs::write(
            workspace.join(".mcp.json"),
            serde_json::to_string_pretty(&mutated).unwrap(),
        )
        .unwrap();

        let second = sync_mcps_with_roots(
            &workspace,
            InstallScope::Project,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(!second.ok);
        assert!(
            second
                .actions
                .iter()
                .any(|a| a.server == "filesystem" && a.action == McpSyncActionKind::Drifted)
        );

        // With --force, both collision and drift resolve cleanly.
        let forced = sync_mcps_with_roots(
            &workspace,
            InstallScope::Project,
            &roots,
            SyncMcpOptions {
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(forced.ok);
        let final_json: JsonValue =
            serde_json::from_str(&fs::read_to_string(workspace.join(".mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            final_json["mcpServers"]["docs"]["url"],
            "https://example.com/mcp"
        );
        assert_eq!(final_json["mcpServers"]["filesystem"]["command"], "npx");
    }

    #[test]
    fn pi_skips_legacy_sse_and_vscode_syncs_under_servers() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("project");
        let roots = McpClientRoots::for_test(dir.path());
        xx::file::mkdirp(&workspace).unwrap();

        let manifest = McpManifest {
            targets: vec![McpClient::Pi, McpClient::Vscode],
            servers: BTreeMap::from([(
                "legacy".to_string(),
                McpServerConfig {
                    transport: Some(McpTransport::Sse),
                    url: Some("https://legacy.example.com/sse".to_string()),
                    ..Default::default()
                },
            )]),
        };
        write_mcp_manifest(&workspace, &manifest).unwrap();

        let report = sync_mcps_with_roots(
            &workspace,
            InstallScope::Project,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(report.ok);
        assert!(report.actions.iter().any(|a| {
            a.client == McpClient::Pi
                && a.server == "legacy"
                && a.action == McpSyncActionKind::Skipped
        }));
        let vscode: JsonValue =
            serde_json::from_str(&fs::read_to_string(workspace.join(".vscode/mcp.json")).unwrap())
                .unwrap();
        assert_eq!(vscode["servers"]["legacy"]["type"], "sse");
    }

    #[test]
    fn antigravity_syncs_project_and_global_and_skips_legacy_sse() {
        assert_eq!(
            "antigravity".parse::<McpClient>().unwrap(),
            McpClient::Antigravity
        );
        assert_eq!("agy".parse::<McpClient>().unwrap(), McpClient::Antigravity);

        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("project");
        let roots = McpClientRoots::for_test(dir.path());
        xx::file::mkdirp(workspace.join(".agents")).unwrap();
        xx::file::mkdirp(roots.home_dir.join(".gemini/config")).unwrap();

        assert!(
            detect_present_clients(InstallScope::Project, &workspace, &roots)
                .contains(&McpClient::Antigravity)
        );
        assert!(
            detect_present_clients(InstallScope::Global, &workspace, &roots)
                .contains(&McpClient::Antigravity)
        );

        let mut manifest = sample_manifest(vec![McpClient::Antigravity]);
        manifest.servers.insert(
            "legacy".to_string(),
            McpServerConfig {
                transport: Some(McpTransport::Sse),
                url: Some("https://legacy.example.com/sse".to_string()),
                ..Default::default()
            },
        );
        write_mcp_manifest(&workspace, &manifest).unwrap();

        let project_report = sync_mcps_with_roots(
            &workspace,
            InstallScope::Project,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(project_report.ok);
        assert!(project_report.actions.iter().any(|a| {
            a.client == McpClient::Antigravity
                && a.server == "legacy"
                && a.action == McpSyncActionKind::Skipped
        }));

        let agy_project: JsonValue = serde_json::from_str(
            &fs::read_to_string(workspace.join(".agents/mcp_config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(agy_project["mcpServers"]["filesystem"]["command"], "npx");
        assert_eq!(
            agy_project["mcpServers"]["docs"]["url"],
            "https://example.com/mcp"
        );
        assert_eq!(
            agy_project["mcpServers"]["docs"]["headers"]["Authorization"],
            "Bearer ${DOCS_TOKEN}"
        );
        assert!(agy_project["mcpServers"].get("legacy").is_none());

        let global_ws = dir.path().join("global-agents");
        xx::file::mkdirp(&global_ws).unwrap();
        write_mcp_manifest(&global_ws, &manifest).unwrap();
        let global_report = sync_mcps_with_roots(
            &global_ws,
            InstallScope::Global,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(global_report.ok);
        let agy_global: JsonValue = serde_json::from_str(
            &fs::read_to_string(roots.home_dir.join(".gemini/config/mcp_config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            agy_global["mcpServers"]["docs"]["url"],
            "https://example.com/mcp"
        );
    }

    #[test]
    fn amp_refuses_jsonc_and_ambiguous_settings_in_both_scopes() {
        for scope in [InstallScope::Project, InstallScope::Global] {
            let dir = TempDir::new().unwrap();
            let workspace = dir.path().join("workspace");
            let roots = McpClientRoots::for_test(dir.path());
            write_mcp_manifest(&workspace, &sample_manifest(vec![McpClient::Amp])).unwrap();
            let json =
                resolve_client_config_path(McpClient::Amp, scope, &workspace, &roots).unwrap();
            let jsonc = json.with_extension("jsonc");
            let original = "{ // keep this comment\n  \"amp.mcpServers\": {\"docs\": {\"command\": \"custom\"}}\n}\n";
            xx::file::mkdirp(json.parent().unwrap()).unwrap();
            fs::write(&jsonc, original).unwrap();
            assert!(detect_present_clients(scope, &workspace, &roots).contains(&McpClient::Amp));
            let sync =
                || sync_mcps_with_roots(&workspace, scope, &roots, SyncMcpOptions::default());
            assert!(matches!(sync(), Err(McpError::AmpJsoncSettings { path }) if path == jsonc));
            assert!(!json.exists());

            fs::write(&json, "{}\n").unwrap();
            assert!(matches!(sync(), Err(McpError::AmbiguousAmpSettings { .. })));
            assert_eq!(fs::read_to_string(&json).unwrap(), "{}\n");
            assert_eq!(fs::read_to_string(&jsonc).unwrap(), original);
            assert!(!state_file_path(&workspace, scope).exists());
        }
    }

    #[test]
    fn amp_jsonc_does_not_block_sync_when_no_servers_target_amp() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let roots = McpClientRoots::for_test(workspace);
        let settings = workspace.join(".amp/settings.jsonc");
        xx::file::mkdirp(settings.parent().unwrap()).unwrap();
        fs::write(&settings, "{ /* user settings */ }\n").unwrap();
        let mut manifest = sample_manifest(vec![McpClient::Amp]);
        for server in manifest.servers.values_mut() {
            server.targets = Some(vec![McpClient::Claude]);
        }
        write_mcp_manifest(workspace, &manifest).unwrap();
        let sync = || {
            sync_mcps_with_roots(
                workspace,
                InstallScope::Project,
                &roots,
                SyncMcpOptions::default(),
            )
        };
        assert!(sync().unwrap().ok);
        assert!(workspace.join(".mcp.json").is_file());
        assert!(!settings.with_extension("json").exists());
        manifest.servers.clear();
        write_mcp_manifest(workspace, &manifest).unwrap();
        let report = sync().unwrap();
        assert!(report.ok);
        assert!(report.actions.iter().any(|action| {
            action.client == McpClient::Claude && action.action == McpSyncActionKind::Pruned
        }));
    }

    #[test]
    fn detected_amp_settings_do_not_opt_in_inherited_servers() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let roots = McpClientRoots::for_test(workspace);
        let settings = workspace.join(".amp/settings.json");
        xx::file::mkdirp(settings.parent().unwrap()).unwrap();
        fs::write(&settings, "{}\n").unwrap();
        write_mcp_manifest(workspace, &sample_manifest(vec![])).unwrap();
        let report = sync_mcps_with_roots(
            workspace,
            InstallScope::Project,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(!report.targets.contains(&McpClient::Amp));
        assert_eq!(fs::read_to_string(&settings).unwrap(), "{}\n");
    }

    #[test]
    fn amp_rejects_cwd_and_literal_credentials_before_writing_settings() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let roots = McpClientRoots::for_test(workspace);
        let mut manifest = sample_manifest(vec![McpClient::Amp]);
        let sync = |manifest: &McpManifest| {
            write_mcp_manifest(workspace, manifest).unwrap();
            sync_mcps_with_roots(
                workspace,
                InstallScope::Project,
                &roots,
                SyncMcpOptions::default(),
            )
        };
        let assert_rejected = |manifest: &McpManifest, key: &str| {
            let report = sync(manifest).unwrap();
            assert!(!report.ok);
            assert!(report.actions.iter().any(|action| {
                action.action == McpSyncActionKind::Skipped
                    && action
                        .detail
                        .as_deref()
                        .is_some_and(|detail| detail.contains(key))
            }));
        };
        let stdio = manifest.servers.get_mut("filesystem").unwrap();
        stdio.cwd = Some("/tmp/work".into());
        assert_rejected(&manifest, "cwd");
        let stdio = manifest.servers.get_mut("filesystem").unwrap();
        stdio.cwd = None;
        stdio.env.insert("FS_TOKEN".into(), "literal".into());
        assert_rejected(&manifest, "FS_TOKEN");
        manifest.servers.remove("filesystem");
        manifest.servers.get_mut("docs").unwrap().headers.insert(
            "Authorization".into(),
            "Bearer ${DOCS_TOKEN}:literal".into(),
        );
        assert_rejected(&manifest, "Authorization");
        assert!(!workspace.join(".amp/settings.json").exists());
    }

    #[test]
    fn amp_url_password_must_be_an_environment_reference() {
        for url in [
            "https://example.com/mcp",
            "https://user:${PASSWORD}@${MCP_HOST}/mcp",
        ] {
            let cfg = McpServerConfig {
                url: Some(url.into()),
                ..Default::default()
            };
            assert!(check_amp_server("docs", &cfg, McpTransport::Http).is_ok());
        }
        for url in [
            "https://user:literal-password@example.com/mcp",
            "https://user:literal-password${PASSWORD}@${MCP_HOST}/mcp",
            "https://user:amp-env-reference-a@example.com/mcp",
            "https://user:amp-env-reference-b@example.com/mcp",
        ] {
            let cfg = McpServerConfig {
                url: Some(url.into()),
                ..Default::default()
            };
            assert!(
                matches!(check_amp_server("docs", &cfg, McpTransport::Http), Err(McpError::AmpLiteralCredential { key, .. }) if key == "URL password")
            );
        }
    }

    #[test]
    fn amp_url_query_credentials_require_a_reference_and_add_validates_before_saving() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let roots = McpClientRoots::for_test(workspace);
        let add = |url: &str| {
            crate::mcp::add_mcp_with_roots(
                workspace,
                InstallScope::Project,
                "docs",
                McpServerConfig {
                    url: Some(url.into()),
                    targets: Some(vec![McpClient::Amp]),
                    ..Default::default()
                },
                true,
                &roots,
            )
        };
        for url in [
            "https://example.com/?api_key=literal",
            "https://example.com/?api%5Fkey=amp-env-reference-a",
            "https://example.com/?access_token=%24%7BTOKEN%7D",
        ] {
            assert!(
                matches!(add(url), Err(McpError::AmpLiteralCredential { key, .. }) if key == "URL query parameter")
            );
            assert!(read_mcp_manifest(workspace).unwrap().is_none());
        }
        assert!(
            add("https://example.com/?api_key=${TOKEN}&mode=compat")
                .unwrap()
                .sync_report
                .unwrap()
                .ok
        );
        assert!(
            fs::read_to_string(workspace.join(".amp/settings.json"))
                .unwrap()
                .contains("api_key=${TOKEN}")
        );
    }

    #[test]
    fn amp_add_validates_the_normalized_stdio_config() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let result = crate::mcp::add_mcp_with_roots(
            workspace,
            InstallScope::Project,
            "docs",
            McpServerConfig {
                command: Some("echo".into()),
                cwd: Some("  ".into()),
                targets: Some(vec![McpClient::Amp]),
                ..Default::default()
            },
            true,
            &McpClientRoots::for_test(workspace),
        )
        .unwrap();
        assert!(result.sync_report.unwrap().ok);
        assert!(
            read_mcp_manifest(workspace).unwrap().unwrap().servers["docs"]
                .cwd
                .is_none()
        );
    }

    #[test]
    fn amp_url_validation_accepts_long_marker_like_paths() {
        let cfg = McpServerConfig {
            url: Some(format!(
                "https://user:${{PASSWORD}}@example.com/amp-env-reference{}",
                "x".repeat(65_536)
            )),
            ..Default::default()
        };
        assert!(check_amp_server("docs", &cfg, McpTransport::Http).is_ok());
        let unclosed = "${".repeat(65_536);
        assert_eq!(
            substitute_url_placeholders(&unclosed, |_| "unexpected"),
            unclosed
        );
    }

    #[cfg(unix)]
    #[test]
    fn amp_project_sync_will_not_follow_redirects_to_global_settings() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("project");
        let roots = McpClientRoots::for_test(dir.path());
        let global = roots.xdg_config_home.join("amp/settings.json");
        xx::file::mkdirp(global.parent().unwrap()).unwrap();
        fs::write(&global, "{}\n").unwrap();
        write_mcp_manifest(&workspace, &sample_manifest(vec![McpClient::Amp])).unwrap();
        let sync = || {
            sync_mcps_with_roots(
                &workspace,
                InstallScope::Project,
                &roots,
                SyncMcpOptions::default(),
            )
        };
        let project_amp = workspace.join(".amp");
        std::os::unix::fs::symlink(global.parent().unwrap(), &project_amp).unwrap();
        assert!(matches!(sync(), Err(McpError::AmpProjectSymlink { path }) if path == project_amp));
        fs::remove_file(&project_amp).unwrap();
        fs::create_dir(&project_amp).unwrap();
        let project_settings = project_amp.join("settings.json");
        std::os::unix::fs::symlink(&global, &project_settings).unwrap();
        assert!(
            matches!(sync(), Err(McpError::AmpProjectSymlink { path }) if path == project_settings)
        );
        assert_eq!(fs::read_to_string(global).unwrap(), "{}\n");
    }

    #[cfg(unix)]
    #[test]
    fn amp_project_save_never_follows_a_directory_swapped_after_loading() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("workspace");
        let amp = workspace.join(".amp");
        let path = amp.join("settings.json");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&amp).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(&path, "{}\n").unwrap();
        fs::write(outside.join("settings.json"), "{}\n").unwrap();
        let mut doc =
            ClientDocument::load(McpClient::Amp, &path, InstallScope::Project, &workspace).unwrap();
        doc.set_entry(
            McpClient::Amp,
            "docs",
            serde_json::json!({"command": "example"}),
        );

        let original = workspace.join("original-amp");
        fs::rename(&amp, &original).unwrap();
        std::os::unix::fs::symlink(&outside, &amp).unwrap();
        assert!(matches!(
            doc.save(McpClient::Amp, &path),
            Err(McpError::AmpProjectSymlink { .. })
        ));
        assert_eq!(
            fs::read_to_string(outside.join("settings.json")).unwrap(),
            "{}\n"
        );

        fs::remove_file(&amp).unwrap();
        fs::rename(&outside, &amp).unwrap();
        assert!(matches!(
            doc.save(McpClient::Amp, &path),
            Err(McpError::AmpSettingsChanged { .. })
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}\n");
        assert_eq!(
            fs::read_to_string(original.join("settings.json")).unwrap(),
            "{}\n"
        );
    }

    #[test]
    fn amp_updates_and_prunes_managed_entries_even_if_another_declaration_is_rejected() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let roots = McpClientRoots::for_test(workspace);
        let mut manifest = sample_manifest(vec![McpClient::Amp]);
        manifest
            .servers
            .insert("status".into(), manifest.servers["docs"].clone());
        let sync = |manifest: &McpManifest| {
            write_mcp_manifest(workspace, manifest).unwrap();
            sync_mcps_with_roots(
                workspace,
                InstallScope::Project,
                &roots,
                SyncMcpOptions::default(),
            )
        };
        assert!(sync(&manifest).unwrap().ok);
        manifest.servers.remove("docs");
        manifest.servers.get_mut("status").unwrap().headers.clear();
        manifest.servers.get_mut("filesystem").unwrap().cwd = Some("/tmp/work".into());
        write_mcp_manifest(workspace, &manifest).unwrap();
        let preview = sync_mcps_with_roots(
            workspace,
            InstallScope::Project,
            &roots,
            SyncMcpOptions {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        let actual = sync(&manifest).unwrap();
        for report in [preview, actual] {
            assert!(!report.ok);
            for kind in [
                McpSyncActionKind::Skipped,
                McpSyncActionKind::Updated,
                McpSyncActionKind::Pruned,
            ] {
                assert!(report.actions.iter().any(|action| action.action == kind));
            }
        }
        let settings = workspace.join(".amp/settings.json");
        let value: JsonValue =
            serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
        assert!(value["amp.mcpServers"].get("docs").is_none());
        assert!(value["amp.mcpServers"]["status"].get("headers").is_none());
        assert_eq!(value["amp.mcpServers"]["filesystem"]["command"], "npx");
        let state = read_sync_state(workspace, InstallScope::Project).unwrap();
        assert!(!state.managed[&amp_file_key(&settings)].contains_key("docs"));
    }

    #[test]
    fn amp_ownership_survives_a_pre_amp_state_round_trip() {
        // This is the complete state schema used by the pre-Amp binary.
        #[derive(Serialize, Deserialize)]
        struct LegacyState {
            version: u32,
            managed: BTreeMap<String, BTreeMap<String, String>>,
        }

        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let scope = InstallScope::Project;
        let roots = McpClientRoots::for_test(workspace);
        let sync =
            || sync_mcps_with_roots(workspace, scope, &roots, SyncMcpOptions::default()).unwrap();
        write_mcp_manifest(workspace, &sample_manifest(vec![McpClient::Amp])).unwrap();
        assert!(sync().ok);
        let state_path = state_file_path(workspace, scope);
        let legacy: LegacyState = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        fs::write(&state_path, serde_json::to_vec(&legacy).unwrap()).unwrap();

        write_mcp_manifest(workspace, &McpManifest::default()).unwrap();
        let report = sync();
        assert!(report.ok);
        assert!(
            report
                .actions
                .iter()
                .any(|action| action.action == McpSyncActionKind::Pruned)
        );
        assert!(
            read_sync_state(workspace, scope)
                .unwrap()
                .managed
                .is_empty()
        );
    }

    #[test]
    fn amp_does_not_prune_byte_identical_replacement_settings() {
        for scope in [InstallScope::Project, InstallScope::Global] {
            let dir = TempDir::new().unwrap();
            let workspace = dir.path();
            let roots = McpClientRoots::for_test(workspace);
            let path =
                resolve_client_config_path(McpClient::Amp, scope, workspace, &roots).unwrap();
            let sync = |options| sync_mcps_with_roots(workspace, scope, &roots, options).unwrap();
            let manifest = sample_manifest(vec![McpClient::Amp]);
            write_mcp_manifest(workspace, &manifest).unwrap();
            assert!(sync(SyncMcpOptions::default()).ok);
            let original = fs::read(&path).unwrap();
            let replacement = path.with_extension("replacement");
            fs::write(&replacement, &original).unwrap();
            fs::rename(&replacement, &path).unwrap();

            let mut disabled = manifest.clone();
            for server in disabled.servers.values_mut() {
                server.enabled = false;
            }
            let statuses = inspect_client_targets(workspace, scope, &disabled, &roots).unwrap();
            assert_eq!(statuses["docs"][0].state, McpTargetSyncState::Collision);

            let report = sync(SyncMcpOptions {
                dry_run: true,
                ..Default::default()
            });
            assert!(!report.ok);
            assert!(
                report
                    .actions
                    .iter()
                    .any(|action| action.action == McpSyncActionKind::Collision)
            );
            write_mcp_manifest(workspace, &McpManifest::default()).unwrap();
            let report = sync(SyncMcpOptions::default());
            assert!(report.ok);
            assert!(
                !report
                    .actions
                    .iter()
                    .any(|action| action.action == McpSyncActionKind::Pruned)
            );
            assert_eq!(fs::read(&path).unwrap(), original);

            // Explicit adoption reestablishes ownership of this file instance.
            write_mcp_manifest(workspace, &manifest).unwrap();
            assert!(
                sync(SyncMcpOptions {
                    force: true,
                    ..Default::default()
                })
                .ok
            );
            write_mcp_manifest(workspace, &McpManifest::default()).unwrap();
            let report = sync(SyncMcpOptions::default());
            assert!(report.ok);
            assert!(
                report
                    .actions
                    .iter()
                    .any(|action| action.action == McpSyncActionKind::Pruned)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn amp_global_initializes_dangling_links_and_does_not_prune_a_retargeted_file() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let roots = McpClientRoots::for_test(workspace);
        let settings = roots.xdg_config_home.join("amp/settings.json");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        let old_target = settings.with_file_name("real").join("dotfiles.json");
        let new_target = settings.with_file_name("other.json");
        std::os::unix::fs::symlink("real", settings.with_file_name("alias")).unwrap();
        std::os::unix::fs::symlink("alias/dotfiles.json", &settings).unwrap();
        let scope = InstallScope::Global;
        let sync = || sync_mcps_with_roots(workspace, scope, &roots, SyncMcpOptions::default());
        write_mcp_manifest(workspace, &sample_manifest(vec![McpClient::Amp])).unwrap();
        assert!(sync().unwrap().ok);
        assert!(settings.is_symlink());
        let original = fs::read_to_string(&old_target).unwrap();

        fs::remove_file(&settings).unwrap();
        fs::write(&new_target, &original).unwrap();
        std::os::unix::fs::symlink("other.json", &settings).unwrap();
        write_mcp_manifest(workspace, &McpManifest::default()).unwrap();
        assert!(sync().unwrap().ok);
        assert_eq!(fs::read_to_string(&new_target).unwrap(), original);

        fs::remove_file(&settings).unwrap();
        std::os::unix::fs::symlink("alias/dotfiles.json", &settings).unwrap();
        assert!(sync().unwrap().ok);
        let value: JsonValue =
            serde_json::from_str(&fs::read_to_string(old_target).unwrap()).unwrap();
        assert!(value["amp.mcpServers"].as_object().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn amp_global_will_not_replace_a_project_settings_file() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let roots = McpClientRoots::for_test(workspace);
        let settings = workspace.join(".amp/settings.json");
        let global = roots.xdg_config_home.join("amp/settings.json");
        let sync =
            |scope| sync_mcps_with_roots(workspace, scope, &roots, SyncMcpOptions::default());
        write_mcp_manifest(workspace, &sample_manifest(vec![McpClient::Amp])).unwrap();
        assert!(sync(InstallScope::Project).unwrap().ok);
        let original = fs::read(&settings).unwrap();

        fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&settings, &global).unwrap();
        assert!(matches!(
            sync(InstallScope::Global),
            Err(McpError::AmpGlobalProjectDestination { .. })
        ));
        assert_eq!(fs::read(&settings).unwrap(), original);
        assert!(global.is_symlink());

        write_mcp_manifest(workspace, &McpManifest::default()).unwrap();
        assert!(
            sync(InstallScope::Project)
                .unwrap()
                .actions
                .iter()
                .any(|action| action.action == McpSyncActionKind::Pruned)
        );
    }

    #[cfg(unix)]
    #[test]
    fn amp_keeps_other_clients_ownership_separate_and_skips_unused_invalid_links() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let roots = McpClientRoots::for_test(workspace);
        let settings = roots.xdg_config_home.join("amp/settings.json");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        let claude = roots.home_dir.join(".claude.json");
        // Amp is listed as a default, but each server explicitly targets Claude.
        let mut manifest = sample_manifest(vec![McpClient::Amp]);
        for server in manifest.servers.values_mut() {
            server.targets = Some(vec![McpClient::Claude]);
        }
        let sync = || {
            sync_mcps_with_roots(
                workspace,
                InstallScope::Global,
                &roots,
                SyncMcpOptions::default(),
            )
        };
        write_mcp_manifest(workspace, &manifest).unwrap();
        std::os::unix::fs::symlink("settings.json", &settings).unwrap();
        assert!(sync().unwrap().ok);
        manifest.servers.clear();
        write_mcp_manifest(workspace, &manifest).unwrap();
        assert!(
            sync_mcps_with_roots(
                workspace,
                InstallScope::Global,
                &roots,
                SyncMcpOptions {
                    targets: vec![McpClient::Amp],
                    ..Default::default()
                }
            )
            .is_err()
        );
        fs::remove_file(&settings).unwrap();
        std::os::unix::fs::symlink(&claude, &settings).unwrap();
        assert!(sync().unwrap().ok);
        manifest.servers.clear();
        write_mcp_manifest(workspace, &manifest).unwrap();
        assert!(sync().unwrap().ok);
        let json: JsonValue = serde_json::from_str(&fs::read_to_string(claude).unwrap()).unwrap();
        assert!(json["mcpServers"].as_object().unwrap().is_empty());
    }

    #[test]
    fn amp_refuses_to_overwrite_settings_that_changed_after_loading() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".amp/settings.json");
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, "{}\n").unwrap();
        let doc =
            ClientDocument::load(McpClient::Amp, &path, InstallScope::Project, dir.path()).unwrap();
        let newer = "{\"amp.showCosts\":false}\n";
        fs::write(&path, newer).unwrap();
        assert!(matches!(
            doc.save(McpClient::Amp, &path),
            Err(McpError::AmpSettingsChanged { .. })
        ));
        assert_eq!(fs::read_to_string(path).unwrap(), newer);
    }

    #[test]
    fn amp_load_failure_does_not_lose_ownership_of_earlier_writes() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path();
        let roots = McpClientRoots::for_test(workspace);
        write_mcp_manifest(
            workspace,
            &sample_manifest(vec![McpClient::Claude, McpClient::Amp]),
        )
        .unwrap();
        let settings = workspace.join(".amp/settings.json");
        xx::file::mkdirp(settings.parent().unwrap()).unwrap();
        fs::write(&settings, "malformed").unwrap();
        let sync = || {
            sync_mcps_with_roots(
                workspace,
                InstallScope::Project,
                &roots,
                SyncMcpOptions::default(),
            )
        };
        assert!(matches!(sync(), Err(McpError::McpClientJson { .. })));
        assert!(workspace.join(".mcp.json").is_file());
        fs::write(&settings, "{}").unwrap();
        assert!(sync().unwrap().ok);
    }

    #[test]
    fn amp_syncs_flat_dotted_key_preserves_settings_and_supports_all_transports() {
        assert_eq!("amp".parse::<McpClient>().unwrap(), McpClient::Amp);
        assert_eq!("AMP".parse::<McpClient>().unwrap(), McpClient::Amp);
        assert_eq!(McpClient::Amp.to_string(), "amp");
        assert_eq!(McpClient::Amp.label(), "Amp");

        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("project");
        let roots = McpClientRoots::for_test(dir.path());
        xx::file::mkdirp(workspace.join(".amp")).unwrap();
        xx::file::mkdirp(roots.xdg_config_home.join("amp")).unwrap();

        assert!(
            !detect_present_clients(InstallScope::Project, &workspace, &roots)
                .contains(&McpClient::Amp)
        );
        assert!(
            !detect_present_clients(InstallScope::Global, &workspace, &roots)
                .contains(&McpClient::Amp)
        );

        // Seed existing Amp project settings with unrelated keys and an unmanaged MCP server.
        fs::write(
            workspace.join(".amp/settings.json"),
            r#"{
  "$schema": "https://ampcode.com/cli-settings.schema.json",
  "amp.permissions": [
    { "tool": "Bash", "action": "allow" }
  ],
  "amp.mcpServers": {
    "user-custom": {
      "command": "my-amp-mcp"
    }
  }
}
"#,
        )
        .unwrap();

        assert!(
            detect_present_clients(InstallScope::Project, &workspace, &roots)
                .contains(&McpClient::Amp)
        );

        let mut manifest = sample_manifest(vec![McpClient::Amp]);
        manifest
            .servers
            .get_mut("filesystem")
            .unwrap()
            .env
            .insert("PATH".into(), "/usr/bin".into());
        manifest.servers.insert(
            "linear".to_string(),
            McpServerConfig {
                transport: Some(McpTransport::Sse),
                url: Some("https://mcp.linear.app/sse".to_string()),
                headers: BTreeMap::from([(
                    "Authorization".to_string(),
                    "Bearer ${LINEAR_TOKEN}".to_string(),
                )]),
                ..Default::default()
            },
        );
        write_mcp_manifest(&workspace, &manifest).unwrap();

        let project_report = sync_mcps_with_roots(
            &workspace,
            InstallScope::Project,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(project_report.ok);

        let amp_project: JsonValue = serde_json::from_str(
            &fs::read_to_string(workspace.join(".amp/settings.json")).unwrap(),
        )
        .unwrap();
        // Flat dotted key "amp.mcpServers", never nested under "amp".
        assert!(amp_project.get("amp").is_none());
        assert_eq!(
            amp_project["$schema"],
            "https://ampcode.com/cli-settings.schema.json"
        );
        assert_eq!(amp_project["amp.permissions"][0]["tool"], "Bash");
        assert_eq!(
            amp_project["amp.mcpServers"]["user-custom"]["command"],
            "my-amp-mcp"
        );
        // Stdio entry with command, args, env (${ENV_VAR} preserved); Amp's schema rejects `cwd`.
        assert_eq!(
            amp_project["amp.mcpServers"]["filesystem"]["command"],
            "npx"
        );
        assert!(
            amp_project["amp.mcpServers"]["filesystem"]
                .get("cwd")
                .is_none()
        );
        assert_eq!(
            amp_project["amp.mcpServers"]["filesystem"]["env"]["FS_TOKEN"],
            "${FS_TOKEN}"
        );
        // HTTP entry with url + headers, no "type" or "transport" field.
        assert_eq!(
            amp_project["amp.mcpServers"]["docs"]["url"],
            "https://example.com/mcp"
        );
        assert_eq!(
            amp_project["amp.mcpServers"]["docs"]["headers"]["Authorization"],
            "Bearer ${DOCS_TOKEN}"
        );
        assert!(amp_project["amp.mcpServers"]["docs"].get("type").is_none());
        assert!(
            amp_project["amp.mcpServers"]["docs"]
                .get("transport")
                .is_none()
        );
        // SSE entry with url + headers + explicit "transport": "sse", no "type" field.
        assert_eq!(
            amp_project["amp.mcpServers"]["linear"]["url"],
            "https://mcp.linear.app/sse"
        );
        assert_eq!(amp_project["amp.mcpServers"]["linear"]["transport"], "sse");
        assert_eq!(
            amp_project["amp.mcpServers"]["linear"]["headers"]["Authorization"],
            "Bearer ${LINEAR_TOKEN}"
        );
        assert!(
            amp_project["amp.mcpServers"]["linear"]
                .get("type")
                .is_none()
        );

        // Removing a managed server prunes only that server while keeping unrelated settings & unmanaged entries.
        let mut reduced = manifest.clone();
        reduced.servers.remove("filesystem");
        write_mcp_manifest(&workspace, &reduced).unwrap();
        let prune_report = sync_mcps_with_roots(
            &workspace,
            InstallScope::Project,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(prune_report.ok);
        let amp_after: JsonValue = serde_json::from_str(
            &fs::read_to_string(workspace.join(".amp/settings.json")).unwrap(),
        )
        .unwrap();
        assert!(amp_after["amp.mcpServers"].get("filesystem").is_none());
        assert_eq!(
            amp_after["amp.mcpServers"]["user-custom"]["command"],
            "my-amp-mcp"
        );
        assert_eq!(
            amp_after["$schema"],
            "https://ampcode.com/cli-settings.schema.json"
        );

        // Global scope syncs into ~/.config/amp/settings.json (via xdg_config_home).
        let global_ws = dir.path().join("global-agents");
        xx::file::mkdirp(&global_ws).unwrap();
        write_mcp_manifest(&global_ws, &manifest).unwrap();
        let global_report = sync_mcps_with_roots(
            &global_ws,
            InstallScope::Global,
            &roots,
            SyncMcpOptions::default(),
        )
        .unwrap();
        assert!(global_report.ok);
        let amp_global: JsonValue = serde_json::from_str(
            &fs::read_to_string(roots.xdg_config_home.join("amp/settings.json")).unwrap(),
        )
        .unwrap();
        assert!(amp_global.get("amp").is_none());
        assert_eq!(
            amp_global["amp.mcpServers"]["docs"]["url"],
            "https://example.com/mcp"
        );
        assert_eq!(
            amp_global["amp.mcpServers"]["linear"]["url"],
            "https://mcp.linear.app/sse"
        );
    }
}
