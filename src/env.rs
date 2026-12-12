use std::env;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub static HOME_DIR: LazyLock<PathBuf> = LazyLock::new(|| dirs::home_dir().unwrap_or_default());

pub static XDG_CONFIG_HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    if let Some(raw) = non_empty_var("XDG_CONFIG_HOME") {
        expand_home_path(&raw)
    } else {
        HOME_DIR.join(".config")
    }
});

pub static MCP_GLOBAL_DIR: LazyLock<PathBuf> = LazyLock::new(|| {
    if let Some(raw) =
        non_empty_var("MCP_GLOBAL_DIR").or_else(|| non_empty_var("SKILLS_GLOBAL_DIR"))
    {
        expand_home_path(&raw)
    } else {
        HOME_DIR.join(".agents")
    }
});

/// Returns the configured global user workspace directory (`~/.agents`, `$MCP_GLOBAL_DIR`, or `$SKILLS_GLOBAL_DIR`).
pub fn global_mcp_dir() -> PathBuf {
    MCP_GLOBAL_DIR.clone()
}

pub(crate) fn expand_home_path(raw: &str) -> PathBuf {
    if !HOME_DIR.as_os_str().is_empty() {
        if raw == "~" {
            return HOME_DIR.clone();
        }
        if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
            return HOME_DIR.join(rest);
        }
    }
    PathBuf::from(raw)
}

pub static MCP_OFFLINE: LazyLock<bool> =
    LazyLock::new(|| env_flag("MCP_OFFLINE") || env_flag("SKILLS_OFFLINE"));

pub static MCP_QUIET: LazyLock<bool> = LazyLock::new(|| env_flag("MCP_QUIET"));

pub static MCP_LOG: LazyLock<Option<String>> =
    LazyLock::new(|| non_empty_var("MCP_LOG").or_else(|| non_empty_var("RUST_LOG")));

pub static GITHUB_TOKEN: LazyLock<Option<String>> =
    LazyLock::new(|| non_empty_var("GITHUB_TOKEN").or_else(|| non_empty_var("GH_TOKEN")));

pub static MCP_REGISTRY_URL: LazyLock<String> = LazyLock::new(|| {
    non_empty_var("MCP_REGISTRY_URL")
        .or_else(|| non_empty_var("SKILLS_MCP_REGISTRY_URL"))
        .unwrap_or_else(|| "https://registry.modelcontextprotocol.io".to_string())
        .trim_end_matches('/')
        .to_string()
});

pub static GITHUB_API_URL: LazyLock<String> = LazyLock::new(|| {
    non_empty_var("MCP_GITHUB_API_URL")
        .unwrap_or_else(|| "https://api.github.com".to_string())
        .trim_end_matches('/')
        .to_string()
});

pub static NO_COLOR: LazyLock<bool> = LazyLock::new(|| {
    env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
        || env::var("CLICOLOR").ok().as_deref() == Some("0")
});

pub fn current_dir() -> std::io::Result<PathBuf> {
    env::current_dir()
}

fn env_flag(name: &str) -> bool {
    matches!(
        env::var(name)
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

fn non_empty_var(name: &str) -> Option<String> {
    env::var(name).ok().and_then(|v| {
        let trimmed = v.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

/// Returns the raw value of an environment variable if set.
pub(crate) fn env_var_opt(name: &str) -> Option<String> {
    env::var(name).ok()
}

/// Returns true if an environment variable is set to a non-empty value.
pub(crate) fn is_env_var_set(name: &str) -> bool {
    env::var_os(name).is_some_and(|v| !v.is_empty())
}

/// Resolves an MCP stdio command to an existing executable path using either
/// an explicit/relative/home path or `PATH` search.
pub(crate) fn resolve_executable(cmd: &str, cwd: &Path) -> Option<PathBuf> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_sep = trimmed.contains('/') || trimmed.contains('\\') || trimmed.starts_with('~');
    if has_sep {
        let expanded = expand_home_path(trimmed);
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            cwd.join(expanded)
        };
        return is_executable_file(&candidate).then_some(candidate);
    }

    let path_os = env::var_os("PATH")?;
    for dir in env::split_paths(&path_os) {
        let candidate = dir.join(trimmed);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            if candidate.extension().is_none() {
                let pathext =
                    env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
                for ext in pathext.split(';').filter(|e| !e.is_empty()) {
                    let with_ext = dir.join(format!("{trimmed}{ext}"));
                    if is_executable_file(&with_ext) {
                        return Some(with_ext);
                    }
                }
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
