# Contributing to mcp-cli

Thank you for contributing!

## Prerequisites

- Rust 1.91+ (edition 2024) with `rustfmt` and `clippy`
- Optional: `mise`, `usage`, `ast-grep`, and `hk` for regenerating docs/completions and running git hooks

## Running Checks

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

If you use `hk`:

```sh
hk check --all --slow
```

## Changing CLI Subcommands or Flags

1. Update or add the command under `src/cli/` and register its side-effect classification in `src/cli/command_effects.rs`.
2. Add tests in `tests/cli_spec.rs` (and unit tests under `src/mcp/` or `src/tui/`).
3. Regenerate the Usage spec, completions, and CLI docs:
   ```sh
   mise run render
   ```
   (Or run `cargo build && ./target/debug/mcp-cli usage > mcp-cli.usage.kdl` if not using `mise`.)

## Commit Style

Follow [Conventional Commits](https://www.conventionalcommits.org/) (e.g., `feat:`, `fix:`, `docs:`, `chore:`).
