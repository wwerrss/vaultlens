use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use walkdir::WalkDir;

use crate::error::{Result, VaultError};
use crate::graph::{Backlink, GraphAudit, GraphNeighborhood, ResolvedLink, TagCount, VaultGraph};
use crate::markdown::{Heading, ParsedNote, parse_note};
use crate::patch::{
    PatchOperation, atomic_write, extract_heading_section, patch_note_content,
    update_frontmatter_content,
};
use crate::path::{
    ensure_markdown_path, is_restricted_dir_name, relative_from_root, resolve_existing_path,
    resolve_write_path,
};
use crate::search::{EmbedderConfig, HybridSearchIndex, SearchFilter, SearchHit};

/// Runtime configuration for opening a [`Vault`].
#[derive(Debug, Clone)]
pub struct VaultConfig {
    pub root: PathBuf,
    pub read_only: bool,
    pub embedder: EmbedderConfig,
}

impl VaultConfig {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            read_only: false,
            embedder: EmbedderConfig::default(),
        }
    }
}

/// High-level statistics about the indexed vault.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultStats {
    pub root: String,
    pub read_only: bool,
    pub total_notes: usize,
    pub total_words: usize,
    pub total_tags: usize,
    pub total_links: usize,
    pub broken_links: usize,
    pub orphan_notes: usize,
    pub search_backend: String,
    pub indexed_ms: u128,
}

/// Filter options for listing notes inside the vault.
#[derive(Debug, Clone, Default)]
pub struct ListFilter {
    pub folder: Option<String>,
    pub tag: Option<String>,
    pub frontmatter_key: Option<String>,
    pub frontmatter_value: Option<String>,
    pub offset: usize,
    pub limit: usize,
}

/// Lightweight metadata summary returned by [`Vault::list_notes`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteSummary {
    pub path: String,
    pub title: String,
    pub tags: Vec<String>,
    pub word_count: usize,
    pub heading_count: usize,
    pub link_count: usize,
}

/// Detailed note payload returned by [`Vault::read_note`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadNoteResult {
    pub path: String,
    pub title: String,
    pub section: Option<String>,
    pub content: String,
    pub frontmatter: BTreeMap<String, JsonValue>,
    pub tags: Vec<String>,
    pub headings: Vec<Heading>,
    pub outgoing_links: Vec<ResolvedLink>,
    pub backlinks: Vec<Backlink>,
    pub word_count: usize,
}

/// Headless, direct-disk Obsidian/Markdown vault engine combining a parsed note store,
/// knowledge graph, Tantivy + vector hybrid search index, and atomic patcher.
#[derive(Debug)]
pub struct Vault {
    config: VaultConfig,
    canonical_root: PathBuf,
    notes: BTreeMap<String, ParsedNote>,
    graph: VaultGraph,
    search: HybridSearchIndex,
    indexed_ms: u128,
}

impl Vault {
    /// Open and index a vault synchronously using Tantivy BM25 + local semantic vectors.
    pub fn open(config: VaultConfig) -> Result<Self> {
        let start = Instant::now();
        let canonical_root = validate_root(&config.root)?;
        let notes = scan_vault_notes(&canonical_root)?;
        let graph = VaultGraph::build(&notes);
        let search = HybridSearchIndex::build_local(&notes)?;
        let indexed_ms = start.elapsed().as_millis();

        Ok(Self {
            config,
            canonical_root,
            notes,
            graph,
            search,
            indexed_ms,
        })
    }

    /// Open and index a vault asynchronously (enabling Ollama neural embeddings when configured).
    pub async fn open_async(config: VaultConfig) -> Result<Self> {
        let start = Instant::now();
        let canonical_root = validate_root(&config.root)?;
        let notes = scan_vault_notes(&canonical_root)?;
        let graph = VaultGraph::build(&notes);
        let search = HybridSearchIndex::build_with_config(&notes, &config.embedder).await?;
        let indexed_ms = start.elapsed().as_millis();

        Ok(Self {
            config,
            canonical_root,
            notes,
            graph,
            search,
            indexed_ms,
        })
    }

    /// Re-scan the vault and rebuild graph & search indices synchronously.
    pub fn reload(&mut self) -> Result<()> {
        let start = Instant::now();
        let notes = scan_vault_notes(&self.canonical_root)?;
        let graph = VaultGraph::build(&notes);
        let search = HybridSearchIndex::build_local(&notes)?;
        self.notes = notes;
        self.graph = graph;
        self.search = search;
        self.indexed_ms = start.elapsed().as_millis();
        Ok(())
    }

    /// Re-scan the vault and rebuild graph & search indices asynchronously.
    pub async fn reload_async(&mut self) -> Result<()> {
        let start = Instant::now();
        let notes = scan_vault_notes(&self.canonical_root)?;
        let graph = VaultGraph::build(&notes);
        let search = HybridSearchIndex::build_with_config(&notes, &self.config.embedder).await?;
        self.notes = notes;
        self.graph = graph;
        self.search = search;
        self.indexed_ms = start.elapsed().as_millis();
        Ok(())
    }

