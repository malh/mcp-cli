use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use log::debug;
use serde::Deserialize;
use serde_json::Value as JsonValue;
use url::Url;

use crate::env;
use crate::error::{McpError, Result};
use crate::http::{HttpClient, UreqHttpClient};
use crate::mcp::config::{normalized_mcp_name, read_mcp_manifest};
use crate::mcp::types::{
    InstallScope, McpSearchProvider, McpSearchReport, McpSearchResult, McpSearchWarning,
    McpTransport,
};

pub const DEFAULT_MCP_SEARCH_LIMIT: usize = 20;
pub const MAX_MCP_SEARCH_LIMIT: usize = 100;

#[derive(Debug, Clone, Copy)]
pub struct McpSearchOptions {
    pub limit: usize,
    pub offline: bool,
}

impl Default for McpSearchOptions {
    fn default() -> Self {
        Self {
            limit: DEFAULT_MCP_SEARCH_LIMIT,
            offline: false,
        }
    }
}

struct McpSearchContext<'a> {
    client: &'a dyn HttpClient,
    registry_url: &'a str,
    github_api_url: &'a str,
    github_token: Option<&'a str>,
    project_dir: &'a Path,
    global_dir: Option<&'a Path>,
    limit: usize,
}

/// Searches the official MCP Registry and GitHub (`topic:mcp-server`) for MCP servers.
pub fn search_mcps(
    project_dir: &Path,
    global_dir: Option<&Path>,
    query: &str,
    options: McpSearchOptions,
) -> Result<McpSearchReport> {
    if options.offline || *env::MCP_OFFLINE {
        return Err(McpError::OfflineMode {
            action: "search MCP registries".to_string(),
        });
    }
    let client = UreqHttpClient::new();
    let ctx = McpSearchContext {
        client: &client,
        registry_url: &env::MCP_REGISTRY_URL,
        github_api_url: &env::GITHUB_API_URL,
        github_token: env::GITHUB_TOKEN.as_deref(),
        project_dir,
        global_dir,
        limit: options.limit,
    };
    search_mcps_with_context(&ctx, query)
}

fn search_mcps_with_context(ctx: &McpSearchContext<'_>, query: &str) -> Result<McpSearchReport> {
    let trimmed = query.trim();
    let limit = ctx.limit.clamp(1, MAX_MCP_SEARCH_LIMIT);

    let configured_map = collect_configured_scopes(ctx.project_dir, ctx.global_dir);

    let mut warnings = Vec::new();
    let mut combined = Vec::new();
    let mut seen_names: BTreeSet<String> = BTreeSet::new();

    match query_official_registry(ctx.client, ctx.registry_url, trimmed, limit) {
        Ok(items) => {
            for mut item in items {
                let norm = normalized_mcp_name(&item.name);
                if seen_names.insert(norm.clone()) {
                    apply_configured_scopes(&mut item, &configured_map, &norm);
                    combined.push(item);
                }
            }
        }
        Err(err) => {
            debug!("official MCP registry search failed: {err}");
            warnings.push(McpSearchWarning {
                provider: McpSearchProvider::McpRegistry,
                message: err.to_string(),
            });
        }
    }

    match query_github_mcp_servers(
        ctx.client,
        ctx.github_api_url,
        ctx.github_token,
        trimmed,
        limit,
    ) {
        Ok(items) => {
            for mut item in items {
                let norm = normalized_mcp_name(&item.name);
                if seen_names.insert(norm.clone()) {
                    apply_configured_scopes(&mut item, &configured_map, &norm);
                    combined.push(item);
                }
            }
        }
        Err(err) => {
            debug!("GitHub MCP search failed: {err}");
            warnings.push(McpSearchWarning {
                provider: McpSearchProvider::Github,
                message: err.to_string(),
            });
        }
    }

    combined.truncate(limit);
    let total = combined.len();

    Ok(McpSearchReport {
        query: trimmed.to_string(),
        total,
        results: combined,
        warnings,
    })
}

