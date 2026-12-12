use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::{AsRefStr, Display, EnumString, VariantArray};
use usage_rs::ValueEnum;

/// Scope for declarative MCP management (`project` vs `global`).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    Display,
    AsRefStr,
    EnumString,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum InstallScope {
    #[default]
    Project,
    Global,
}

impl InstallScope {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Global => "Global",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Project => Self::Global,
            Self::Global => Self::Project,
        }
    }
}

pub const MCP_MANIFEST_FILE: &str = "mcp-cli.toml";
pub const MCP_STATE_FILE: &str = ".skills-mcp-state.json";
pub const DEFAULT_PROBE_TIMEOUT_SECS: u64 = 5;

fn default_enabled() -> bool {
    true
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    ValueEnum,
    Serialize,
    Deserialize,
    JsonSchema,
    Display,
    AsRefStr,
    EnumString,
    VariantArray,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum McpTransport {
    /// Local subprocess communicating via stdin/stdout JSON-RPC
    #[default]
    Stdio,
    /// Remote Streamable HTTP MCP server
    Http,
    /// Legacy remote Server-Sent Events (SSE) MCP server
    Sse,
}

impl McpTransport {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
        }
    }

    pub const fn is_remote(self) -> bool {
        matches!(self, Self::Http | Self::Sse)
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Stdio => Self::Http,
            Self::Http => Self::Sse,
            Self::Sse => Self::Stdio,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::Stdio => Self::Sse,
            Self::Http => Self::Stdio,
            Self::Sse => Self::Http,
        }
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    ValueEnum,
    Serialize,
    Deserialize,
    JsonSchema,
    Display,
    AsRefStr,
    EnumString,
    VariantArray,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
pub enum McpClient {
    /// Claude Code (`.mcp.json` / `~/.claude.json`)
    Claude,
    /// Cursor (`.cursor/mcp.json` / `~/.cursor/mcp.json`)
    Cursor,
    /// Pi (`.pi/mcp.json` / `~/.pi/agent/mcp.json`)
    Pi,
    /// Codex (`.codex/config.toml` / `~/.codex/config.toml`)
    Codex,
    /// OpenCode (`opencode.json` / `~/.config/opencode/opencode.json`)
    Opencode,
    /// VS Code (`.vscode/mcp.json`, project scope)
    Vscode,
    /// Antigravity (`.agents/mcp_config.json` / `~/.gemini/config/mcp_config.json`)
    #[serde(alias = "agy")]
    #[strum(to_string = "antigravity", serialize = "agy")]
    Antigravity,
    /// Amp (`.amp/settings.json` / `~/.config/amp/settings.json`)
    #[strum(to_string = "amp")]
    Amp,
}

impl McpClient {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Cursor => "Cursor",
            Self::Pi => "Pi",
            Self::Codex => "Codex",
            Self::Opencode => "OpenCode",
            Self::Vscode => "VS Code",
            Self::Antigravity => "Antigravity",
            Self::Amp => "Amp",
        }
    }

    pub const fn supports_scope(self, scope: InstallScope) -> bool {
        !matches!((self, scope), (Self::Vscode, InstallScope::Global))
    }

    pub const fn supports_transport(self, transport: McpTransport) -> bool {
        !matches!(
            (self, transport),
            (Self::Pi | Self::Antigravity, McpTransport::Sse)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServerConfig {
    /// Optional explicit transport (`stdio`, `http`, or `sse`); inferred from `command` vs `url` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<McpTransport>,
    /// Executable command for `stdio` servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Command arguments for `stdio` servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Optional working directory for `stdio` servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Endpoint URL for `http` / `sse` servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// HTTP headers for `http` / `sse` servers (prefer `${ENV_VAR}` references over literals).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Environment variables passed to the server (prefer `${ENV_VAR}` references over literals).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Whether this server is enabled and synced into target clients.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Optional override list of coding-agent clients that should receive this server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<Vec<McpClient>>,
    /// Optional human-readable description of what this MCP server provides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            transport: None,
            command: None,
            args: Vec::new(),
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::new(),
            enabled: true,
            targets: None,
            description: None,
        }
    }
}

