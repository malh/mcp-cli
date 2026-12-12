use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value as JsonValue, json};

use crate::env;
use crate::mcp::config::validate_mcp_server;
use crate::mcp::redact::expand_env_refs;
use crate::mcp::types::{
    DEFAULT_PROBE_TIMEOUT_SECS, McpProbeResult, McpServerConfig, McpToolInfo, McpTransport,
};

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const USER_AGENT: &str = concat!("mcp-cli/", env!("CARGO_PKG_VERSION"));
const MAX_STDERR_BYTES: usize = 4096;
const MAX_HTTP_BODY_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct ProbeOptions {
    pub timeout: Duration,
    pub offline: bool,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(DEFAULT_PROBE_TIMEOUT_SECS),
            offline: false,
        }
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn terminate(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Runs a bounded JSON-RPC `initialize` + `tools/list` health probe against an MCP server.
pub fn probe_mcp_server(
    name: &str,
    cfg: &McpServerConfig,
    workspace_dir: &Path,
    options: ProbeOptions,
) -> McpProbeResult {
    let started = Instant::now();
    let transport = match validate_mcp_server(name, cfg) {
        Ok(t) => t,
        Err(err) => {
            return failed_probe(started, err.to_string(), false);
        }
    };

    match transport {
        McpTransport::Stdio => probe_stdio(cfg, workspace_dir, options.timeout, started),
        McpTransport::Http | McpTransport::Sse => probe_http(cfg, options, started),
    }
}

fn failed_probe(started: Instant, error: String, auth_required: bool) -> McpProbeResult {
    McpProbeResult {
        ok: false,
        server_name: None,
        server_version: None,
        protocol_version: None,
        capabilities: Vec::new(),
        tools: Vec::new(),
        latency_ms: elapsed_ms(started),
        auth_required,
        error: Some(error),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn initialize_payload() -> JsonValue {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "skills",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    })
}

fn initialized_notification_payload() -> JsonValue {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    })
}

fn tools_list_payload() -> JsonValue {
    json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    })
}

