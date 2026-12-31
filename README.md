# VaultLens

[![CI](https://github.com/wwerrss/vaultlens/actions/workflows/ci.yml/badge.svg)](https://github.com/wwerrss/vaultlens/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/wwerrss/vaultlens?display_name=tag)](https://github.com/wwerrss/vaultlens/releases)
[![M8ven Score](https://m8ven.ai/badge/mcp/wwerrss/vaultlens)](https://m8ven.ai/mcp/wwerrss/vaultlens?s=readme)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024%20%7C%200%20unsafe-orange.svg)](Cargo.toml)

**Fast, single-binary Rust MCP server and hybrid-search CLI for Obsidian & Markdown vaults — zero runtime dependencies.**

VaultLens operates **directly on disk**—no running Obsidian desktop app, no REST-API plugins, no Python/Node runtime overhead, **all 11/11 MCP tools fully annotated**, and **zero `unsafe` code** (`unsafe_code = "forbid"`).

---

## Why VaultLens?

| Capability | **VaultLens (Rust)** | Node / Python MCP Servers | Obsidian Local REST API |
| :--- | :--- | :--- | :--- |
| **Distribution** | Single static binary (Linux, macOS, Windows) | Requires Node.js / Python (`npx` / `uvx`) | Requires Obsidian GUI + plugin |
| **Cold Startup** | Milliseconds over `stdio` | 300–800 ms interpreter startup | Fails when Obsidian is closed |
| **Search Ranking** | **Tantivy BM25 + Semantic Vector RRF** (optional Ollama) | Usually naive grep or external DB | Obsidian UI search only |
| **Knowledge Graph** | Native `[[wikilinks]]`, aliases, backlinks, BFS hops, audit | Often generic filesystem only | Requires running app |
| **Security & Annotations** | **11/11 MCP hint annotations**, `--read-only` tool stripping, SSRF guard, canonical sandbox | Often missing hints or loose paths | App-dependent |

---

## Architecture

```mermaid
flowchart LR
    Client["MCP Client (Claude / Cursor / Antigravity)"] <-->|"JSON-RPC over stdio (rmcp 3.17)"| Server["vaultlens-mcp (CLI + MCP Server)"]
    Server --> Core["vaultlens-core (Pure Rust, 0 unsafe)"]
    Core --> Parser["Markdown & YAML Parser (code-block aware)"]
    Core --> Graph["VaultGraph (shortest-path resolver, backlinks, BFS, audit)"]
    Core --> Search["HybridSearchIndex (Tantivy BM25 + Vectors + RRF)"]
    Core --> Patcher["Atomic Patcher & Canonical VaultPath Sandbox"]
    Search -.->|"Optional loopback Ollama (/api/embed)"| Ollama["Local Ollama (SSRF-guarded)"]
    Parser & Patcher <--> Disk["Local Obsidian / Markdown Vault"]
```

### Workspace Layout

- **`crates/vaultlens-core`** — Reusable pure-Rust library crate containing:
  - `path`: Canonical `VaultPath` sandbox preventing `..` traversal, encoded `%2e%2e%2f` escapes, symlink escapes, Windows reserved names, and case-insensitive access to `.git`/`.obsidian`/`.trash`.
  - `markdown`: Code-block-aware parser for YAML frontmatter (`yaml_serde`), ATX headings, `[[wikilinks]]`, `![[embeds]]`, aliases, local `.md` links, and hierarchical `#tags`.
  - `graph`: Obsidian shortest-path resolver, incoming backlinks with line context, multi-hop BFS neighborhood traversal, broken-link & orphan auditor, and hub ranking.
  - `search`: In-memory **Tantivy 0.26 BM25** full-text engine fused via **Reciprocal Rank Fusion (`RRF`, `k = 60`)** with built-in 1024-dim deterministic local vectors (100% offline) or optional loopback-only **Ollama** neural embeddings.
  - `patch`: Surgical heading-level patching (`replace_section`, `append_to_section`, `prepend_to_section`, `append_to_note`), YAML frontmatter merge/remove, and crash-safe exclusive temp-file (`create_new`) atomic writes.
  - `benches/vault_bench.rs`: Criterion benchmark suite measuring Markdown parsing, 250-note graph builds, BM25 search, and hybrid RRF latency.
- **`crates/vaultlens-mcp`** — Binary crate (`vaultlens`) built on the official Rust MCP SDK (`rmcp 3.17`) and `clap 4.6`.

---

## Security & Trust Model

- **Zero `unsafe` code** (`unsafe_code = "forbid"` at workspace level).
- **11/11 MCP tool annotations** declared explicitly (`title`, `readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`) for OpenAI MCP Directory, Claude Desktop, Cursor, and Antigravity safety prompts.
- **True `--read-only` mode:** hides all 3 write tools (`note_create`, `note_patch`, `frontmatter_update`) from `tools/list` *and* enforces `VaultError::ReadOnlyMode` in `vaultlens-core`.
- **Canonical sandbox:** blocks `..`, `%2e%2e%2f`, `%00`, absolute paths, Windows device names (`CON`/`NUL`/etc.), symlink targets on write, and case-insensitive `.git`/`.obsidian`/`.trash`.
- **SSRF protection:** `--ollama-url` only permits `http`/`https` loopback hosts (`localhost`, `127.0.0.1`, `::1`) with redirects disabled unless `--allow-remote-ollama` is explicitly passed.
- **Hardened atomic writes:** uses `OpenOptions::create_new(true)` + monotonic sequence counter to prevent temp-file collisions and symlink following (CWE-377).
- Full details in [SECURITY.md](SECURITY.md).

---

## Installation

### Option 1: Download Prebuilt Binary (Recommended — No Rust Toolchain Needed)

Grab the latest prebuilt archive for Windows (`x86_64`) or Linux (`x86_64`) from the [Releases page](https://github.com/wwerrss/vaultlens/releases) (macOS users can build cleanly from source below).

### Option 2: Build from Source

Requires Rust `1.88+` (Edition `2024`):

```bash
git clone https://github.com/wwerrss/vaultlens.git
cd vaultlens
cargo build --release --bin vaultlens
```

---

## MCP Client Configuration

Point any MCP-compatible client to the `vaultlens` binary using `stdio` transport:

### Claude Desktop / Cursor / Antigravity

```json
{
  "mcpServers": {
    "vaultlens": {
      "command": "vaultlens",
      "args": ["serve", "--vault", "/path/to/your/obsidian/vault"]
    }
  }
}
```

### Read-Only Mode + Optional Local Ollama Neural Embeddings

```json
{
  "mcpServers": {
    "vaultlens": {
      "command": "vaultlens",
      "args": [
        "serve",
        "--vault", "/path/to/your/obsidian/vault",
        "--read-only",
        "--ollama-url", "http://127.0.0.1:11434",
        "--embed-model", "nomic-embed-text"
      ]
    }
  }
}
```

*(If Ollama is unreachable, VaultLens automatically falls back to built-in offline semantic vectors + Tantivy BM25. Use `--allow-remote-ollama` only if you intentionally connect to a trusted non-loopback Ollama server.)*

---

## Exposed MCP Tools (11) & Resources

Every tool exposes explicit boolean annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint` = `false`):

| Tool | `readOnly` | `destructive` | `idempotent` | Purpose |
| :--- | :---: | :---: | :---: | :--- |
| `vault_stats` | `true` | `false` | `true` | Note, word, tag, link, broken-link, orphan counts & index timing |
| `vault_list` | `true` | `false` | `true` | List notes filtered by folder prefix, tag, or YAML frontmatter key/value |
| `vault_search` | `true` | `false` | `true` | Hybrid RRF (`hybrid`), `bm25`, or `semantic` search with folder/tag filters & snippets |
| `note_read` | `true` | `false` | `true` | Read full note or a single heading section + frontmatter, outline, links & backlinks |
| `note_outline` | `true` | `false` | `true` | Token-efficient `H1`–`H6` heading tree with 1-based line numbers |
| `graph_neighbors` | `true` | `false` | `true` | Outgoing wikilinks, contextual backlinks, and 1–4 hop BFS connected notes |
| `graph_audit` | `true` | `false` | `true` | Broken wikilinks, orphan notes, duplicate filename stems, and top knowledge hubs |
| `tag_index` | `true` | `false` | `true` | Vault tag frequency table or hierarchical prefix lookup (`rust` matches `rust/async`) |
| `note_create` | `false` | `true` | `false` | Atomic new note creation with optional YAML frontmatter *(hidden in `--read-only`)* |
| `note_patch` | `false` | `true` | `false` | Surgical `append_to_section`, `prepend_to_section`, `replace_section`, or `append_to_note` *(hidden in `--read-only`)* |
| `frontmatter_update` | `false` | `true` | `true` | Set, merge, or delete YAML frontmatter fields while preserving the Markdown body *(hidden in `--read-only`)* |

**MCP Resources:**
- `vault://stats` — Live JSON vault summary
- `vault:///{path}` — Raw Markdown content of any sandboxed vault note (supports percent-encoded spaces like `vault:///My%20Note.md`)

---

## Standalone CLI Usage

VaultLens also works directly from your terminal (with `--json` support for scripts and pipelines):

```bash
# Hybrid search across your vault
vaultlens search "distributed consensus WAL" --vault ./my-vault --mode hybrid --limit 5

# Audit broken wikilinks, orphan notes, and hub notes
vaultlens audit --vault ./my-vault

# Explore 2-hop backlinks & outgoing links around a note
vaultlens graph "Architecture" --vault ./my-vault --depth 2

# Vault overview metrics
vaultlens stats --vault ./my-vault --json
```

---

## Benchmarks & Verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
cargo bench -p vaultlens-core
```

---

## Contributing & Changelog

- Contributions welcome — see [CONTRIBUTING.md](CONTRIBUTING.md).
- Release history — see [CHANGELOG.md](CHANGELOG.md).

## License

MIT © 2026 [Wwerss](https://github.com/wwerrss)