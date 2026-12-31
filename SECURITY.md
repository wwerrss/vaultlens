# Security Policy

VaultLens is designed as a local-first, sandboxed MCP server for Obsidian and Markdown vaults with `#![forbid(unsafe_code)]` enforced across the entire workspace.

## Built-In Security Controls

1. **Canonical Vault Sandbox (`vaultlens_core::path`)**
   - Rejects absolute paths, `..` traversal, null bytes, trailing dots/spaces, and Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`).
   - Blocks restricted metadata directories (`.git`, `.obsidian`, `.trash`) **case-insensitively** across Linux, macOS, and Windows.
   - Verifies canonical containment (`canonicalize().starts_with(root)`) on reads and writes, and rejects symlink targets in `resolve_write_path`.
   - Percent-decodes `vault:///` resource URIs safely (`decode_uri_path`) before running path validation so `%2e%2e%2f` escapes are rejected.
2. **True Read-Only Mode (`--read-only`)**
   - Removes all write/mutation routes (`note_create`, `note_patch`, `frontmatter_update`) from `tools/list` in `VaultLensServer::new_read_only`.
   - Independently rejects all mutation calls inside `vaultlens-core` (`VaultError::ReadOnlyMode`) as defense-in-depth.
3. **Explicit MCP Tool Safety Annotations**
   - Every registered tool (11/11) declares explicit boolean values for `readOnlyHint`, `destructiveHint`, `idempotentHint`, and `openWorldHint`, plus a human-readable `title`.
4. **Loopback-Only Embedding Endpoints (SSRF Mitigation)**
   - Optional `--ollama-url` validates `http`/`https` schemes, rejects embedded credentials, disables HTTP redirects (`Policy::none()`), and restricts hosts to loopback (`localhost`, `127.0.0.1`, `::1`) unless `--allow-remote-ollama` is explicitly passed.
5. **Hardened Atomic Writes (CWE-377)**
   - Sibling temp files are created exclusively with `OpenOptions::create_new(true)` and synced before rename, preventing collisions or symlink following.

## Reporting a Vulnerability

Please report security vulnerabilities privately via [GitHub Security Advisories](https://github.com/wwerrss/vaultlens/security/advisories/new) instead of opening a public issue. Include reproduction steps, affected version/commit, and impact. We aim to acknowledge reports promptly and issue a fix as quickly as possible.