fn probe_stdio(
    cfg: &McpServerConfig,
    workspace_dir: &Path,
    timeout: Duration,
    started: Instant,
) -> McpProbeResult {
    let Some(cmd_raw) = cfg.command.as_deref() else {
        return failed_probe(started, "missing stdio command".to_string(), false);
    };

    let Some(resolved) = env::resolve_executable(cmd_raw, workspace_dir) else {
        return failed_probe(
            started,
            format!("command \"{cmd_raw}\" not found on PATH"),
            false,
        );
    };

    let mut missing_vars = Vec::new();
    let mut expanded_args = Vec::with_capacity(cfg.args.len());
    for arg in &cfg.args {
        let (exp, miss) = expand_env_refs(arg);
        missing_vars.extend(miss);
        expanded_args.push(exp);
    }

    let mut expanded_env = Vec::with_capacity(cfg.env.len());
    for (k, v) in &cfg.env {
        let (exp, miss) = expand_env_refs(v);
        missing_vars.extend(miss);
        expanded_env.push((k.clone(), exp));
    }

    if !missing_vars.is_empty() {
        missing_vars.sort();
        missing_vars.dedup();
        return failed_probe(
            started,
            format!(
                "missing required environment variable(s): {}",
                missing_vars.join(", ")
            ),
            false,
        );
    }

    let mut command = Command::new(&resolved);
    command
        .args(&expanded_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(cwd_raw) = cfg.cwd.as_deref() {
        let (cwd_exp, _) = expand_env_refs(cwd_raw);
        let expanded_path = env::expand_home_path(&cwd_exp);
        let final_cwd = if expanded_path.is_absolute() {
            expanded_path
        } else {
            workspace_dir.join(expanded_path)
        };
        if !final_cwd.is_dir() {
            return failed_probe(
                started,
                format!("working directory does not exist: {}", final_cwd.display()),
                false,
            );
        }
        command.current_dir(final_cwd);
    } else {
        command.current_dir(workspace_dir);
    }

    for (k, v) in &expanded_env {
        command.env(k, v);
    }

    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(err) => {
            return failed_probe(
                started,
                format!("failed to spawn \"{}\": {err}", resolved.display()),
                false,
            );
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        let mut guard = ChildGuard::new(child);
        guard.terminate();
        return failed_probe(started, "failed to open child stdin".to_string(), false);
    };
    let Some(stdout) = child.stdout.take() else {
        let mut guard = ChildGuard::new(child);
        guard.terminate();
        return failed_probe(started, "failed to open child stdout".to_string(), false);
    };
    let stderr = child.stderr.take();

    let mut guard = ChildGuard::new(child);

    let (line_tx, line_rx) = mpsc::channel::<String>();
    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut buf = String::new();
        loop {
            buf.clear();
            match reader.read_line(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line_tx.send(buf.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let stderr_thread = thread::spawn(move || -> String {
        let Some(mut err_pipe) = stderr else {
            return String::new();
        };
        let mut collected = Vec::new();
        let mut chunk = [0u8; 512];
        while collected.len() < MAX_STDERR_BYTES {
            match err_pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let take = n.min(MAX_STDERR_BYTES - collected.len());
                    collected.extend_from_slice(&chunk[..take]);
                }
            }
        }
        String::from_utf8_lossy(&collected).trim().to_string()
    });

    let deadline = started + timeout;

    let result = (|| -> Result<McpProbeResult, String> {
        write_json_line(&mut stdin, &initialize_payload())
            .map_err(|e| format!("failed to send initialize: {e}"))?;

        let init_msg = wait_for_jsonrpc_id(&line_rx, 1, deadline)?;
        if let Some(err_obj) = init_msg.get("error") {
            return Err(format!(
                "initialize returned error: {}",
                format_jsonrpc_error(err_obj)
            ));
        }

        let (server_name, server_version, protocol_version, capabilities) =
            parse_initialize_result(init_msg.get("result"));

        let _ = write_json_line(&mut stdin, &initialized_notification_payload());

        let mut tools = Vec::new();
        if write_json_line(&mut stdin, &tools_list_payload()).is_ok()
            && let Ok(tools_msg) = wait_for_jsonrpc_id(&line_rx, 2, deadline)
            && tools_msg.get("error").is_none()
        {
            tools = parse_tools_result(tools_msg.get("result"));
        }

        Ok(McpProbeResult {
            ok: true,
            server_name,
            server_version,
            protocol_version,
            capabilities,
            tools,
            latency_ms: elapsed_ms(started),
            auth_required: false,
            error: None,
        })
    })();

    drop(stdin);
    guard.terminate();
    let _ = stdout_thread.join();
    let stderr_tail = stderr_thread.join().unwrap_or_default();

    match result {
        Ok(probe) => probe,
        Err(mut err) => {
            if !stderr_tail.is_empty() {
                err.push_str(&format!(" (stderr: {stderr_tail})"));
            }
            failed_probe(started, err, false)
        }
    }
}

fn write_json_line(stdin: &mut impl Write, payload: &JsonValue) -> std::io::Result<()> {
    let encoded = serde_json::to_string(payload).map_err(std::io::Error::other)?;
    stdin.write_all(encoded.as_bytes())?;
    stdin.write_all(b"\n")?;
    stdin.flush()
}

fn wait_for_jsonrpc_id(
    rx: &mpsc::Receiver<String>,
    expected_id: i64,
    deadline: Instant,
) -> Result<JsonValue, String> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("timed out waiting for MCP server response".to_string());
        }
        let remaining = deadline.saturating_duration_since(now);
        match rx.recv_timeout(remaining) {
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<JsonValue>(trimmed) else {
                    continue;
                };
                if val.get("id").and_then(JsonValue::as_i64) == Some(expected_id) {
                    return Ok(val);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err("timed out waiting for MCP server response".to_string());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("server exited before replying to JSON-RPC request".to_string());
            }
        }
    }
}

