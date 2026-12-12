use std::collections::{BTreeMap, BTreeSet};

use crate::env;
use crate::mcp::types::{McpEnvVarStatus, McpServerConfig};

const MASK: &str = "••••";

const SENSITIVE_KEY_TOKENS: &[&str] = &[
    "TOKEN",
    "SECRET",
    "KEY",
    "PASSWORD",
    "PASS",
    "AUTH",
    "CREDENTIAL",
    "COOKIE",
    "PRIVATE",
    "BEARER",
    "APIKEY",
    "SESSION",
];

/// Returns true if a header or environment variable name likely holds a secret.
pub(crate) fn is_sensitive_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    has_sensitive_token(&upper) || upper.contains("PAT")
}

fn has_sensitive_token(upper: &str) -> bool {
    SENSITIVE_KEY_TOKENS.iter().any(|tok| upper.contains(tok))
}

pub(crate) fn is_amp_sensitive_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    has_sensitive_token(&upper)
        || upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| {
                matches!(
                    part,
                    "PAT" | "GITHUBPAT" | "AZUREDEVPAT" | "AZUREDEVPATVALUE"
                )
            })
}

/// Whether a sensitive Amp value is empty or supplied by a single reference.
pub(crate) fn is_amp_credential_ref(value: &str, is_header: bool) -> bool {
    let value = value.trim();
    let reference = if is_header {
        split_auth_scheme(value).map_or(value, |(_, reference)| reference)
    } else {
        value
    };
    value.is_empty()
        || (is_header && reference == "${amp:id-token}")
        || reference
            .strip_prefix("${")
            .and_then(|var| var.strip_suffix('}'))
            .is_some_and(is_valid_env_ident)
}

/// Extracts all valid `${VAR}` environment variable names referenced inside `value`.
pub(crate) fn extract_env_refs(value: &str) -> Vec<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b'$' && bytes[i + 1] == b'{' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'}' {
                end += 1;
            }
            if end < bytes.len() && end > start {
                let candidate = &value[start..end];
                if is_valid_env_ident(candidate) {
                    out.push(candidate.to_string());
                    i = end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn is_valid_env_ident(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Returns true when `value` contains at least one `${VAR}` reference.
pub(crate) fn contains_env_ref(value: &str) -> bool {
    !extract_env_refs(value).is_empty()
}

/// Returns `(redacted_display, plaintext_secret_warning)` for a single env/header pair.
/// `${VAR}` references are preserved verbatim; plaintext literals on sensitive keys are masked.
pub(crate) fn redact_value(key: &str, value: &str, is_header: bool) -> (String, bool) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return (String::new(), false);
    }

    let sensitive = is_sensitive_key(key);
    if !sensitive && !is_header {
        return (value.to_string(), false);
    }

    if is_header && !sensitive {
        return (value.to_string(), false);
    }

    // Preserve safe `${VAR}` references or `!command` dynamic lookups verbatim.
    if trimmed.starts_with('!') {
        return (value.to_string(), false);
    }

    if let Some((scheme, rest)) = split_auth_scheme(trimmed) {
        if contains_env_ref(rest) && !has_unreferenced_secret_literal(rest) {
            return (value.to_string(), false);
        }
        return (format!("{scheme} {MASK}"), true);
    }

    if contains_env_ref(trimmed) && !has_unreferenced_secret_literal(trimmed) {
        return (value.to_string(), false);
    }

    (MASK.to_string(), true)
}

fn split_auth_scheme(val: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = val.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("Bearer")
        || scheme.eq_ignore_ascii_case("Basic")
        || scheme.eq_ignore_ascii_case("Token")
        || scheme.eq_ignore_ascii_case("ApiKey")
    {
        Some((scheme, rest.trim()))
    } else {
        None
    }
}

/// Returns true if removing all `${VAR}` placeholders leaves a long literal secret fragment.
fn has_unreferenced_secret_literal(val: &str) -> bool {
    let mut remainder = String::new();
    let bytes = val.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 3 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'}' {
                end += 1;
            }
            if end < bytes.len() && end > start && is_valid_env_ident(&val[start..end]) {
                i = end + 1;
                continue;
            }
        }
        remainder.push(bytes[i] as char);
        i += 1;
    }
    let cleaned: String = remainder
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    cleaned.len() >= 8
}

/// Redacts all sensitive plaintext entries in an env or header map, returning `(redacted_map, warnings)`.
pub(crate) fn redact_map(
    map: &BTreeMap<String, String>,
    is_header: bool,
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut out = BTreeMap::new();
    let mut warnings = Vec::new();
    let kind = if is_header { "header" } else { "env" };
    for (k, v) in map {
        let (display, warn) = redact_value(k, v, is_header);
        if warn {
            warnings.push(format!(
                "Plaintext secret in {kind} \"{k}\" — prefer `${{ENV_VAR}}` with fnox or mise"
            ));
        }
        out.insert(k.clone(), display);
    }
    (out, warnings)
}