    pub fn is_read_only(&self) -> bool {
        self.config.read_only
    }

    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    /// Return overview metrics for the indexed vault.
    pub fn stats(&self) -> VaultStats {
        let audit = self.graph.audit();
        let total_words: usize = self.notes.values().map(|n| n.word_count).sum();
        VaultStats {
            root: self.canonical_root.display().to_string(),
            read_only: self.config.read_only,
            total_notes: self.notes.len(),
            total_words,
            total_tags: self.graph.tag_counts().len(),
            total_links: self.graph.total_link_count(),
            broken_links: self.graph.broken_link_count(),
            orphan_notes: audit.orphan_notes.len(),
            search_backend: self.search.backend_name().to_string(),
            indexed_ms: self.indexed_ms,
        }
    }

    /// List notes filtered by folder prefix, tag, or frontmatter key/value.
    pub fn list_notes(&self, filter: &ListFilter) -> Vec<NoteSummary> {
        let folder_prefix = filter.folder.as_deref().map(|f| {
            f.trim()
                .replace('\\', "/")
                .trim_matches('/')
                .to_ascii_lowercase()
        });
        let tag_needle = filter
            .tag
            .as_deref()
            .map(|t| t.trim().trim_start_matches('#').to_ascii_lowercase());
        let limit = if filter.limit == 0 {
            100
        } else {
            filter.limit.min(500)
        };

        self.notes
            .values()
            .filter(|note| {
                if let Some(prefix) = &folder_prefix
                    && !prefix.is_empty()
                {
                    let lower = note.path.to_ascii_lowercase();
                    let slash = format!("{prefix}/");
                    if !lower.starts_with(&slash) && lower != *prefix {
                        return false;
                    }
                }
                if let Some(needle) = &tag_needle
                    && !needle.is_empty()
                {
                    let child = format!("{needle}/");
                    if !note
                        .tags
                        .iter()
                        .any(|t| t == needle || t.starts_with(&child))
                    {
                        return false;
                    }
                }
                if let Some(key) = &filter.frontmatter_key {
                    let Some(val) = note.frontmatter.get(key) else {
                        return false;
                    };
                    if let Some(expected) = &filter.frontmatter_value {
                        let actual_str = match val {
                            JsonValue::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        if !actual_str.eq_ignore_ascii_case(expected.trim()) {
                            return false;
                        }
                    }
                }
                true
            })
            .skip(filter.offset)
            .take(limit)
            .map(|note| NoteSummary {
                path: note.path.clone(),
                title: note.title.clone(),
                tags: note.tags.clone(),
                word_count: note.word_count,
                heading_count: note.headings.len(),
                link_count: note.links.len(),
            })
            .collect()
    }

    /// Execute synchronous hybrid, BM25, or semantic search.
    pub fn search(&self, query: &str, filter: &SearchFilter) -> Result<Vec<SearchHit>> {
        self.search.search_sync(query, &self.notes, filter)
    }

    /// Execute async hybrid, BM25, or semantic search (supporting Ollama query embeddings).
    pub async fn search_async(&self, query: &str, filter: &SearchFilter) -> Result<Vec<SearchHit>> {
        self.search.search_async(query, &self.notes, filter).await
    }

    /// Resolve either a relative path or an Obsidian shortest-path / alias reference.
    pub fn resolve_note_key(&self, path_or_link: &str) -> Result<String> {
        if let Ok(norm) = ensure_markdown_path(path_or_link)
            && self.notes.contains_key(&norm)
        {
            return Ok(norm);
        }
        if let Some(found) = self.graph.resolve_target(path_or_link, None)
            && self.notes.contains_key(&found)
        {
            return Ok(found);
        }
        Err(VaultError::NoteNotFound(path_or_link.to_string()))
    }

    /// Read raw Markdown file bytes from disk after enforcing sandbox boundaries.
    pub fn raw_note_content(&self, path_or_link: &str) -> Result<(String, String)> {
        let key = self.resolve_note_key(path_or_link)?;
        let disk_path = resolve_existing_path(&self.canonical_root, &key)?;
        let raw = fs::read_to_string(disk_path)?;
        Ok((key, raw))
    }

    /// Read a full note or a single heading section along with parsed metadata & backlinks.
    pub fn read_note(&self, path_or_link: &str, heading: Option<&str>) -> Result<ReadNoteResult> {
        let (key, raw) = self.raw_note_content(path_or_link)?;
        let note = self
            .notes
            .get(&key)
            .ok_or_else(|| VaultError::NoteNotFound(key.clone()))?;

        let (section, content) = match heading.map(str::trim).filter(|h| !h.is_empty()) {
            Some(target) => (
                Some(target.to_string()),
                extract_heading_section(&raw, target)?,
            ),
            None => (None, raw),
        };

        Ok(ReadNoteResult {
            path: key.clone(),
            title: note.title.clone(),
            section,
            content,
            frontmatter: note.frontmatter.clone(),
            tags: note.tags.clone(),
            headings: note.headings.clone(),
            outgoing_links: self.graph.outgoing(&key),
            backlinks: self.graph.backlinks(&key),
            word_count: note.word_count,
        })
    }

    /// Return only the heading tree of a note (token-efficient structural inspection).
    pub fn note_outline(&self, path_or_link: &str) -> Result<(String, Vec<Heading>)> {
        let key = self.resolve_note_key(path_or_link)?;
        let note = self
            .notes
            .get(&key)
            .ok_or_else(|| VaultError::NoteNotFound(key.clone()))?;
        Ok((key, note.headings.clone()))
    }

    /// Return outgoing links, backlinks, and multi-hop BFS neighbors around a note.
    pub fn graph_neighbors(
        &self,
        path_or_link: &str,
        max_depth: usize,
    ) -> Result<GraphNeighborhood> {
        let key = self.resolve_note_key(path_or_link)?;
        Ok(self.graph.neighbors(&key, max_depth))
    }

    /// Run a full graph audit (broken wikilinks, orphans, duplicate stems, top hubs).
    pub fn graph_audit(&self) -> GraphAudit {
        self.graph.audit()
    }

    /// Return all tags with counts, or all note paths carrying a specific tag/prefix.
    pub fn tag_counts(&self) -> Vec<TagCount> {
        self.graph.tag_counts()
    }

    pub fn notes_for_tag(&self, tag: &str) -> Vec<String> {
        self.graph.notes_for_tag(tag)
    }

    /// Atomically create a new Markdown note inside the vault.
    pub fn create_note(
        &mut self,
        rel_path: &str,
        content: &str,
        frontmatter: Option<&BTreeMap<String, JsonValue>>,
        overwrite: bool,
    ) -> Result<String> {
        if self.config.read_only {
            return Err(VaultError::ReadOnlyMode);
        }

        let normalized = ensure_markdown_path(rel_path)?;
        let disk_path = resolve_write_path(&self.canonical_root, &normalized)?;
        if disk_path.exists() && !overwrite {
            return Err(VaultError::NoteAlreadyExists(normalized));
        }

        let final_content = match frontmatter {
            Some(fm) if !fm.is_empty() => update_frontmatter_content(content, fm, &[])?,
            _ => content.to_string(),
        };

        atomic_write(&disk_path, &final_content)?;
        self.reload()?;
        Ok(normalized)
    }

    /// Surgically patch a note under a heading or at EOF and refresh indices.
    pub fn patch_note(
        &mut self,
        path_or_link: &str,
        heading: Option<&str>,
        op: PatchOperation,
        content: &str,
    ) -> Result<String> {
        if self.config.read_only {
            return Err(VaultError::ReadOnlyMode);
        }

        let (key, raw) = self.raw_note_content(path_or_link)?;
        let updated = patch_note_content(&raw, heading, op, content)?;
        let disk_path = resolve_existing_path(&self.canonical_root, &key)?;
        atomic_write(&disk_path, &updated)?;
        self.reload()?;
        Ok(key)
    }

    /// Surgically update or remove YAML frontmatter fields while preserving the Markdown body.
    pub fn update_frontmatter(
        &mut self,
        path_or_link: &str,
        set: &BTreeMap<String, JsonValue>,
        remove: &[String],
    ) -> Result<String> {
        if self.config.read_only {
            return Err(VaultError::ReadOnlyMode);
        }

        let (key, raw) = self.raw_note_content(path_or_link)?;
        let updated = update_frontmatter_content(&raw, set, remove)?;
        let disk_path = resolve_existing_path(&self.canonical_root, &key)?;
        atomic_write(&disk_path, &updated)?;
        self.reload()?;
        Ok(key)
    }
}

fn validate_root(root: &Path) -> Result<PathBuf> {
    if !root.exists() || !root.is_dir() {
        return Err(VaultError::VaultNotFound(root.to_path_buf()));
    }
    Ok(root.canonicalize()?)
}

fn scan_vault_notes(canonical_root: &Path) -> Result<BTreeMap<String, ParsedNote>> {
    let mut notes = BTreeMap::new();

    let walker = WalkDir::new(canonical_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            !is_restricted_dir_name(&name)
        });

    for entry in walker.flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let is_md = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        if !is_md {
            continue;
        }
        let Ok(rel) = relative_from_root(canonical_root, path) else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        let parsed = parse_note(&rel, &raw);
        notes.insert(rel, parsed);
    }

    Ok(notes)
}
