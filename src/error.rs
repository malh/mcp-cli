use std::path::{Path, PathBuf};

use miette::{Diagnostic, NamedSource, SourceSpan};
use thiserror::Error;

pub type Result<T> = std::result::Result<T, McpError>;

#[derive(Debug, Error, Diagnostic)]
pub enum McpError {
    #[error("Invalid working directory {}: {reason}", path.display())]
    #[diagnostic(
        code(mcp::cli::invalid_working_dir),
        help("Pass an existing directory to `-C/--cd`")
    )]
    InvalidWorkingDir { path: PathBuf, reason: String },

    #[error("Invalid {kind}: \"{name}\"")]
    #[diagnostic(
        code(mcp::config::invalid_name),
        help(
            "MCP server names must start with an ASCII letter or digit and contain only [A-Za-z0-9_-]"
        )
    )]
    InvalidName { kind: String, name: String },

    #[error("Failed to parse TOML file: {message}")]
    #[diagnostic(
        code(mcp::config::toml_parse),
        help("Check the syntax of mcp-cli.toml at the highlighted location")
    )]
    TomlParse {
        message: String,
        #[source_code]
        src: NamedSource<String>,
        #[label("parse error here")]
        span: Option<SourceSpan>,
    },

    #[error("Failed to serialize TOML: {0}")]
    #[diagnostic(code(mcp::config::toml_serialize))]
    TomlSerialize(#[from] toml::ser::Error),

    #[error("Failed to serialize/deserialize JSON: {0}")]
    #[diagnostic(code(mcp::json))]
    Json(#[from] serde_json::Error),

    #[error("Cannot {action} while offline")]
    #[diagnostic(
        code(mcp::network::offline),
        help("Unset MCP_OFFLINE or omit --offline to query online MCP registries")
    )]
    OfflineMode { action: String },

    #[error("Registry request to {provider} failed: {detail}")]
    #[diagnostic(
        code(mcp::search::request_failed),
        help("Check network connectivity or registry availability")
    )]
    RegistryRequest { provider: String, detail: String },

    #[error("Rate limit exceeded on {provider}: {detail}")]
    #[diagnostic(
        code(mcp::search::rate_limited),
        help("Set GITHUB_TOKEN or GH_TOKEN to increase GitHub API rate limits, or retry shortly")
    )]
    RateLimited { provider: String, detail: String },

    #[error("Failed to generate shell completions: {detail}")]
    #[diagnostic(
        code(mcp::cli::completion_failed),
        help("Run `mcp-cli completion --help` for supported shells and installation options")
    )]
    CompletionFailed { detail: String },

    #[error("MCP server \"{name}\" is already declared in mcp-cli.toml")]
    #[diagnostic(
        code(mcp::server::already_exists),
        help(
            "Choose a different name, remove it first with `mcp-cli remove {name}`, or edit mcp-cli.toml"
        )
    )]
    McpServerAlreadyExists { name: String },

    #[error("MCP server \"{name}\" is not declared in mcp-cli.toml")]
    #[diagnostic(
        code(mcp::server::not_found),
        help("Run `mcp-cli list` to inspect configured MCP servers")
    )]
    McpServerNotFound { name: String },

    #[error("Invalid MCP server \"{name}\": {reason}")]
    #[diagnostic(
        code(mcp::server::invalid),
        help(
            "Stdio servers require `command` (no `url`); HTTP/SSE servers require `url` (no `command`)"
        )
    )]
    McpInvalidServer { name: String, reason: String },

    #[error("MCP server name \"{name}\" collides with \"{existing}\" when normalizing '-' and '_'")]
    #[diagnostic(
        code(mcp::server::name_collision),
        help("Clients like Pi treat '-' and '_' interchangeably; rename one of the two servers")
    )]
    McpServerNameCollision { name: String, existing: String },

    #[error("Invalid {flag} \"{value}\": expected {expected}")]
    #[diagnostic(
        code(mcp::cli::invalid_flag),
        help("Pass values in `{expected}` format")
    )]
    McpInvalidFlag {
        flag: String,
        value: String,
        expected: String,
    },

    #[error("Invalid JSON in client MCP config {}: {reason}", path.display())]
    #[diagnostic(
        code(mcp::sync::invalid_client_json),
        help("Fix the JSON syntax in the target client config file before syncing")
    )]
    McpClientJson { path: PathBuf, reason: String },

    #[error("Cannot sync Amp: {} uses the unsupported JSONC settings format", path.display())]
    #[diagnostic(
        code(mcp::sync::amp_jsonc),
        help("Use settings.json for Amp sync after safely converting your JSONC settings")
    )]
    AmpJsoncSettings { path: PathBuf },

    #[error("Cannot sync Amp: both {} and {} exist", json.display(), jsonc.display())]
    #[diagnostic(
        code(mcp::sync::ambiguous_amp_settings),
        help("Consolidate your Amp settings into a single settings.json before syncing")
    )]
    AmbiguousAmpSettings { json: PathBuf, jsonc: PathBuf },

    #[error("Cannot sync `{server}` to Amp: Amp does not support stdio `cwd`")]
    #[diagnostic(
        code(mcp::sync::amp_cwd),
        help("Remove `cwd` or route this server to a client that supports it")
    )]
    AmpUnsupportedCwd { server: String },

    #[error("Cannot sync `{server}` to Amp: `{key}` must not contain a literal credential")]
    #[diagnostic(
        code(mcp::sync::amp_literal_credential),
        help("Use a ${{VAR}} reference for the credential")
    )]
    AmpLiteralCredential { server: String, key: String },

    #[error("Cannot sync global Amp settings to the project settings path {}", path.display())]
    #[diagnostic(
        code(mcp::sync::amp_global_project_destination),
        help("Use separate settings files for project and global Amp sync")
    )]
    AmpGlobalProjectDestination { path: PathBuf },

    #[error("Amp settings changed while syncing: {}", path.display())]
    #[diagnostic(
        code(mcp::sync::amp_settings_changed),
        help("Retry sync after saving your Amp settings")
    )]
    AmpSettingsChanged { path: PathBuf },

    #[error("Cannot sync project Amp settings through symlink {}", path.display())]
    #[diagnostic(
        code(mcp::sync::amp_project_symlink),
        help("Use regular project settings files or select global scope explicitly")
    )]
    AmpProjectSymlink { path: PathBuf },

    #[error(transparent)]
    #[diagnostic(code(mcp::io))]
    Xx(#[from] xx::XXError),

    #[error("I/O error ({context}): {source}")]
    #[diagnostic(code(mcp::io))]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl McpError {
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    pub fn toml_parse(path: &Path, content: &str, err: toml::de::Error) -> Self {
        let span = err.span().map(|r| SourceSpan::from(r.start..r.end));
        Self::TomlParse {
            message: err.message().to_string(),
            src: NamedSource::new(path.display().to_string(), content.to_string()),
            span,
        }
    }

    pub fn toml_edit(path: &Path, content: &str, err: toml_edit::TomlError) -> Self {
        let span = err.span().map(|r| SourceSpan::from(r.start..r.end));
        Self::TomlParse {
            message: err.message().to_string(),
            src: NamedSource::new(path.display().to_string(), content.to_string()),
            span,
        }
    }
}
