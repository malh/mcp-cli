use std::time::Duration;

use url::Url;

use crate::error::{McpError, Result};

const HTTP_TIMEOUT: Duration = Duration::from_secs(12);
const USER_AGENT: &str = concat!("mcp-cli/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) body: String,
    pub(crate) rate_limit_remaining: Option<u64>,
    pub(crate) retry_after: Option<String>,
}

pub(crate) trait HttpClient: Send + Sync {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse>;
}

pub(crate) struct UreqHttpClient {
    agent: ureq::Agent,
}

impl UreqHttpClient {
    pub(crate) fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl HttpClient for UreqHttpClient {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse> {
        let mut req = self.agent.get(url);
        for &(k, v) in headers {
            req = req.header(k, v);
        }
        let mut resp = req.call().map_err(|e| McpError::RegistryRequest {
            provider: host_label(url),
            detail: e.to_string(),
        })?;
        let status = resp.status().as_u16();
        let rate_limit_remaining = resp
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string());
        let body = resp
            .body_mut()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| McpError::RegistryRequest {
                provider: host_label(url),
                detail: format!("reading response body: {e}"),
            })?;
        Ok(HttpResponse {
            status,
            body,
            rate_limit_remaining,
            retry_after,
        })
    }
}

fn host_label(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "registry".to_string())
}
