use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::{Field, STORED, STRING, Schema, TEXT, Value};
use tantivy::snippet::SnippetGenerator;
use tantivy::{Index, IndexReader, IndexWriter, TantivyDocument, doc};

use crate::error::{Result, VaultError};
use crate::markdown::ParsedNote;

const LOCAL_VECTOR_DIM: usize = 1024;
const RRF_K: f32 = 60.0;

/// Ranking strategy for vault search queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    /// Reciprocal Rank Fusion combining Tantivy BM25 and dense semantic vectors.
    #[default]
    Hybrid,
    /// Pure Tantivy BM25 lexical full-text search.
    Bm25,
    /// Pure cosine similarity over local or Ollama dense vectors.
    Semantic,
}

/// Optional configuration for neural embeddings via a local Ollama server.
#[derive(Debug, Clone, Default)]
pub struct EmbedderConfig {
    pub ollama_url: Option<String>,
    pub model: Option<String>,
    /// Allow non-loopback Ollama endpoints (disabled by default to mitigate SSRF).
    pub allow_remote: bool,
}

/// Optional metadata filters applied to search results.
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    pub folder: Option<String>,
    pub tag: Option<String>,
    pub mode: SearchMode,
    pub limit: usize,
}

/// A single ranked search result returned by [`HybridSearchIndex`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub path: String,
    pub title: String,
    pub score: f32,
    pub bm25_score: Option<f32>,
    pub semantic_score: Option<f32>,
    pub tags: Vec<String>,
    pub excerpt: String,
}

#[derive(Debug, Default)]
struct FusedEntry {
    score: f32,
    bm25: Option<f32>,
    semantic: Option<f32>,
    excerpt: Option<String>,
}

#[derive(Debug, Clone)]
enum ActiveEmbedder {
    LocalHash,
    Ollama {
        client: reqwest::Client,
        endpoint: String,
        model: String,
    },
}

/// Hybrid retrieval engine pairing Tantivy BM25 full-text search with dense vector search
/// fused via Reciprocal Rank Fusion (RRF).
pub struct HybridSearchIndex {
    index: Index,
    reader: IndexReader,
    path_field: Field,
    title_field: Field,
    tags_field: Field,
    headings_field: Field,
    frontmatter_field: Field,
    body_field: Field,
    vectors: HashMap<String, Vec<f32>>,
    embedder: ActiveEmbedder,
    backend_name: String,
}

impl std::fmt::Debug for HybridSearchIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridSearchIndex")
            .field("vector_docs", &self.vectors.len())
            .field("backend_name", &self.backend_name)
            .finish()
    }
}

impl HybridSearchIndex {
    /// Build a synchronous in-memory hybrid index using Tantivy BM25 + zero-dependency local vectors.
    pub fn build_local(notes: &BTreeMap<String, ParsedNote>) -> Result<Self> {
        let mut idx = Self::build_tantivy(notes, ActiveEmbedder::LocalHash, "local-hash-1024")?;
        for (path, note) in notes {
            let text = build_embedding_text(note);
            idx.vectors
                .insert(path.clone(), local_hash_embedding(&text));
        }
        Ok(idx)
    }

    /// Build an in-memory hybrid index, using Ollama neural embeddings when configured
    /// (with automatic graceful fallback to local deterministic vectors if unreachable).
    pub async fn build_with_config(
        notes: &BTreeMap<String, ParsedNote>,
        cfg: &EmbedderConfig,
    ) -> Result<Self> {
        let Some(base_url) = cfg
            .ollama_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Self::build_local(notes);
        };

