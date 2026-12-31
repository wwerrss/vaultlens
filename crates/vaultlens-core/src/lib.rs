//! Core library for **VaultLens**: direct-disk Obsidian/Markdown parsing,
//! knowledge graph analytics, Tantivy BM25 + semantic vector hybrid search (RRF),
//! and surgical atomic note patching.

pub mod error;
pub mod graph;
pub mod markdown;
pub mod patch;
pub mod path;
pub mod search;
pub mod vault;

pub use error::{Result, VaultError};
pub use graph::{
    Backlink, BrokenLink, DuplicateStem, GraphAudit, GraphNeighborhood, HubNote, NeighborNode,
    ResolvedLink, TagCount, VaultGraph,
};
pub use markdown::{Heading, ParsedNote, WikiLink, parse_note};
pub use patch::PatchOperation;
pub use path::decode_uri_path;
pub use search::{EmbedderConfig, SearchFilter, SearchHit, SearchMode, validate_ollama_url};
pub use vault::{ListFilter, NoteSummary, ReadNoteResult, Vault, VaultConfig, VaultStats};