fn collect_configured_scopes(
    project_dir: &Path,
    global_dir: Option<&Path>,
) -> BTreeMap<String, Vec<InstallScope>> {
    let mut map: BTreeMap<String, Vec<InstallScope>> = BTreeMap::new();
    if let Ok(Some(manifest)) = read_mcp_manifest(project_dir) {
        for name in manifest.servers.keys() {
            map.entry(normalized_mcp_name(name))
                .or_default()
                .push(InstallScope::Project);
        }
    }
    if let Some(gdir) = global_dir
        && let Ok(Some(manifest)) = read_mcp_manifest(gdir)
    {
        for name in manifest.servers.keys() {
            let scopes = map.entry(normalized_mcp_name(name)).or_default();
            if !scopes.contains(&InstallScope::Global) {
                scopes.push(InstallScope::Global);
            }
        }
    }
    map
}

fn apply_configured_scopes(
    item: &mut McpSearchResult,
    configured: &BTreeMap<String, Vec<InstallScope>>,
    norm_name: &str,
) {
    if let Some(scopes) = configured.get(norm_name) {
        item.already_configured = !scopes.is_empty();
        item.configured_scopes = scopes.clone();
    }
}

fn query_official_registry(
    client: &dyn HttpClient,
    base_url: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<McpSearchResult>> {
    let mut url =
        Url::parse(&format!("{}/v0/servers", base_url.trim_end_matches('/'))).map_err(|e| {
            McpError::RegistryRequest {
                provider: "mcp-registry".to_string(),
                detail: format!("invalid registry URL: {e}"),
            }
        })?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("limit", &limit.to_string());
        if !query.is_empty() {
            pairs.append_pair("search", query);
        }
    }

    let resp = client.get(url.as_str(), &[("Accept", "application/json")])?;
    if resp.status == 429 {
        return Err(McpError::RateLimited {
            provider: "mcp-registry".to_string(),
            detail: resp
                .retry_after
                .map_or_else(|| "HTTP 429".to_string(), |r| format!("retry after {r}s")),
        });
    }
    if !(200..300).contains(&resp.status) {
        return Err(McpError::RegistryRequest {
            provider: "mcp-registry".to_string(),
            detail: format!("HTTP {}", resp.status),
        });
    }

    let root: JsonValue =
        serde_json::from_str(&resp.body).map_err(|e| McpError::RegistryRequest {
            provider: "mcp-registry".to_string(),
            detail: format!("invalid JSON: {e}"),
        })?;

    let servers_arr = root
        .get("servers")
        .and_then(JsonValue::as_array)
        .or_else(|| root.as_array())
        .cloned()
        .unwrap_or_default();

    let mut results = Vec::new();
    for entry in servers_arr {
        // Official registry v0 wraps each item as `{ "server": { ... }, "_meta": ... }`
        // or returns server objects directly.
        let server_obj = entry.get("server").unwrap_or(&entry);
        if let Some(parsed) = parse_registry_server(server_obj) {
            results.push(parsed);
        }
    }
    Ok(results)
}