        let model = cfg
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "nomic-embed-text".to_string());
        let validated_base = validate_ollama_url(base_url, cfg.allow_remote)?;
        let endpoint = format!("{}/api/embed", validated_base.trim_end_matches('/'));
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| VaultError::Embedding(e.to_string()))?;

        let keys: Vec<String> = notes.keys().cloned().collect();
        let inputs: Vec<String> = notes.values().map(build_embedding_text).collect();

        if inputs.is_empty() {
            return Self::build_tantivy(
                notes,
                ActiveEmbedder::Ollama {
                    client,
                    endpoint,
                    model: model.clone(),
                },
                &format!("ollama:{model}"),
            );
        }

        match fetch_ollama_embeddings(&client, &endpoint, &model, &inputs).await {
            Ok(embeddings) if embeddings.len() == keys.len() => {
                let mut idx = Self::build_tantivy(
                    notes,
                    ActiveEmbedder::Ollama {
                        client,
                        endpoint,
                        model: model.clone(),
                    },
                    &format!("ollama:{model}"),
                )?;
                for (path, mut vec) in keys.into_iter().zip(embeddings) {
                    l2_normalize(&mut vec);
                    idx.vectors.insert(path, vec);
                }
                Ok(idx)
            }
            Ok(_) => {
                tracing::warn!(
                    "Ollama embedding count mismatch; falling back to local hash vectors"
                );
                Self::build_local(notes)
            }
            Err(err) => {
                tracing::warn!(
                    "Ollama embeddings unavailable ({err}); falling back to local hash vectors"
                );
                Self::build_local(notes)
            }
        }
    }

    fn build_tantivy(
        notes: &BTreeMap<String, ParsedNote>,
        embedder: ActiveEmbedder,
        backend_name: &str,
    ) -> Result<Self> {
        let mut schema_builder = Schema::builder();
        let path_field = schema_builder.add_text_field("path", STRING | STORED);
        let title_field = schema_builder.add_text_field("title", TEXT | STORED);
        let tags_field = schema_builder.add_text_field("tags", TEXT | STORED);
        let headings_field = schema_builder.add_text_field("headings", TEXT | STORED);
        let frontmatter_field = schema_builder.add_text_field("frontmatter", TEXT);
        let body_field = schema_builder.add_text_field("body", TEXT | STORED);
        let schema = schema_builder.build();

        let index = Index::create_in_ram(schema);
        let mut writer: IndexWriter = index
            .writer_with_num_threads(1, 20_000_000)
            .map_err(|e| VaultError::Search(e.to_string()))?;

        for note in notes.values() {
            let tags_joined = note.tags.join(" ");
            let headings_joined = note
                .headings
                .iter()
                .map(|h| h.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let fm_joined = note
                .frontmatter
                .iter()
                .map(|(k, v)| format!("{k} {v}"))
                .collect::<Vec<_>>()
                .join(" ");

            writer
                .add_document(doc!(
                    path_field => note.path.as_str(),
                    title_field => note.title.as_str(),
                    tags_field => tags_joined.as_str(),
                    headings_field => headings_joined.as_str(),
                    frontmatter_field => fm_joined.as_str(),
                    body_field => note.plain_text.as_str(),
                ))
                .map_err(|e| VaultError::Search(e.to_string()))?;
        }

        writer
            .commit()
            .map_err(|e| VaultError::Search(e.to_string()))?;

        let reader = index
            .reader()
            .map_err(|e| VaultError::Search(e.to_string()))?;

        Ok(Self {
            index,
            reader,
            path_field,
            title_field,
            tags_field,
            headings_field,
            frontmatter_field,
            body_field,
            vectors: HashMap::with_capacity(notes.len()),
            embedder,
            backend_name: backend_name.to_string(),
        })
    }

    pub fn backend_name(&self) -> &str {
        &self.backend_name
    }

    /// Execute synchronous search (uses local query vector when in local mode).
    pub fn search_sync(
        &self,
        query: &str,
        notes: &BTreeMap<String, ParsedNote>,
        filter: &SearchFilter,
    ) -> Result<Vec<SearchHit>> {
        let query_vec = if matches!(filter.mode, SearchMode::Hybrid | SearchMode::Semantic) {
            Some(local_hash_embedding(query))
        } else {
            None
        };
        self.execute_search(query, query_vec.as_deref(), notes, filter)
    }

    /// Execute async search (queries Ollama for query embedding when configured).
    pub async fn search_async(
        &self,
        query: &str,
        notes: &BTreeMap<String, ParsedNote>,
        filter: &SearchFilter,
    ) -> Result<Vec<SearchHit>> {
        let query_vec = if matches!(filter.mode, SearchMode::Hybrid | SearchMode::Semantic) {
            Some(self.embed_query_async(query).await)
        } else {
            None
        };
        self.execute_search(query, query_vec.as_deref(), notes, filter)
    }

    async fn embed_query_async(&self, query: &str) -> Vec<f32> {
        match &self.embedder {
            ActiveEmbedder::LocalHash => local_hash_embedding(query),
            ActiveEmbedder::Ollama {
                client,
                endpoint,
                model,
            } => {
                let inputs = vec![query.to_string()];
                match fetch_ollama_embeddings(client, endpoint, model, &inputs).await {
                    Ok(mut vecs) if !vecs.is_empty() => {
                        let mut v = vecs.remove(0);
                        l2_normalize(&mut v);
                        v
                    }
                    _ => local_hash_embedding(query),
                }
            }
        }
    }

    fn execute_search(
        &self,
        query_str: &str,
        query_vec: Option<&[f32]>,
        notes: &BTreeMap<String, ParsedNote>,
        filter: &SearchFilter,
    ) -> Result<Vec<SearchHit>> {
        let trimmed = query_str.trim();
        if trimmed.is_empty() || notes.is_empty() {
            return Ok(Vec::new());
        }

        let limit = if filter.limit == 0 {
            10
        } else {
            filter.limit.min(100)
        };
        let fetch_k = (limit * 6).max(50).min(notes.len().max(1));

        let mut bm25_ranked: Vec<(String, f32, String)> = Vec::new();
        if matches!(filter.mode, SearchMode::Bm25 | SearchMode::Hybrid) {
            bm25_ranked = self.run_bm25(trimmed, notes, filter, fetch_k)?;
        }

        let mut sem_ranked: Vec<(String, f32)> = Vec::new();
        if let Some(qvec) = query_vec
            && matches!(filter.mode, SearchMode::Semantic | SearchMode::Hybrid)
        {
            sem_ranked = self.run_semantic(qvec, notes, filter, fetch_k);
        }

        match filter.mode {
            SearchMode::Bm25 => Ok(bm25_ranked
                .into_iter()
                .take(limit)
                .filter_map(|(path, score, excerpt)| {
                    let note = notes.get(&path)?;
                    Some(SearchHit {
                        path,
                        title: note.title.clone(),
                        score,
                        bm25_score: Some(score),
                        semantic_score: None,
                        tags: note.tags.clone(),
                        excerpt,
                    })
                })
                .collect()),
            SearchMode::Semantic => Ok(sem_ranked
                .into_iter()
                .take(limit)
                .filter_map(|(path, score)| {
                    let note = notes.get(&path)?;
                    Some(SearchHit {
                        path,
                        title: note.title.clone(),
                        score,
                        bm25_score: None,
                        semantic_score: Some(score),
                        tags: note.tags.clone(),
                        excerpt: fallback_excerpt(&note.plain_text, 200),
                    })
                })
                .collect()),
            SearchMode::Hybrid => {
                let mut fused: HashMap<String, FusedEntry> = HashMap::new();

                for (rank, (path, score, excerpt)) in bm25_ranked.into_iter().enumerate() {
                    let rrf = 1.0 / (RRF_K + (rank as f32) + 1.0);
                    let entry = fused.entry(path).or_default();
                    entry.score += rrf;
                    entry.bm25 = Some(score);
                    entry.excerpt = Some(excerpt);
                }

                for (rank, (path, score)) in sem_ranked.into_iter().enumerate() {
                    let rrf = 1.0 / (RRF_K + (rank as f32) + 1.0);
                    let entry = fused.entry(path).or_default();
                    entry.score += rrf;
                    entry.semantic = Some(score);
                }

                let mut items: Vec<(String, FusedEntry)> = fused.into_iter().collect();
                items.sort_by(|a, b| b.1.score.total_cmp(&a.1.score).then_with(|| a.0.cmp(&b.0)));

                Ok(items
                    .into_iter()
                    .take(limit)
                    .filter_map(|(path, entry)| {
                        let note = notes.get(&path)?;
                        let snippet = entry
                            .excerpt
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| fallback_excerpt(&note.plain_text, 200));
                        Some(SearchHit {
                            path,
                            title: note.title.clone(),
                            score: entry.score,
                            bm25_score: entry.bm25,
                            semantic_score: entry.semantic,
                            tags: note.tags.clone(),
                            excerpt: snippet,
                        })
                    })
                    .collect())
            }
        }
    }

    fn run_bm25(
        &self,
        query_str: &str,
        notes: &BTreeMap<String, ParsedNote>,
        filter: &SearchFilter,
        fetch_k: usize,
    ) -> Result<Vec<(String, f32, String)>> {
        let searcher = self.reader.searcher();
        let mut parser = QueryParser::for_index(
            &self.index,
            vec![
                self.title_field,
                self.tags_field,
                self.headings_field,
                self.frontmatter_field,
                self.body_field,
            ],
        );
        parser.set_field_boost(self.title_field, 3.0);
        parser.set_field_boost(self.tags_field, 2.0);
        parser.set_field_boost(self.headings_field, 1.8);
        parser.set_field_boost(self.frontmatter_field, 1.5);
        parser.set_field_boost(self.body_field, 1.0);

        let (query, _) = parser.parse_query_lenient(query_str);
        let top_docs = searcher
            .search(&query, &TopDocs::with_limit(fetch_k).order_by_score())
            .map_err(|e| VaultError::Search(e.to_string()))?;

        let snippet_gen = SnippetGenerator::create(&searcher, &*query, self.body_field).ok();
        let mut results = Vec::with_capacity(top_docs.len());

        for (score, doc_addr) in top_docs {
            let doc: TantivyDocument = searcher
                .doc(doc_addr)
                .map_err(|e| VaultError::Search(e.to_string()))?;
            let Some(path) = doc
                .get_first(self.path_field)
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
            else {
                continue;
            };
            let Some(note) = notes.get(&path) else {
                continue;
            };
            if !matches_filter(note, filter) {
                continue;
            }

            let excerpt = snippet_gen
                .as_ref()
                .map(|g| g.snippet_from_doc(&doc).fragment().trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| fallback_excerpt(&note.plain_text, 200));

            results.push((path, score, excerpt));
        }

        Ok(results)
    }

    fn run_semantic(
        &self,
        query_vec: &[f32],
        notes: &BTreeMap<String, ParsedNote>,
        filter: &SearchFilter,
        fetch_k: usize,
    ) -> Vec<(String, f32)> {
        let mut scored: Vec<(String, f32)> = notes
            .iter()
            .filter(|(_, note)| matches_filter(note, filter))
            .filter_map(|(path, _)| {
                let doc_vec = self.vectors.get(path)?;
                let sim = cosine_dot(query_vec, doc_vec);
                if sim > 0.15 {
                    Some((path.clone(), sim))
                } else {
                    None
                }
            })
            .collect();

        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(fetch_k);
        scored
    }
}

