# Contributing to VaultLens

Contributions, bug reports, and architecture improvements are welcome!

## Development Requirements

- Rust `1.88+` (Edition `2024`)
- No `unsafe` code (`unsafe_code = "forbid"` is enforced workspace-wide)

## Local Quality Checks

Before opening a pull request, run the exact checks executed in CI:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --workspace --benches
```

## Guidelines

- Keep `vaultlens-core` reusable and free of transport/CLI concerns.
- Never allow file operations to escape the configured vault root (`VaultPath` invariants must hold for all new tools).
- Add unit or integration tests for new Markdown syntax edge cases, graph queries, or MCP tools.