fn parse_registry_server(obj: &JsonValue) -> Option<McpSearchResult> {
    let raw_name = obj.get("name")?.as_str()?.trim();
    if raw_name.is_empty() {
        return None;
    }
    let short_name = sanitize_server_name(raw_name.rsplit('/').next().unwrap_or(raw_name));
    if short_name.is_empty() {
        return None;
    }

    let version = obj
        .get("version")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let description = obj
        .get("description")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let repository_url = obj
        .get("repository")
        .and_then(|r| r.get("url"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    // Check remotes first (streamable-http / sse), then packages (npm / pypi / oci).
    if let Some(remotes) = obj.get("remotes").and_then(JsonValue::as_array)
        && let Some(first) = remotes.first()
        && let Some(remote_url) = first
            .get("url")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let rtype = first
            .get("type")
            .and_then(JsonValue::as_str)
            .unwrap_or("streamable-http");
        let transport = if rtype.eq_ignore_ascii_case("sse") {
            McpTransport::Sse
        } else {
            McpTransport::Http
        };
        let add_command = if transport == McpTransport::Sse {
            format!("mcp-cli add {short_name} --transport sse --url {remote_url}")
        } else {
            format!("mcp-cli add {short_name} --url {remote_url}")
        };
        return Some(McpSearchResult {
            provider: McpSearchProvider::McpRegistry,
            name: short_name,
            version,
            description,
            transport,
            url: Some(remote_url.to_string()),
            repository_url,
            stars: None,
            already_configured: false,
            configured_scopes: Vec::new(),
            add_command,
        });
    }

    let add_command = infer_package_add_command(&short_name, obj).unwrap_or_else(|| {
        format!("mcp-cli add {short_name} --command npx --arg -y --arg {raw_name}")
    });

    Some(McpSearchResult {
        provider: McpSearchProvider::McpRegistry,
        name: short_name,
        version,
        description,
        transport: McpTransport::Stdio,
        url: None,
        repository_url,
        stars: None,
        already_configured: false,
        configured_scopes: Vec::new(),
        add_command,
    })
}

fn infer_package_add_command(short_name: &str, obj: &JsonValue) -> Option<String> {
    let packages = obj.get("packages").and_then(JsonValue::as_array)?;
    let pkg = packages.first()?;
    let registry_type = pkg
        .get("registryType")
        .or_else(|| pkg.get("registry_type"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let identifier = pkg
        .get("identifier")
        .or_else(|| pkg.get("name"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    match registry_type.to_ascii_lowercase().as_str() {
        "npm" => Some(format!(
            "mcp-cli add {short_name} --command npx --arg -y --arg {identifier}"
        )),
        "pypi" => Some(format!(
            "mcp-cli add {short_name} --command uvx --arg {identifier}"
        )),
        "oci" | "docker" => Some(format!(
            "mcp-cli add {short_name} --command docker --arg run --arg -i --arg --rm --arg {identifier}"
        )),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct GithubSearchResponse {
    #[serde(default)]
    items: Vec<GithubRepoItem>,
}

#[derive(Debug, Deserialize)]
struct GithubRepoItem {
    #[serde(default)]
    name: String,
    #[serde(default)]
    full_name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    stargazers_count: u64,
}

fn query_github_mcp_servers(
    client: &dyn HttpClient,
    github_api_url: &str,
    github_token: Option<&str>,
    query: &str,
    limit: usize,
) -> Result<Vec<McpSearchResult>> {
    let mut url = Url::parse(&format!(
        "{}/search/repositories",
        github_api_url.trim_end_matches('/')
    ))
    .map_err(|e| McpError::RegistryRequest {
        provider: "github".to_string(),
        detail: format!("invalid GitHub API URL: {e}"),
    })?;

    let q = if query.is_empty() {
        "topic:mcp-server".to_string()
    } else {
        format!("{query} topic:mcp-server")
    };
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("q", &q);
        pairs.append_pair("sort", "stars");
        pairs.append_pair("order", "desc");
        pairs.append_pair("per_page", &limit.min(50).to_string());
    }

    let mut headers: Vec<(&str, &str)> = vec![
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    let auth_header = github_token.map(|t| format!("Bearer {t}"));
    if let Some(ref auth) = auth_header {
        headers.push(("Authorization", auth.as_str()));
    }

    let resp = client.get(url.as_str(), &headers)?;
    if resp.status == 429 || (resp.status == 403 && resp.rate_limit_remaining == Some(0)) {
        return Err(McpError::RateLimited {
            provider: "github".to_string(),
            detail: resp.retry_after.map_or_else(
                || "API rate limit exceeded".to_string(),
                |r| format!("retry after {r}s"),
            ),
        });
    }
    if !(200..300).contains(&resp.status) {
        return Err(McpError::RegistryRequest {
            provider: "github".to_string(),
            detail: format!("HTTP {}", resp.status),
        });
    }

    let parsed: GithubSearchResponse =
        serde_json::from_str(&resp.body).map_err(|e| McpError::RegistryRequest {
            provider: "github".to_string(),
            detail: format!("invalid JSON: {e}"),
        })?;

    let mut results = Vec::with_capacity(parsed.items.len());
    for repo in parsed.items {
        let short_name = sanitize_server_name(&repo.name);
        if short_name.is_empty() {
            continue;
        }
        let repo_url = if repo.html_url.is_empty() {
            None
        } else {
            Some(repo.html_url)
        };
        let pkg_hint = if repo.full_name.is_empty() {
            short_name.clone()
        } else {
            repo.full_name
        };
        results.push(McpSearchResult {
            provider: McpSearchProvider::Github,
            name: short_name.clone(),
            version: None,
            description: repo
                .description
                .map(|d| d.trim().to_string())
                .filter(|d| !d.is_empty()),
            transport: McpTransport::Stdio,
            url: None,
            repository_url: repo_url,
            stars: Some(repo.stargazers_count),
            already_configured: false,
            configured_scopes: Vec::new(),
            add_command: format!(
                "mcp-cli add {short_name} --command npx --arg -y --arg {pkg_hint}"
            ),
        });
    }

    Ok(results)
}

fn sanitize_server_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| matches!(c, '-' | '_'));
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        trimmed.to_string()
    } else {
        format!("mcp-{trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    use super::*;
    use crate::http::HttpResponse;

    struct MockHttpClient {
        registry_body: String,
        github_body: String,
    }

    impl HttpClient for MockHttpClient {
        fn get(&self, url: &str, _headers: &[(&str, &str)]) -> Result<HttpResponse> {
            let body = if url.contains("/v0/servers") {
                self.registry_body.clone()
            } else {
                self.github_body.clone()
            };
            Ok(HttpResponse {
                status: 200,
                body,
                rate_limit_remaining: Some(60),
                retry_after: None,
            })
        }
    }

    #[test]
    fn search_merges_official_registry_and_github_and_marks_configured_servers() {
        let project = TempDir::new().unwrap();
        fs::write(
            project.path().join("mcp-cli.toml"),
            "[servers.context7]\nurl = \"https://mcp.context7.com/mcp\"\n",
        )
        .unwrap();

        let client = MockHttpClient {
            registry_body: r#"{
                "servers": [
                    {
                        "server": {
                            "name": "io.github.upstash/context7",
                            "version": "1.2.0",
                            "description": "Up-to-date docs for LLMs",
                            "remotes": [{ "type": "streamable-http", "url": "https://mcp.context7.com/mcp" }]
                        }
                    },
                    {
                        "server": {
                            "name": "io.github.modelcontextprotocol/filesystem",
                            "version": "0.6.0",
                            "description": "Local filesystem access",
                            "packages": [{ "registryType": "npm", "identifier": "@modelcontextprotocol/server-filesystem" }]
                        }
                    }
                ]
            }"#
            .to_string(),
            github_body: r#"{
                "items": [
                    {
                        "name": "filesystem",
                        "full_name": "modelcontextprotocol/filesystem",
                        "description": "Duplicate of official entry",
                        "html_url": "https://github.com/modelcontextprotocol/filesystem",
                        "stargazers_count": 5000
                    },
                    {
                        "name": "postgres-mcp",
                        "full_name": "example/postgres-mcp",
                        "description": "Postgres MCP server",
                        "html_url": "https://github.com/example/postgres-mcp",
                        "stargazers_count": 1200
                    }
                ]
            }"#
            .to_string(),
        };

        let ctx = McpSearchContext {
            client: &client,
            registry_url: "https://registry.example.test",
            github_api_url: "https://api.github.test",
            github_token: None,
            project_dir: project.path(),
            global_dir: None,
            limit: 10,
        };

        let report = search_mcps_with_context(&ctx, "docs").unwrap();
        assert!(report.warnings.is_empty());
        assert_eq!(report.total, 3);
        assert_eq!(report.results[0].name, "context7");
        assert!(report.results[0].already_configured);
        assert_eq!(
            report.results[0].configured_scopes,
            vec![InstallScope::Project]
        );
        assert_eq!(report.results[0].transport, McpTransport::Http);
        assert_eq!(report.results[1].name, "filesystem");
        assert_eq!(report.results[1].provider, McpSearchProvider::McpRegistry);
        assert_eq!(report.results[2].name, "postgres-mcp");
        assert_eq!(report.results[2].provider, McpSearchProvider::Github);
        assert_eq!(report.results[2].stars, Some(1200));
    }

    #[test]
    fn search_honors_offline_flag() {
        let dir = TempDir::new().unwrap();
        let err = search_mcps(
            dir.path(),
            None,
            "postgres",
            McpSearchOptions {
                limit: 10,
                offline: true,
            },
        )
        .unwrap_err();
        assert!(matches!(err, McpError::OfflineMode { .. }));
    }
}