fn matches_filter(note: &ParsedNote, filter: &SearchFilter) -> bool {
    if let Some(folder) = &filter.folder {
        let prefix = folder
            .trim()
            .replace('\\', "/")
            .trim_matches('/')
            .to_ascii_lowercase();
        if !prefix.is_empty() {
            let note_lower = note.path.to_ascii_lowercase();
            let folder_slash = format!("{prefix}/");
            if !note_lower.starts_with(&folder_slash) && note_lower != prefix {
                return false;
            }
        }
    }

    if let Some(tag) = &filter.tag {
        let needle = tag.trim().trim_start_matches('#').to_ascii_lowercase();
        if !needle.is_empty() {
            let child_prefix = format!("{needle}/");
            let has_tag = note
                .tags
                .iter()
                .any(|t| t == &needle || t.starts_with(&child_prefix));
            if !has_tag {
                return false;
            }
        }
    }

    true
}

fn build_embedding_text(note: &ParsedNote) -> String {
    let mut out = String::with_capacity(note.title.len() + note.plain_text.len().min(4000) + 128);
    out.push_str(&note.title);
    out.push('\n');
    if !note.tags.is_empty() {
        out.push_str(&note.tags.join(" "));
        out.push('\n');
    }
    for heading in &note.headings {
        out.push_str(&heading.text);
        out.push(' ');
    }
    out.push('\n');
    for ch in note.plain_text.chars().take(4000) {
        out.push(ch);
    }
    out
}