fn probe_http(cfg: &McpServerConfig, options: ProbeOptions, started: Instant) -> McpProbeResult {
    if options.offline {
        return failed_probe(
            started,
            "offline mode — remote MCP probe skipped".to_string(),
            false,
        );
    }
    let Some(url_raw) = cfg.url.as_deref() else {
        return failed_probe(started, "missing remote MCP URL".to_string(), false);
    };

    let mut missing_vars = Vec::new();
    let (url, url_missing) = expand_env_refs(url_raw);
    missing_vars.extend(url_missing);

    let mut headers = Vec::with_capacity(cfg.headers.len());
    for (k, v) in &cfg.headers {
        let (exp, miss) = expand_env_refs(v);
        missing_vars.extend(miss);
        headers.push((k.clone(), exp));
    }

    if !missing_vars.is_empty() {
        missing_vars.sort();
        missing_vars.dedup();
        return failed_probe(
            started,
            format!(
                "missing required environment variable(s): {}",
                missing_vars.join(", ")
            ),
            false,
        );
    }

    let agent_cfg = ureq::Agent::config_builder()
        .timeout_global(Some(options.timeout))
        .http_status_as_error(false)
        .user_agent(USER_AGENT)
        .build();
    let agent = ureq::Agent::new_with_config(agent_cfg);

    let (init_status, session_id, init_body) =
        match send_http_jsonrpc(&agent, &url, &headers, None, &initialize_payload()) {
            Ok(res) => res,
            Err(err) => return failed_probe(started, err, false),
        };

    if init_status == 401 || init_status == 403 {
        return failed_probe(
            started,
            format!("authentication required (HTTP {init_status})"),
            true,
        );
    }
    if !(200..300).contains(&init_status) {
        return failed_probe(
            started,
            format!("server returned HTTP {init_status}"),
            false,
        );
    }

    let Some(init_msg) = parse_jsonrpc_http_body(&init_body, Some(1)) else {
        return failed_probe(
            started,
            "could not parse JSON-RPC initialize response from HTTP endpoint".to_string(),
            false,
        );
    };

    if let Some(err_obj) = init_msg.get("error") {
        return failed_probe(
            started,
            format!(
                "initialize returned error: {}",
                format_jsonrpc_error(err_obj)
            ),
            false,
        );
    }

    let (server_name, server_version, protocol_version, capabilities) =
        parse_initialize_result(init_msg.get("result"));

    let _ = send_http_jsonrpc(
        &agent,
        &url,
        &headers,
        session_id.as_deref(),
        &initialized_notification_payload(),
    );

    let mut tools = Vec::new();
    if let Ok((tools_status, _, tools_body)) = send_http_jsonrpc(
        &agent,
        &url,
        &headers,
        session_id.as_deref(),
        &tools_list_payload(),
    ) && (200..300).contains(&tools_status)
        && let Some(tools_msg) = parse_jsonrpc_http_body(&tools_body, Some(2))
        && tools_msg.get("error").is_none()
    {
        tools = parse_tools_result(tools_msg.get("result"));
    }

    McpProbeResult {
        ok: true,
        server_name,
        server_version,
        protocol_version,
        capabilities,
        tools,
        latency_ms: elapsed_ms(started),
        auth_required: false,
        error: None,
    }
}

fn send_http_jsonrpc(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(String, String)],
    session_id: Option<&str>,
    payload: &JsonValue,
) -> Result<(u16, Option<String>, String), String> {
    let mut req = agent
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json");
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let body_str = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    let mut resp = req
        .send(body_str)
        .map_err(|e| format!("HTTP request failed: {e}"))?;
    let status = resp.status().as_u16();
    let returned_session = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let text = resp
        .body_mut()
        .with_config()
        .limit(MAX_HTTP_BODY_BYTES)
        .read_to_string()
        .map_err(|e| format!("failed reading HTTP response body: {e}"))?;
    Ok((status, returned_session, text))
}

pub(crate) fn parse_jsonrpc_http_body(body: &str, expected_id: Option<i64>) -> Option<JsonValue> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<JsonValue>(trimmed) {
        if expected_id.is_none() || val.get("id").and_then(JsonValue::as_i64) == expected_id {
            return Some(val);
        }
        return Some(val);
    }

    // Parse SSE `data: <json>` frames (streamable HTTP responses often wrap JSON-RPC in SSE).
    let mut data_buf = String::new();
    let mut fallback: Option<JsonValue> = None;
    for line in trimmed.lines() {
        let l = line.trim_end_matches('\r');
        if let Some(rest) = l.strip_prefix("data:") {
            if !data_buf.is_empty() {
                data_buf.push('\n');
            }
            data_buf.push_str(rest.trim_start());
        } else if l.is_empty() && !data_buf.is_empty() {
            if let Ok(val) = serde_json::from_str::<JsonValue>(&data_buf) {
                if expected_id.is_none() || val.get("id").and_then(JsonValue::as_i64) == expected_id
                {
                    return Some(val);
                }
                fallback = Some(val);
            }
            data_buf.clear();
        }
    }
    if !data_buf.is_empty()
        && let Ok(val) = serde_json::from_str::<JsonValue>(&data_buf)
    {
        return Some(val);
    }
    fallback
}

fn parse_initialize_result(
    result: Option<&JsonValue>,
) -> (Option<String>, Option<String>, Option<String>, Vec<String>) {
    let Some(obj) = result.and_then(JsonValue::as_object) else {
        return (None, None, None, Vec::new());
    };
    let protocol_version = obj
        .get("protocolVersion")
        .and_then(JsonValue::as_str)
        .map(ToString::to_string);
    let server_info = obj.get("serverInfo").and_then(JsonValue::as_object);
    let server_name = server_info
        .and_then(|s| s.get("name"))
        .and_then(JsonValue::as_str)
        .map(ToString::to_string);
    let server_version = server_info
        .and_then(|s| s.get("version"))
        .and_then(JsonValue::as_str)
        .map(ToString::to_string);
    let mut capabilities: Vec<String> = obj
        .get("capabilities")
        .and_then(JsonValue::as_object)
        .map(|caps| caps.keys().cloned().collect())
        .unwrap_or_default();
    capabilities.sort();
    (server_name, server_version, protocol_version, capabilities)
}

