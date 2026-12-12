use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, Item, Table, value};
use url::Url;

use crate::error::{McpError, Result};
use crate::mcp::types::{MCP_MANIFEST_FILE, McpClient, McpManifest, McpServerConfig, McpTransport};

const MCP_MANIFEST_HEADER: &str = "# Managed by skills — declarative MCP server configuration\n";

/// Returns the path to `mcp-cli.toml` in `cwd`.
pub fn get_mcp_manifest_path(cwd: &Path) -> PathBuf {
    cwd.join(MCP_MANIFEST_FILE)
}

/// Validates that an MCP server name contains only safe identifier characters (`[A-Za-z0-9_-]`),
/// starting with an ASCII letter or digit.
pub fn assert_safe_mcp_name(name: &str) -> Result<&str> {
    let mut chars = name.chars();
    let valid_first = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let valid_rest = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));

    if name.is_empty() || !valid_first || !valid_rest {
        return Err(McpError::InvalidName {
            kind: "MCP server name".to_string(),
            name: name.to_string(),
        });
    }
    Ok(name)
}

pub(crate) fn normalized_mcp_name(name: &str) -> String {
    name.replace('-', "_").to_ascii_lowercase()
}

/// Validates and normalizes an MCP server config, returning its resolved `McpTransport`.
pub fn validate_mcp_server(name: &str, cfg: &McpServerConfig) -> Result<McpTransport> {
    assert_safe_mcp_name(name)?;

    let command = cfg
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let url = cfg.url.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let transport = match (cfg.transport, command, url) {
        (Some(McpTransport::Stdio), Some(_), None) => McpTransport::Stdio,
        (Some(McpTransport::Stdio), None, _) => {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: "stdio server requires a non-empty `command`".to_string(),
            });
        }
        (Some(McpTransport::Stdio), Some(_), Some(_)) => {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: "stdio server cannot specify `url`".to_string(),
            });
        }
        (Some(t @ (McpTransport::Http | McpTransport::Sse)), None, Some(_)) => t,
        (Some(McpTransport::Http | McpTransport::Sse), _, None) => {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: "http/sse server requires a non-empty `url`".to_string(),
            });
        }
        (Some(McpTransport::Http | McpTransport::Sse), Some(_), Some(_)) => {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: "http/sse server cannot specify `command`".to_string(),
            });
        }
        (None, Some(_), None) => McpTransport::Stdio,
        (None, None, Some(_)) => McpTransport::Http,
        (None, Some(_), Some(_)) => {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: "cannot specify both `command` and `url`".to_string(),
            });
        }
        (None, None, None) => {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: "must specify either `command` (stdio) or `url` (http/sse)".to_string(),
            });
        }
    };

    if transport == McpTransport::Stdio {
        if !cfg.headers.is_empty() {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: "stdio server cannot specify `headers`".to_string(),
            });
        }
    } else {
        if !cfg.args.is_empty() || cfg.cwd.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: "http/sse server cannot specify `args` or `cwd`".to_string(),
            });
        }
        if let Some(raw_url) = url {
            validate_remote_url(name, raw_url)?;
        }
    }

    for k in cfg.env.keys() {
        if k.trim().is_empty() || k.contains('=') {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: format!("invalid environment variable name \"{k}\""),
            });
        }
    }
    for k in cfg.headers.keys() {
        if k.trim().is_empty() || k.contains(':') {
            return Err(McpError::McpInvalidServer {
                name: name.to_string(),
                reason: format!("invalid HTTP header name \"{k}\""),
            });
        }
    }

    Ok(transport)
}