/// Deterministic, zero-dependency 1024-dimensional feature-hashed semantic vector combining
/// word tokens, word bigrams, and character trigrams (for multilingual & typo resilience).
pub fn local_hash_embedding(text: &str) -> Vec<f32> {
    let mut vec = vec![0.0f32; LOCAL_VECTOR_DIM];
    let tokens: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .map(|s| s.to_lowercase())
        .filter(|s| s.chars().count() >= 2)
        .collect();

    for token in &tokens {
        accumulate_hash(&mut vec, token.as_bytes(), 2.0);
        let chars: Vec<char> = token.chars().collect();
        if chars.len() >= 3 {
            for win in chars.windows(3) {
                let tri: String = win.iter().collect();
                accumulate_hash(&mut vec, tri.as_bytes(), 0.7);
            }
        }
    }

    for pair in tokens.windows(2) {
        let bigram = format!("{}_{}", pair[0], pair[1]);
        accumulate_hash(&mut vec, bigram.as_bytes(), 1.5);
    }

    l2_normalize(&mut vec);
    vec
}

fn accumulate_hash(vec: &mut [f32], bytes: &[u8], weight: f32) {
    let h = fnv1a_64(bytes);
    let bucket = (h as usize) % vec.len();
    let sign = if ((h >> 63) & 1) == 0 { 1.0 } else { -1.0 };
    vec[bucket] += sign * weight;
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn l2_normalize(vec: &mut [f32]) {
    let norm_sq: f32 = vec.iter().map(|v| v * v).sum();
    if norm_sq > 0.0 {
        let inv = 1.0 / norm_sq.sqrt();
        for v in vec.iter_mut() {
            *v *= inv;
        }
    }
}

fn cosine_dot(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

fn fallback_excerpt(text: &str, max_chars: usize) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        compact
    } else {
        let mut s: String = compact.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

#[derive(Serialize)]
struct OllamaEmbedRequest<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Deserialize)]
struct OllamaEmbedResponse {
    embeddings: Vec<Vec<f32>>,
}