fn parse_tools_result(result: Option<&JsonValue>) -> Vec<McpToolInfo> {
    let Some(tools) = result
        .and_then(JsonValue::as_object)
        .and_then(|o| o.get("tools"))
        .and_then(JsonValue::as_array)
    else {
        return Vec::new();
    };
    tools
        .iter()
        .filter_map(|t| {
            let name = t.get("name")?.as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            let description = t
                .get("description")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            Some(McpToolInfo {
                name: name.to_string(),
                description,
            })
        })
        .collect()
}

fn format_jsonrpc_error(err: &JsonValue) -> String {
    if let Some(msg) = err.get("message").and_then(JsonValue::as_str) {
        if let Some(code) = err.get("code").and_then(JsonValue::as_i64) {
            return format!("{msg} (code {code})");
        }
        return msg.to_string();
    }
    err.to_string()
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn parse_sse_wrapped_jsonrpc_body() {
        let sse = concat!(
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\",\"serverInfo\":{\"name\":\"demo\",\"version\":\"1.0.0\"},\"capabilities\":{\"tools\":{}}}}\n\n",
        );
        let parsed = parse_jsonrpc_http_body(sse, Some(1)).unwrap();
        let (name, ver, proto, caps) = parse_initialize_result(parsed.get("result"));
        assert_eq!(name.as_deref(), Some("demo"));
        assert_eq!(ver.as_deref(), Some("1.0.0"));
        assert_eq!(proto.as_deref(), Some("2025-03-26"));
        assert_eq!(caps, vec!["tools"]);
    }

    #[test]
    fn http_probe_honors_offline_mode() {
        let dir = TempDir::new().unwrap();
        let cfg = McpServerConfig {
            transport: Some(McpTransport::Http),
            url: Some("https://example.com/mcp".to_string()),
            ..Default::default()
        };
        let res = probe_mcp_server(
            "docs",
            &cfg,
            dir.path(),
            ProbeOptions {
                timeout: Duration::from_secs(2),
                offline: true,
            },
        );
        assert!(!res.ok);
        assert!(res.error.as_deref().unwrap_or("").contains("offline"));
    }

    #[cfg(unix)]
    #[test]
    fn stdio_probe_performs_initialize_and_tools_list_against_mock_script() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let script_path = dir.path().join("mock-mcp.sh");
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"mock-mcp","version":"0.4.2"},"capabilities":{"tools":{},"resources":{}}}}'
      ;;
    *'"method":"tools/list"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read_doc","description":"Reads a documentation page"},{"name":"search_code","description":"Searches project code"}]}}'
      ;;
  esac
done
"#;
        fs::write(&script_path, script).unwrap();
        let mut perms = fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms).unwrap();

        let cfg = McpServerConfig {
            command: Some(script_path.display().to_string()),
            ..Default::default()
        };
        let res = probe_mcp_server(
            "mock",
            &cfg,
            dir.path(),
            ProbeOptions {
                timeout: Duration::from_secs(3),
                offline: false,
            },
        );
        assert!(res.ok, "probe failed: {:?}", res.error);
        assert_eq!(res.server_name.as_deref(), Some("mock-mcp"));
        assert_eq!(res.server_version.as_deref(), Some("0.4.2"));
        assert_eq!(res.capabilities, vec!["resources", "tools"]);
        assert_eq!(res.tools.len(), 2);
        assert_eq!(res.tools[0].name, "read_doc");
        assert_eq!(res.tools[1].name, "search_code");
    }

    #[cfg(unix)]
    #[test]
    fn stdio_probe_enforces_bounded_timeout() {
        let dir = TempDir::new().unwrap();
        let cfg = McpServerConfig {
            command: Some("/bin/sleep".to_string()),
            args: vec!["10".to_string()],
            ..Default::default()
        };
        let started = Instant::now();
        let res = probe_mcp_server(
            "slow",
            &cfg,
            dir.path(),
            ProbeOptions {
                timeout: Duration::from_millis(150),
                offline: false,
            },
        );
        assert!(!res.ok);
        assert!(res.error.as_deref().unwrap_or("").contains("timed out"));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "probe took too long: {:?}",
            started.elapsed()
        );
    }
}