fn validate_remote_url(name: &str, raw_url: &str) -> Result<()> {
    // Allow `${VAR}` placeholders in URLs during static validation by substituting a safe token.
    let probe_url = substitute_url_placeholders(raw_url, |_| "placeholder");
    let parsed = Url::parse(&probe_url).map_err(|e| McpError::McpInvalidServer {
        name: name.to_string(),
        reason: format!("invalid URL: {e}"),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(McpError::McpInvalidServer {
            name: name.to_string(),
            reason: format!(
                "URL scheme \"{}\" is not supported (expected http or https)",
                parsed.scheme()
            ),
        });
    }
    if parsed.host_str().is_none() {
        return Err(McpError::McpInvalidServer {
            name: name.to_string(),
            reason: "URL must include a host".to_string(),
        });
    }
    Ok(())
}

pub(crate) fn substitute_url_placeholders<'a>(
    raw: &str,
    mut substitute: impl FnMut(&str) -> &'a str,
) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 3 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'}' {
                end += 1;
            }
            if end == bytes.len() {
                out.push_str(&raw[i..]);
                break;
            }
            if end > start {
                out.push_str(substitute(&raw[i..=end]));
                i = end + 1;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn dedup_clients(clients: &[McpClient]) -> Vec<McpClient> {
    let mut out = Vec::with_capacity(clients.len());
    for &c in clients {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

pub(super) fn normalize_server(cfg: &McpServerConfig) -> McpServerConfig {
    let command = cfg
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let url = cfg
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let cwd = cfg
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let description = cfg
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let targets = cfg
        .targets
        .as_ref()
        .map(|t| dedup_clients(t))
        .filter(|t| !t.is_empty());

    McpServerConfig {
        transport: cfg.transport,
        command,
        args: cfg.args.clone(),
        cwd,
        url,
        headers: cfg.headers.clone(),
        env: cfg.env.clone(),
        enabled: cfg.enabled,
        targets,
        description,
    }
}

/// Reads and validates `mcp-cli.toml` from `cwd`, returning `Ok(None)` if it does not exist.
pub fn read_mcp_manifest(cwd: &Path) -> Result<Option<McpManifest>> {
    let file_path = get_mcp_manifest_path(cwd);
    if !file_path.exists() {
        return Ok(None);
    }
    let content = xx::file::read_to_string(&file_path)?;
    let mut manifest: McpManifest =
        toml::from_str(&content).map_err(|e| McpError::toml_parse(&file_path, &content, e))?;

    manifest.targets = dedup_clients(&manifest.targets);

    let mut seen_norm: HashMap<String, String> = HashMap::new();
    let mut normalized_servers = BTreeMap::new();
    for (name, cfg) in &manifest.servers {
        let norm_cfg = normalize_server(cfg);
        validate_mcp_server(name, &norm_cfg)?;
        let norm_key = normalized_mcp_name(name);
        if let Some(existing) = seen_norm.insert(norm_key, name.clone()) {
            return Err(McpError::McpServerNameCollision {
                name: name.clone(),
                existing,
            });
        }
        normalized_servers.insert(name.clone(), norm_cfg);
    }
    manifest.servers = normalized_servers;

    Ok(Some(manifest))
}

fn normalized_manifest(manifest: &McpManifest) -> McpManifest {
    let servers = manifest
        .servers
        .iter()
        .map(|(k, v)| (k.clone(), normalize_server(v)))
        .collect();
    McpManifest {
        targets: dedup_clients(&manifest.targets),
        servers,
    }
}

fn set_string_preserving_decor(table: &mut Table, key: &str, new_val: &str) {
    if let Some(existing) = table.get_mut(key).and_then(Item::as_value_mut) {
        let decor = existing.decor().clone();
        let mut next = toml_edit::Value::from(new_val);
        *next.decor_mut() = decor;
        *existing = next;
    } else {
        table[key] = value(new_val);
    }
}

fn set_bool_preserving_decor(table: &mut Table, key: &str, new_val: bool) {
    if let Some(existing) = table.get_mut(key).and_then(Item::as_value_mut) {
        let decor = existing.decor().clone();
        let mut next = toml_edit::Value::from(new_val);
        *next.decor_mut() = decor;
        *existing = next;
    } else {
        table[key] = value(new_val);
    }
}

fn set_string_array_preserving_decor(table: &mut Table, key: &str, values: &[String]) {
    let mut arr = Array::new();
    for s in values {
        arr.push(s.as_str());
    }
    if let Some(existing) = table.get_mut(key).and_then(Item::as_value_mut) {
        let decor = existing.decor().clone();
        let mut next = toml_edit::Value::Array(arr);
        *next.decor_mut() = decor;
        *existing = next;
    } else {
        table[key] = value(arr);
    }
}

fn update_string_map_table(table: &mut Table, key: &str, map: &BTreeMap<String, String>) {
    if map.is_empty() {
        table.remove(key);
        return;
    }
    if !table.get(key).is_some_and(Item::is_table) {
        table[key] = Item::Table(Table::new());
    }
    if let Some(sub) = table.get_mut(key).and_then(Item::as_table_mut) {
        let stale: Vec<String> = sub
            .iter()
            .map(|(k, _)| k.to_string())
            .filter(|k| !map.contains_key(k))
            .collect();
        for k in stale {
            sub.remove(&k);
        }
        for (k, v) in map {
            set_string_preserving_decor(sub, k, v);
        }
    }
}

fn update_server_table(table: &mut Table, cfg: &McpServerConfig) {
    match cfg.transport {
        Some(t) => set_string_preserving_decor(table, "transport", t.as_ref()),
        None => {
            table.remove("transport");
        }
    }
    match &cfg.command {
        Some(cmd) => set_string_preserving_decor(table, "command", cmd),
        None => {
            table.remove("command");
        }
    }
    if cfg.args.is_empty() {
        table.remove("args");
    } else {
        set_string_array_preserving_decor(table, "args", &cfg.args);
    }
    match &cfg.cwd {
        Some(cwd) => set_string_preserving_decor(table, "cwd", cwd),
        None => {
            table.remove("cwd");
        }
    }
    match &cfg.url {
        Some(url) => set_string_preserving_decor(table, "url", url),
        None => {
            table.remove("url");
        }
    }
    match &cfg.description {
        Some(desc) => set_string_preserving_decor(table, "description", desc),
        None => {
            table.remove("description");
        }
    }
    if !cfg.enabled || table.contains_key("enabled") {
        set_bool_preserving_decor(table, "enabled", cfg.enabled);
    }
    match &cfg.targets {
        Some(targets) if !targets.is_empty() => {
            let names: Vec<String> = targets.iter().map(ToString::to_string).collect();
            set_string_array_preserving_decor(table, "targets", &names);
        }
        _ => {
            table.remove("targets");
        }
    }
    update_string_map_table(table, "env", &cfg.env);
    update_string_map_table(table, "headers", &cfg.headers);
}

fn server_config_to_table(cfg: &McpServerConfig) -> Table {
    let mut table = Table::new();
    update_server_table(&mut table, cfg);
    table
}

/// Writes `mcp-cli.toml`, preserving existing comments and formatting via `toml_edit`
/// whenever updating an existing file.
pub fn write_mcp_manifest(cwd: &Path, manifest: &McpManifest) -> Result<()> {
    let file_path = get_mcp_manifest_path(cwd);
    let normalized = normalized_manifest(manifest);

    // Validate before touching disk.
    let mut seen_norm: HashMap<String, String> = HashMap::new();
    for (name, cfg) in &normalized.servers {
        validate_mcp_server(name, cfg)?;
        let norm_key = normalized_mcp_name(name);
        if let Some(existing) = seen_norm.insert(norm_key, name.clone()) {
            return Err(McpError::McpServerNameCollision {
                name: name.clone(),
                existing,
            });
        }
    }

    if let Some(parent) = file_path.parent() {
        xx::file::mkdirp(parent)?;
    }

    if file_path.exists() {
        let existing = xx::file::read_to_string(&file_path)?;
        let mut doc: DocumentMut = existing
            .parse()
            .map_err(|e| McpError::toml_edit(&file_path, &existing, e))?;

        if normalized.targets.is_empty() {
            doc.remove("targets");
        } else {
            let names: Vec<String> = normalized.targets.iter().map(ToString::to_string).collect();
            set_string_array_preserving_decor(doc.as_table_mut(), "targets", &names);
        }

        let section_key = if doc.get("servers").is_none() && doc.get("mcps").is_some() {
            "mcps"
        } else {
            "servers"
        };

        if normalized.servers.is_empty() {
            doc.remove(section_key);
        } else {
            if !doc.get(section_key).is_some_and(Item::is_table) {
                let mut tbl = Table::new();
                tbl.set_implicit(true);
                doc[section_key] = Item::Table(tbl);
            }
            if let Some(servers_tbl) = doc.get_mut(section_key).and_then(Item::as_table_mut) {
                let stale: Vec<String> = servers_tbl
                    .iter()
                    .map(|(k, _)| k.to_string())
                    .filter(|k| !normalized.servers.contains_key(k))
                    .collect();
                for k in stale {
                    servers_tbl.remove(&k);
                }
                for (name, cfg) in &normalized.servers {
                    if let Some(existing_tbl) = servers_tbl
                        .get_mut(name.as_str())
                        .and_then(Item::as_table_mut)
                    {
                        update_server_table(existing_tbl, cfg);
                    } else {
                        servers_tbl[name.as_str()] = Item::Table(server_config_to_table(cfg));
                    }
                }
            }
        }

        let mut rendered = doc.to_string();
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        xx::file::write(&file_path, rendered)?;
        return Ok(());
    }

    let body = toml::to_string_pretty(&normalized)?;
    let mut content = String::with_capacity(MCP_MANIFEST_HEADER.len() + body.len() + 1);
    content.push_str(MCP_MANIFEST_HEADER);
    content.push_str(&body);
    if !content.ends_with('\n') {
        content.push('\n');
    }
    xx::file::write(&file_path, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn mcp_toml_round_trip_and_comment_preservation() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("mcp-cli.toml"),
            concat!(
                "# Team MCP servers\n",
                "targets = [\"claude\", \"pi\"] # default agents\n\n",
                "# Local filesystem tool\n",
                "[servers.filesystem]\n",
                "command = \"npx\" # node runner\n",
                "args = [\"-y\", \"@modelcontextprotocol/server-filesystem\", \".\"]\n",
            ),
        )
        .unwrap();

        let mut manifest = read_mcp_manifest(dir.path()).unwrap().unwrap();
        assert_eq!(manifest.targets, vec![McpClient::Claude, McpClient::Pi]);
        assert!(manifest.servers.contains_key("filesystem"));

        manifest.servers.insert(
            "docs".to_string(),
            McpServerConfig {
                transport: Some(McpTransport::Http),
                url: Some("https://example.com/mcp".to_string()),
                headers: BTreeMap::from([(
                    "Authorization".to_string(),
                    "Bearer ${DOCS_TOKEN}".to_string(),
                )]),
                description: Some("Product docs".to_string()),
                ..Default::default()
            },
        );
        write_mcp_manifest(dir.path(), &manifest).unwrap();

        let raw = fs::read_to_string(dir.path().join("mcp-cli.toml")).unwrap();
        assert!(raw.contains("# Team MCP servers"));
        assert!(raw.contains("# default agents"));
        assert!(raw.contains("# Local filesystem tool"));
        assert!(raw.contains("# node runner"));

        let reparsed = read_mcp_manifest(dir.path()).unwrap().unwrap();
        assert_eq!(reparsed, manifest);
    }

    #[test]
    fn validation_rejects_invalid_configs_and_dash_underscore_collisions() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("mcp-cli.toml"),
            concat!(
                "[servers.my-server]\n",
                "command = \"echo\"\n",
                "[servers.my_server]\n",
                "command = \"echo\"\n",
            ),
        )
        .unwrap();
        assert!(matches!(
            read_mcp_manifest(dir.path()),
            Err(McpError::McpServerNameCollision { .. })
        ));

        let mixed = McpServerConfig {
            command: Some("npx".to_string()),
            url: Some("https://example.com/mcp".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            validate_mcp_server("bad", &mixed),
            Err(McpError::McpInvalidServer { .. })
        ));

        let bad_scheme = McpServerConfig {
            url: Some("ftp://example.com/mcp".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            validate_mcp_server("bad-url", &bad_scheme),
            Err(McpError::McpInvalidServer { .. })
        ));
    }
}