/// Collects all unique `${VAR}` references across a server's `env`, `headers`, `args`, `url`, and `cwd`
/// and checks whether each is currently set in the process environment.
pub(crate) fn collect_env_var_statuses(cfg: &McpServerConfig) -> Vec<McpEnvVarStatus> {
    let mut names = BTreeSet::new();
    for val in cfg.env.values() {
        names.extend(extract_env_refs(val));
    }
    for val in cfg.headers.values() {
        names.extend(extract_env_refs(val));
    }
    for arg in &cfg.args {
        names.extend(extract_env_refs(arg));
    }
    if let Some(url) = &cfg.url {
        names.extend(extract_env_refs(url));
    }
    if let Some(cwd) = &cfg.cwd {
        names.extend(extract_env_refs(cwd));
    }
    names
        .into_iter()
        .map(|name| {
            let set = env::is_env_var_set(&name);
            McpEnvVarStatus { name, set }
        })
        .collect()
}

/// Expands `${VAR}` placeholders using the process environment via `crate::env`.
/// Returns `(expanded_value, missing_var_names)`.
pub(crate) fn expand_env_refs(value: &str) -> (String, Vec<String>) {
    expand_env_refs_with(value, env::env_var_opt)
}

pub(crate) fn expand_env_refs_with<F>(value: &str, mut lookup: F) -> (String, Vec<String>)
where
    F: FnMut(&str) -> Option<String>,
{
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut missing = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if i + 3 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'}' {
                end += 1;
            }
            if end < bytes.len() && end > start {
                let var_name = &value[start..end];
                if is_valid_env_ident(var_name) {
                    match lookup(var_name) {
                        Some(v) if !v.is_empty() => out.push_str(&v),
                        _ => {
                            missing.push(var_name.to_string());
                        }
                    }
                    i = end + 1;
                    continue;
                }
            }
        }
        let ch = value[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, missing)
}

/// Converts `${VAR}` syntax into OpenCode's `{env:VAR}` syntax.
pub(crate) fn convert_env_refs_to_opencode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 3 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
            let start = i + 2;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'}' {
                end += 1;
            }
            if end < bytes.len() && end > start {
                let var_name = &value[start..end];
                if is_valid_env_ident(var_name) {
                    out.push_str("{env:");
                    out.push_str(var_name);
                    out.push('}');
                    i = end + 1;
                    continue;
                }
            }
        }
        let ch = value[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn extract_and_convert_env_refs() {
        assert_eq!(
            extract_env_refs("Bearer ${API_TOKEN} and ${ORG_ID}"),
            vec!["API_TOKEN", "ORG_ID"]
        );
        assert!(extract_env_refs("${123BAD} ${}").is_empty());
        assert_eq!(
            convert_env_refs_to_opencode("Bearer ${DOCS_TOKEN}"),
            "Bearer {env:DOCS_TOKEN}"
        );
    }

    #[test]
    fn masks_pat_credentials_without_mistaking_path_keys_for_tokens() {
        for key in ["GITHUBPAT", "AzureDevPAT", "GITHUB_PAT", "AzureDevPATValue"] {
            let (value, warning) = redact_value(key, "literal", false);
            assert_eq!(value, MASK);
            assert!(warning);
            assert!(is_amp_sensitive_key(key));
        }
        for key in [
            "PATH",
            "NODE_PATH",
            "PYTHONPATH",
            "CLASSPATH",
            "GOPATH",
            "PATHEXT",
            "COMPAT_MODE",
        ] {
            assert!(!is_amp_sensitive_key(key));
        }
    }

    #[test]
    fn redact_masks_plaintext_secrets_but_preserves_env_refs() {
        assert_eq!(
            redact_value("GITHUB_TOKEN", "${GITHUB_TOKEN}", false),
            ("${GITHUB_TOKEN}".to_string(), false)
        );
        assert_eq!(
            redact_value("GITHUB_TOKEN", "ghp_supersecretliteral123", false),
            ("••••".to_string(), true)
        );
        assert_eq!(
            redact_value("Authorization", "Bearer ${DOCS_TOKEN}", true),
            ("Bearer ${DOCS_TOKEN}".to_string(), false)
        );
        assert_eq!(
            redact_value("Authorization", "Bearer sk-live-secret999", true),
            ("Bearer ••••".to_string(), true)
        );
        assert_eq!(
            redact_value("NODE_ENV", "production", false),
            ("production".to_string(), false)
        );
    }

    #[test]
    fn expand_env_refs_reports_missing_variables() {
        let (expanded, missing) = expand_env_refs_with("Bearer ${A}:${B}", |name| match name {
            "A" => Some("tok".to_string()),
            _ => None,
        });
        assert_eq!(expanded, "Bearer tok:");
        assert_eq!(missing, vec!["B"]);
    }
}