async fn fetch_ollama_embeddings(
    client: &reqwest::Client,
    endpoint: &str,
    model: &str,
    inputs: &[String],
) -> Result<Vec<Vec<f32>>> {
    let mut all = Vec::with_capacity(inputs.len());
    for chunk in inputs.chunks(32) {
        let resp = client
            .post(endpoint)
            .json(&OllamaEmbedRequest {
                model,
                input: chunk,
            })
            .send()
            .await
            .map_err(|e| VaultError::Embedding(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(VaultError::Embedding(format!(
                "Ollama returned HTTP {}",
                resp.status()
            )));
        }

        let parsed: OllamaEmbedResponse = resp
            .json()
            .await
            .map_err(|e| VaultError::Embedding(e.to_string()))?;
        all.extend(parsed.embeddings);
    }
    Ok(all)
}

/// Validate an Ollama base URL to prevent SSRF via non-HTTP schemes, embedded credentials,
/// or unintended remote/cloud-metadata hosts when `allow_remote` is false.
pub fn validate_ollama_url(raw: &str, allow_remote: bool) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| VaultError::Embedding(format!("invalid ollama URL: {raw}")))?;

    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(VaultError::Embedding(format!(
            "unsupported ollama URL scheme '{scheme}'; expected http or https"
        )));
    }

    if rest.contains(['?', '#', '\\']) || rest.chars().any(char::is_whitespace) {
        return Err(VaultError::Embedding(format!(
            "invalid ollama URL (unexpected query, fragment, backslash, or whitespace): {raw}"
        )));
    }

    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(VaultError::Embedding(format!(
            "invalid ollama URL authority (credentials or empty host rejected): {raw}"
        )));
    }

    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_bracket.split_once(']') else {
            return Err(VaultError::Embedding(format!(
                "invalid IPv6 literal in ollama URL: {raw}"
            )));
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return Err(VaultError::Embedding(format!(
                "invalid port syntax in ollama URL: {raw}"
            )));
        }
        ipv6
    } else {
        authority.split(':').next().unwrap_or("")
    };

    if host.is_empty() {
        return Err(VaultError::Embedding(format!(
            "empty host in ollama URL: {raw}"
        )));
    }

    if !allow_remote && !is_loopback_host(host) {
        return Err(VaultError::Embedding(format!(
            "refusing non-loopback ollama host '{host}'; pass --allow-remote-ollama to override"
        )));
    }

    Ok(trimmed.to_string())
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse_note;

    #[test]
    fn hybrid_search_ranks_relevant_notes_with_filters() {
        let mut notes = BTreeMap::new();
        notes.insert(
            "eng/rust-mcp.md".into(),
            parse_note(
                "eng/rust-mcp.md",
                "---\ntags: [rust/mcp, architecture]\n---\n# Rust MCP Server\nZero-dependency stdio server using rmcp and Tantivy BM25 hybrid retrieval.",
            ),
        );
        notes.insert(
            "recipes/rendang.md".into(),
            parse_note(
                "recipes/rendang.md",
                "---\ntags: [culinary]\n---\n# Beef Rendang\nSlow-cooked spiced coconut beef dish from Minangkabau.",
            ),
        );

        let idx = HybridSearchIndex::build_local(&notes).unwrap();
        let hits = idx
            .search_sync(
                "Tantivy BM25 retrieval",
                &notes,
                &SearchFilter {
                    mode: SearchMode::Hybrid,
                    limit: 5,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].path, "eng/rust-mcp.md");

        let filtered = idx
            .search_sync(
                "Rust",
                &notes,
                &SearchFilter {
                    folder: Some("recipes".into()),
                    mode: SearchMode::Hybrid,
                    limit: 5,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(filtered.is_empty());
    }

    #[test]
    fn validates_ollama_url_for_ssrf_safety() {
        assert!(validate_ollama_url("http://127.0.0.1:11434", false).is_ok());
        assert!(validate_ollama_url("http://localhost:11434", false).is_ok());
        assert!(validate_ollama_url("http://[::1]:11434", false).is_ok());
        assert!(validate_ollama_url("https://ollama.internal.example", true).is_ok());

        for bad in [
            "file:///etc/passwd",
            "ftp://127.0.0.1:11434",
            "http://169.254.169.254/latest/meta-data",
            "http://user:pass@127.0.0.1:11434",
            "http://127.0.0.1:11434?x=1",
            "https://evil.example",
            "http://127.0.0.1:11434#frag",
        ] {
            assert!(
                validate_ollama_url(bad, false).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }
}
