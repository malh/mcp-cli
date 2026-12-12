# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0]

### Added

- First-class Amp client support (`.amp/settings.json` / `~/.config/amp/settings.json` via `"amp.mcpServers"`).

### Changed

- Automated release preparation and optional crates.io publishing.
- Releases dispatched by automation use the exact version tag for verification and artifact attestations.

## [0.1.0]

### Added
- Declarative `mcp-cli.toml` management (`list`, `add`, `remove`, `enable`, `disable`, `sync`, `check`, `search`) for `stdio`, `http`, and `sse` MCP servers.
- Idempotent multi-client syncing for Antigravity, Claude Code, Cursor, Pi, Codex, OpenCode, and VS Code with collision and external drift protection.
- Secret redaction and `${ENV_VAR}` placeholder expansion without requiring an external secret manager.
- Live server health probing and an interactive Ratatui TUI (`mcp-cli tui`).
- Shell completions (`bash`, `zsh`, `fish`) and generated CLI reference docs.
