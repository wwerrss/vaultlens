use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use rmcp::{ServiceExt, transport::stdio};
use tokio::sync::RwLock;
use vaultlens_core::{EmbedderConfig, SearchFilter, SearchMode, Vault, VaultConfig};

use crate::mcp::VaultLensServer;

/// VaultLens — Headless Rust MCP Server & Hybrid Search CLI for Obsidian / Markdown Vaults.
#[derive(Debug, Parser)]
#[command(name = "vaultlens", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliSearchMode {
    Hybrid,
    Bm25,
    Semantic,
}

impl From<CliSearchMode> for SearchMode {
    fn from(value: CliSearchMode) -> Self {
        match value {
            CliSearchMode::Hybrid => Self::Hybrid,
            CliSearchMode::Bm25 => Self::Bm25,
            CliSearchMode::Semantic => Self::Semantic,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the MCP server over stdio for Claude Desktop, Cursor, or Antigravity
    Serve {
        /// Path to the Obsidian / Markdown vault root directory
        #[arg(short, long)]
        vault: PathBuf,
        /// Disable all write/mutation tools (note_create, note_patch, frontmatter_update)
        #[arg(long)]
        read_only: bool,
        /// Optional local Ollama base URL for neural embeddings (e.g., http://127.0.0.1:11434)
        #[arg(long)]
        ollama_url: Option<String>,
        /// Ollama embedding model name (default: nomic-embed-text)
        #[arg(long)]
        embed_model: Option<String>,
        /// Allow non-loopback Ollama URLs (disabled by default to mitigate SSRF)
        #[arg(long)]
        allow_remote_ollama: bool,
    },
    /// Search the vault from the terminal using BM25, semantic, or hybrid RRF ranking
    Search {
        /// Query text
        query: String,
        /// Path to the vault root directory
        #[arg(short, long)]
        vault: PathBuf,
        /// Ranking mode
        #[arg(short, long, value_enum, default_value_t = CliSearchMode::Hybrid)]
        mode: CliSearchMode,
        /// Filter by folder prefix
        #[arg(short, long)]
        folder: Option<String>,
        /// Filter by tag (supports nested prefixes)
        #[arg(short, long)]
        tag: Option<String>,
        /// Max results
        #[arg(short, long, default_value_t = 10)]
        limit: usize,
        /// Optional Ollama base URL
        #[arg(long)]
        ollama_url: Option<String>,
        /// Ollama embedding model name
        #[arg(long)]
        embed_model: Option<String>,
        /// Allow non-loopback Ollama URLs (disabled by default to mitigate SSRF)
        #[arg(long)]
        allow_remote_ollama: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Audit broken wikilinks, orphan notes, duplicate stems, and top knowledge hubs
    Audit {
        /// Path to the vault root directory
        #[arg(short, long)]
        vault: PathBuf,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect outgoing links, backlinks, and multi-hop graph neighbors for a note
    Graph {
        /// Note relative path or Obsidian shortest-path stem/alias
        note: String,
        /// Path to the vault root directory
        #[arg(short, long)]
        vault: PathBuf,
        /// Traversal depth (1-4)
        #[arg(short, long, default_value_t = 2)]
        depth: usize,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Print high-level vault statistics
    Stats {
        /// Path to the vault root directory
        #[arg(short, long)]
        vault: PathBuf,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

/// Dispatch the parsed CLI command.
pub async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Serve {
            vault,
            read_only,
            ollama_url,
            embed_model,
            allow_remote_ollama,
        } => {
            let cfg = VaultConfig {
                root: vault,
                read_only,
                embedder: EmbedderConfig {
                    ollama_url,
                    model: embed_model,
                    allow_remote: allow_remote_ollama,
                },
            };
            let loaded = Vault::open_async(cfg).await?;
            let stats = loaded.stats();
            let shared = Arc::new(RwLock::new(loaded));
            let server = if read_only {
                VaultLensServer::new_read_only(shared)
            } else {
                VaultLensServer::new(shared)
            };
            tracing::info!(
                notes = stats.total_notes,
                links = stats.total_links,
                tools = server.registered_tools().len(),
                backend = %stats.search_backend,
                indexed_ms = stats.indexed_ms,
                read_only = stats.read_only,
                "VaultLens MCP server ready over stdio"
            );
            let service = server.serve(stdio()).await?;
            service.waiting().await?;
        }
        Command::Search {
            query,
            vault,
            mode,
            folder,
            tag,
            limit,
            ollama_url,
            embed_model,
            allow_remote_ollama,
            json,
        } => {
            let cfg = VaultConfig {
                root: vault,
                read_only: true,
                embedder: EmbedderConfig {
                    ollama_url,
                    model: embed_model,
                    allow_remote: allow_remote_ollama,
                },
            };
            let loaded = Vault::open_async(cfg).await?;
            let hits = loaded
                .search_async(
                    &query,
                    &SearchFilter {
                        folder,
                        tag,
                        mode: mode.into(),
                        limit,
                    },
                )
                .await?;

            if json {
                println!("{}", serde_json::to_string_pretty(&hits)?);
            } else if hits.is_empty() {
                println!("No matches found for \"{query}\".");
            } else {
                for (i, hit) in hits.iter().enumerate() {
                    println!(
                        "{}. {} ({})  [score: {:.4}]",
                        i + 1,
                        hit.title,
                        hit.path,
                        hit.score
                    );
                    if !hit.tags.is_empty() {
                        println!("   tags: #{}", hit.tags.join(" #"));
                    }
                    println!("   {}\n", hit.excerpt);
                }
            }
        }
        Command::Audit { vault, json } => {
            let loaded = Vault::open(VaultConfig {
                root: vault,
                read_only: true,
                embedder: EmbedderConfig::default(),
            })?;
            let audit = loaded.graph_audit();
            if json {
                println!("{}", serde_json::to_string_pretty(&audit)?);
            } else {
                println!(
                    "Vault Audit: {} notes | {} links ({} resolved, {} broken) | {} orphans",
                    audit.total_notes,
                    audit.total_links,
                    audit.resolved_links,
                    audit.broken_links.len(),
                    audit.orphan_notes.len()
                );
                if !audit.broken_links.is_empty() {
                    println!("\nBroken wikilinks:");
                    for b in &audit.broken_links {
                        println!("  - {}:{} -> [[{}]]", b.source_path, b.line, b.target);
                    }
                }
                if !audit.orphan_notes.is_empty() {
                    println!("\nOrphan notes:");
                    for o in &audit.orphan_notes {
                        println!("  - {o}");
                    }
                }
                if !audit.top_hubs.is_empty() {
                    println!("\nTop knowledge hubs:");
                    for h in &audit.top_hubs {
                        println!(
                            "  - {} ({}) [in: {}, out: {}]",
                            h.title, h.path, h.in_degree, h.out_degree
                        );
                    }
                }
            }
        }
        Command::Graph {
            note,
            vault,
            depth,
            json,
        } => {
            let loaded = Vault::open(VaultConfig {
                root: vault,
                read_only: true,
                embedder: EmbedderConfig::default(),
            })?;
            let hood = loaded.graph_neighbors(&note, depth)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&hood)?);
            } else {
                println!("Graph Neighborhood for {}", hood.note_path);
                println!("Outgoing links ({}):", hood.outgoing.len());
                for link in &hood.outgoing {
                    match &link.resolved_path {
                        Some(dest) => println!("  -> {dest} (line {})", link.line),
                        None => println!("  -> [BROKEN: {}] (line {})", link.raw_target, link.line),
                    }
                }
                println!("Backlinks ({}):", hood.backlinks.len());
                for back in &hood.backlinks {
                    println!("  <- {}:{} | {}", back.source_path, back.line, back.context);
                }
                println!(
                    "Connected within {depth} hops ({}):",
                    hood.connected_nodes.len()
                );
                for node in &hood.connected_nodes {
                    println!(
                        "  [hop {}] {} ({}) [in: {}, out: {}]",
                        node.depth, node.title, node.path, node.in_degree, node.out_degree
                    );
                }
            }
        }
        Command::Stats { vault, json } => {
            let loaded = Vault::open(VaultConfig {
                root: vault,
                read_only: true,
                embedder: EmbedderConfig::default(),
            })?;
            let stats = loaded.stats();
            if json {
                println!("{}", serde_json::to_string_pretty(&stats)?);
            } else {
                println!("Vault:          {}", stats.root);
                println!("Notes:          {}", stats.total_notes);
                println!("Words:          {}", stats.total_words);
                println!("Tags:           {}", stats.total_tags);
                println!(
                    "Links:          {} ({} broken)",
                    stats.total_links, stats.broken_links
                );
                println!("Orphans:        {}", stats.orphan_notes);
                println!("Search backend: {}", stats.search_backend);
                println!("Indexed in:     {} ms", stats.indexed_ms);
            }
        }
    }
    Ok(())
}
