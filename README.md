# mcp-cli

Declarative Model Context Protocol (MCP) server manager (`mcp-cli.toml`) across coding-agent clients, with health probing and an interactive TUI.

Define your stdio, HTTP, and SSE MCP servers once in `mcp-cli.toml` and idempotently sync them across Amp, Antigravity, Claude Code, Cursor, Pi, Codex, OpenCode, and VS Code. Use environment references to keep credentials out of plaintext config files.

## Features

- **Single source of truth (`mcp-cli.toml`):** Declare `stdio`, `http`, and `sse` servers once for project or global scope (`-g` / `--global`).
- **Multi-client sync:** Idempotently syncs managed entries into client configs while preserving unmanaged entries and detecting collisions or external drift:
  - **Amp** (`.amp/settings.json` / `$XDG_CONFIG_HOME/amp/settings.json`, usually `~/.config/amp/settings.json`). Select `amp` explicitly in `targets` or with `--target amp`. Amp sync refuses `settings.jsonc`, stdio `cwd`, and literal values for likely credential keys in environment variables, headers, and URL query parameters; use references such as `${API_TOKEN}`. Avoid editing Amp settings while sync is running: writes are atomic but Amp and the CLI do not share a lock. Replacing the settings file (including an editor’s atomic save) does not carry over ownership. On filesystems without creation timestamps, in-place edits can also invalidate ownership. On Unix, sync writes Amp settings with owner-only permissions (`0600`), including when the global path links to a dotfiles file. Global sync refuses links to `.amp/settings.json`: the project and global scopes must use separate files because they track ownership separately.
    - To recover after a replacement, verify and remove individual stale entries in Amp settings before syncing normally. If you prefer force adoption, preview with `mcp-cli sync --target amp --force --dry-run` in the intended scope and review every action first. `--target amp` overrides manifest target lists, and `--force` can overwrite entries as well as adopt them. Use the same recovery steps if the settings write succeeded but saving the ownership state failed.
  - **Antigravity** (`.agents/mcp_config.json` / `~/.gemini/config/mcp_config.json`)
  - **Claude Code** (`.mcp.json` / `~/.claude.json`)
  - **Cursor** (`.cursor/mcp.json` / `~/.cursor/mcp.json`)
  - **Pi** (`.pi/mcp.json` / `~/.pi/agent/mcp.json`)
  - **Codex** (`.codex/config.toml` / `~/.codex/config.toml`)
  - **OpenCode** (`opencode.json` / `~/.config/opencode/opencode.json`)
  - **VS Code** (`.vscode/mcp.json`, project scope)
- **Secret-safe by design:** Use `${ENV_VAR}` placeholders in headers, env vars, URLs, and args. Works with any environment loader (shell exports, `.env`, `direnv`, `fnox`, `mise`, 1Password CLI, etc.)—no external secret manager is required.
- **Health checks & probing:** Validate config, check for missing env vars or drift, and probe live MCP servers (`mcp-cli check`).
- **Registry search & interactive TUI:** Discover MCP servers from registries (`mcp-cli search`) and manage everything visually in a Ratatui interface (`mcp-cli tui`).

## Installation

### Packslip / `mise`

```sh
# Via mise (Packslip signed release manifest)
mise use -g packslip:github.com/malh/mcp-cli

# Or directly from GitHub Releases via mise
mise use -g github:malh/mcp-cli

# Or via the standalone packslip CLI
packslip install github.com/malh/mcp-cli
```

### Homebrew

```sh
brew install malh/tap/mcp-cli
```

### Aqua

Reference [`aqua-registry.yaml`](aqua-registry.yaml) in your `aqua.yaml`:

```yaml
registries:
  - name: mcp-cli
    type: github_content
    repo_owner: malh
    repo_name: mcp-cli
    ref: main
    path: aqua-registry.yaml
packages:
  - name: malh/mcp-cli@v0.1.0
    registry: mcp-cli
```

### Cargo / From Source

Requires Rust 1.91+ (edition 2024):

```sh
cargo install malh-mcp-cli
```

Or build from source:

```sh
cargo install --path . --locked
# or: cargo build --release (binary: ./target/release/mcp-cli)
```

## Quick Start

```sh
# 1. Example: add an HTTP MCP server (referencing an env var for the API key)
mcp-cli add exa \
  --url "https://mcp.exa.ai/mcp" \
  -H "x-api-key:\${EXA_API_KEY}" \
  -d "Exa web search & code context"

# 2. Example: add a stdio MCP server
mcp-cli add filesystem \
  --command npx \
  --arg -y \
  --arg @modelcontextprotocol/server-filesystem \
  --arg .

# 3. Sync mcp-cli.toml into detected coding-agent client configs
mcp-cli sync

# 4. Verify sync state, env vars, and server health
mcp-cli check

# 5. Launch the interactive TUI
mcp-cli tui
```

## Configuration (`mcp-cli.toml`)

Example `mcp-cli.toml`:

```toml
[servers.exa]
transport = "http"
url = "https://mcp.exa.ai/mcp"
enabled = true
description = "Exa web search & code context"

[servers.exa.headers]
x-api-key = "${EXA_API_KEY}"

[servers.filesystem]
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "."]
enabled = true
```

Export required variables (e.g. `export EXA_API_KEY=...`) via your shell, `.env`, `direnv`, `fnox`, or `mise`.

## CLI Reference

Full generated command documentation is in [`docs/index.md`](docs/index.md).

| Command | Description |
| :--- | :--- |
| `mcp-cli list [--json]` | List configured MCP servers and target status |
| `mcp-cli add <NAME>` | Add a `stdio`, `http`, or `sse` server to `mcp-cli.toml` |
| `mcp-cli remove <NAME>` | Remove an MCP server from `mcp-cli.toml` |
| `mcp-cli enable <NAME>` | Enable a server in `mcp-cli.toml` and sync |
| `mcp-cli disable <NAME>` | Disable a server in `mcp-cli.toml` and sync |
| `mcp-cli sync [--target <CLIENT>]` | Sync `mcp-cli.toml` into coding-agent client configs |
| `mcp-cli check [--json]` | Check config validity, drift, env vars, and server health |
| `mcp-cli search [QUERY...]` | Search MCP server registries |
| `mcp-cli tui [--offline]` | Open the interactive terminal UI |
| `mcp-cli completion <SHELL>` | Generate or install shell completions (`bash`, `zsh`, `fish`) |

## Shell Completions

Pre-generated completion scripts are in [`completions/`](completions/), or install directly:

```sh
mcp-cli completion zsh --install
```

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

If you have `mise` and `usage` installed, regenerate the Usage spec, completions, and CLI docs with:

```sh
mise run render
```

### Releases

Configure `RELEASE_PLZ_TOKEN` with repository Contents and Pull requests write access so release PR updates trigger CI. Without it, release PR creation is skipped. Tags drive versioning; crates.io publishing is optional and uses `CARGO_REGISTRY_TOKEN`.

Squash-merge release PRs so the tag points to the validated `main` revision. Dispatched releases wait for CI and Security to pass on that exact commit. If release-plz created a tag but no Release run started, use `gh workflow run release.yml --ref vX.Y.Z` to dispatch at that tag. Release-plz links the dispatched run in its job summary and waits for its result. If publishing fails, check which destinations published and retry failed jobs in the linked run rather than moving the tag. The Homebrew job skips updates when the tap already has a newer formula.

## License

MIT — see [LICENSE](LICENSE).