impl McpServerConfig {
    /// Infers the effective transport from explicit `transport` or `command` / `url`.
    pub fn inferred_transport(&self) -> Option<McpTransport> {
        if let Some(t) = self.transport {
            return Some(t);
        }
        match (
            self.command.as_deref().filter(|s| !s.trim().is_empty()),
            self.url.as_deref().filter(|s| !s.trim().is_empty()),
        ) {
            (Some(_), None) => Some(McpTransport::Stdio),
            (None, Some(_)) => Some(McpTransport::Http),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct McpManifest {
    /// Default target coding-agent clients for this scope (auto-detected if empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<McpClient>,
    /// Declared MCP servers keyed by server name.
    #[serde(default, alias = "mcps", skip_serializing_if = "BTreeMap::is_empty")]
    pub servers: BTreeMap<String, McpServerConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpEnvVarStatus {
    pub name: String,
    pub set: bool,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Display, AsRefStr,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum McpTargetSyncState {
    Synced,
    Pending,
    Drifted,
    Collision,
    Skipped,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpTargetStatus {
    pub client: McpClient,
    pub path: String,
    pub state: McpTargetSyncState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Display, AsRefStr,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum McpServerHealth {
    Ok,
    Disabled,
    MissingBinary,
    MissingEnv,
    InvalidConfig,
    Drift,
    ProbeFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpProbeResult {
    pub ok: bool,
    #[serde(rename = "serverName", skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(rename = "serverVersion", skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(rename = "protocolVersion", skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpToolInfo>,
    #[serde(rename = "latencyMs")]
    pub latency_ms: u64,
    #[serde(rename = "authRequired")]
    pub auth_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServerSummary {
    pub name: String,
    pub scope: InstallScope,
    pub transport: McpTransport,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(rename = "resolvedCommand", skip_serializing_if = "Option::is_none")]
    pub resolved_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Redacted environment variable map (sensitive literal values replaced with `••••`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Redacted HTTP header map (sensitive literal values replaced with `••••`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(rename = "envVars", default, skip_serializing_if = "Vec::is_empty")]
    pub env_vars: Vec<McpEnvVarStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<McpTargetStatus>,
    pub health: McpServerHealth,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<McpProbeResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpListReport {
    pub scope: InstallScope,
    #[serde(rename = "manifestPath")]
    pub manifest_path: String,
    #[serde(rename = "defaultTargets", default)]
    pub default_targets: Vec<McpClient>,
    pub servers: Vec<McpServerSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpCheckReport {
    pub ok: bool,
    pub scope: InstallScope,
    #[serde(rename = "manifestPath")]
    pub manifest_path: String,
    pub servers: Vec<McpServerSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Display, AsRefStr,
)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum McpSyncActionKind {
    Created,
    Updated,
    Unchanged,
    Pruned,
    Skipped,
    Collision,
    Drifted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSyncAction {
    pub client: McpClient,
    pub path: String,
    pub server: String,
    pub action: McpSyncActionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSyncReport {
    pub ok: bool,
    pub scope: InstallScope,
    #[serde(rename = "dryRun")]
    pub dry_run: bool,
    pub targets: Vec<McpClient>,
    pub actions: Vec<McpSyncAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
    Display,
    AsRefStr,
)]
pub enum McpSearchProvider {
    #[serde(rename = "mcp-registry")]
    #[strum(serialize = "mcp-registry")]
    McpRegistry,
    #[serde(rename = "github")]
    #[strum(serialize = "github")]
    Github,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSearchResult {
    pub provider: McpSearchProvider,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub transport: McpTransport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(rename = "repositoryUrl", skip_serializing_if = "Option::is_none")]
    pub repository_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stars: Option<u64>,
    #[serde(rename = "alreadyConfigured")]
    pub already_configured: bool,
    #[serde(
        rename = "configuredScopes",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub configured_scopes: Vec<InstallScope>,
    #[serde(rename = "addCommand")]
    pub add_command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSearchWarning {
    pub provider: McpSearchProvider,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSearchReport {
    pub query: String,
    pub total: usize,
    pub results: Vec<McpSearchResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<McpSearchWarning>,
}
