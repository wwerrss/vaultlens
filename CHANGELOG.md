# Changelog

All notable changes to VaultLens are documented in this file.

## [0.2.0] - 2026-12-31

### Added
- Explicit MCP tool annotations (`title`, `readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`) on all 11/11 registered tools for OpenAI MCP Directory, Claude Desktop, Cursor, Antigravity, and M8ven compatibility.
- True `--read-only` tool hiding: `VaultLensServer::new_read_only` removes `note_create`, `note_patch`, and `frontmatter_update` from `tools/list` in addition to core `VaultError::ReadOnlyMode` defense-in-depth.
- Safe URI percent-decoding (`vaultlens_core::decode_uri_path`) for `vault:///` resources containing spaces (e.g., `vault:///My%20Note.md`) while blocking encoded traversal (`%2e%2e%2f`) and null bytes (`%00`).
- `--allow-remote-ollama` CLI flag (default `false`) to opt into non-loopback Ollama endpoints explicitly.
- `SECURITY.md` documenting threat model, sandbox controls, and vulnerability reporting.
- `Security Audit` (`cargo-audit`) job in GitHub Actions CI.
- M8ven Trust Score badge in `README.md`.

### Security
- Case-insensitive `.git` / `.obsidian` / `.trash` blocking in `path.rs` to protect Windows and macOS case-insensitive filesystems.
- Rejected Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`) and trailing dots/spaces in note path segments.
- Rejected symlink targets in `resolve_write_path`.
- Hardened `atomic_write` with `OpenOptions::create_new(true)` + atomic sequence counter (mitigates CWE-377).
- Added SSRF validation (`validate_ollama_url`) on `--ollama-url` with HTTP redirects disabled (`reqwest::redirect::Policy::none()`).

## [0.1.0] - 2026-12-26

### Added
- Initial release of `vaultlens-core` and `vaultlens-mcp` (`rmcp 3.17`, Tantivy 0.26 BM25 + semantic RRF, Obsidian knowledge graph, surgical heading/frontmatter patching, CLI, Criterion benchmarks, and Linux/Windows release artifacts).