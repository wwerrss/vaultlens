use std::collections::BTreeMap;
use std::sync::Arc;

use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        CallToolResult, ContentBlock, Implementation, ListResourceTemplatesResult,
        ListResourcesResult, PaginatedRequestParams, ReadResourceRequestParams,
        ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ResourceTemplate,
        ServerCapabilities, ServerConfig, Tool,
    },
    schemars,
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use tokio::sync::RwLock;
use vaultlens_core::{
    ListFilter, PatchOperation, SearchFilter, SearchMode, Vault, VaultError, decode_uri_path,
};

/// MCP server exposing direct-disk Obsidian/Markdown search, graph analytics,
/// and surgical note patching over `stdio`.
#[derive(Clone)]
pub struct VaultLensServer {
    vault: Arc<RwLock<Vault>>,
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct VaultListArgs {
    /// Optional folder prefix (e.g., "02_Engineering")
    pub folder: Option<String>,
    /// Optional tag filter (matches nested tags like "rust" -> "rust/async")
    pub tag: Option<String>,
    /// Optional YAML frontmatter key that must exist
    pub frontmatter_key: Option<String>,
    /// Optional YAML frontmatter value to match (case-insensitive)
    pub frontmatter_value: Option<String>,
    /// Pagination offset (default: 0)
    pub offset: Option<usize>,
    /// Maximum notes to return (default: 50, max: 500)
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct VaultSearchArgs {
    /// Natural-language or keyword search query
    pub query: String,
    /// Ranking strategy: "hybrid" (default, Tantivy BM25 + semantic RRF), "bm25", or "semantic"
    pub mode: Option<String>,
    /// Optional folder prefix filter
    pub folder: Option<String>,
    /// Optional tag filter (supports hierarchical tag prefixes)
    pub tag: Option<String>,
    /// Maximum results to return (default: 10, max: 100)
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct NoteReadArgs {
    /// Vault-relative path (e.g., "eng/adr-01.md") or Obsidian note name/alias
    pub path: String,
    /// Optional heading text to read only that section (saves tokens on large notes)
    pub heading: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct NoteOutlineArgs {
    /// Vault-relative path or Obsidian note name/alias
    pub path: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GraphNeighborsArgs {
    /// Vault-relative path or Obsidian note name/alias
    pub path: String,
    /// Multi-hop BFS depth (1 to 4, default: 2)
    pub depth: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TagIndexArgs {
    /// Optional tag or tag prefix (e.g., "rust") to list matching note paths instead of all tag counts
    pub tag: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct NoteCreateArgs {
    /// Target vault-relative path (".md" appended automatically if omitted)
    pub path: String,
    /// Markdown body content
    pub content: String,
    /// Optional YAML frontmatter key/value pairs
    pub frontmatter: Option<BTreeMap<String, JsonValue>>,
    /// Allow overwriting an existing note (default: false)
    pub overwrite: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct NotePatchArgs {
    /// Vault-relative path or Obsidian note name/alias
    pub path: String,
    /// Operation: "append_to_section", "prepend_to_section", "replace_section", or "append_to_note"
    pub operation: String,
    /// Target heading text (required except for "append_to_note")
    pub heading: Option<String>,
    /// Markdown content to insert
    pub content: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct FrontmatterUpdateArgs {
    /// Vault-relative path or Obsidian note name/alias
    pub path: String,
    /// YAML frontmatter keys to set or update
    pub set: Option<BTreeMap<String, JsonValue>>,
    /// YAML frontmatter keys to delete
    pub remove: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
struct MutationResponse {
    status: &'static str,
    path: String,
}

#[tool_router]
impl VaultLensServer {
    pub fn new(vault: Arc<RwLock<Vault>>) -> Self {
        Self {
            vault,
            tool_router: Self::tool_router(),
        }
    }

    /// Construct a read-only server that hides write/mutation tools from `tools/list`
    /// and rejects calls to them (defense-in-depth alongside `VaultConfig::read_only`).
    pub fn new_read_only(vault: Arc<RwLock<Vault>>) -> Self {
        let mut tool_router = Self::tool_router();
        for name in ["note_create", "note_patch", "frontmatter_update"] {
            tool_router.remove_route(name);
        }
        Self { vault, tool_router }
    }

    /// Return all active MCP tool definitions (including hint annotations).
    pub fn registered_tools(&self) -> Vec<Tool> {
        self.tool_router.list_all()
    }

    /// Access the underlying `rmcp` tool router.
    pub fn router(&self) -> &ToolRouter<Self> {
        &self.tool_router
    }

    /// Return all registered MCP tool names (useful for inspection and testing).
    pub fn registered_tool_names() -> Vec<String> {
        let mut names: Vec<String> = Self::tool_router()
            .list_all()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect();
        names.sort();
        names
    }

    #[tool(
        name = "vault_stats",
        description = "Return high-level vault statistics: note count, words, tags, links, broken links, orphans, search backend, and index latency.",
        annotations(
            title = "Vault Stats",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn vault_stats(&self) -> Result<CallToolResult, McpError> {
        let vault = self.vault.read().await;
        json_result(&vault.stats())
    }

    #[tool(
        name = "vault_list",
        description = "List notes in the vault with optional folder, tag, and YAML frontmatter filters.",
        annotations(
            title = "List Notes",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn vault_list(
        &self,
        Parameters(args): Parameters<VaultListArgs>,
    ) -> Result<CallToolResult, McpError> {
        let vault = self.vault.read().await;
        let filter = ListFilter {
            folder: args.folder,
            tag: args.tag,
            frontmatter_key: args.frontmatter_key,
            frontmatter_value: args.frontmatter_value,
            offset: args.offset.unwrap_or(0),
            limit: args.limit.unwrap_or(50),
        };
        json_result(&vault.list_notes(&filter))
    }

    #[tool(
        name = "vault_search",
        description = "Search the vault using hybrid Tantivy BM25 + semantic vector Reciprocal Rank Fusion (RRF), pure BM25, or pure semantic similarity.",
        annotations(
            title = "Search Vault",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn vault_search(
        &self,
        Parameters(args): Parameters<VaultSearchArgs>,
    ) -> Result<CallToolResult, McpError> {
        let mode = parse_search_mode(args.mode.as_deref())?;
        let filter = SearchFilter {
            folder: args.folder,
            tag: args.tag,
            mode,
            limit: args.limit.unwrap_or(10),
        };
        let vault = self.vault.read().await;
        let hits = vault
            .search_async(&args.query, &filter)
            .await
            .map_err(map_vault_err)?;
        json_result(&hits)
    }

    #[tool(
        name = "note_read",
        description = "Read a note (full content or a single heading section) along with parsed frontmatter, tags, outline, outgoing links, and incoming backlinks.",
        annotations(
            title = "Read Note",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn note_read(
        &self,
        Parameters(args): Parameters<NoteReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        let vault = self.vault.read().await;
        let note = vault
            .read_note(&args.path, args.heading.as_deref())
            .map_err(map_vault_err)?;
        json_result(&note)
    }

    #[tool(
        name = "note_outline",
        description = "Return the structured Markdown heading tree (H1-H6 with line numbers) of a note without loading full body text.",
        annotations(
            title = "Note Outline",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn note_outline(
        &self,
        Parameters(args): Parameters<NoteOutlineArgs>,
    ) -> Result<CallToolResult, McpError> {
        let vault = self.vault.read().await;
        let (path, headings) = vault.note_outline(&args.path).map_err(map_vault_err)?;
        json_result(&json!({ "path": path, "headings": headings }))
    }

    #[tool(
        name = "graph_neighbors",
        description = "Inspect outgoing wikilinks, incoming backlinks with line context, and N-hop connected notes around a focal note.",
        annotations(
            title = "Graph Neighbors",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn graph_neighbors(
        &self,
        Parameters(args): Parameters<GraphNeighborsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let vault = self.vault.read().await;
        let hood = vault
            .graph_neighbors(&args.path, args.depth.unwrap_or(2))
            .map_err(map_vault_err)?;
        json_result(&hood)
    }

    #[tool(
        name = "graph_audit",
        description = "Audit vault knowledge-graph health: detect broken wikilinks, orphan notes, duplicate filename stems, and top connected hubs.",
        annotations(
            title = "Audit Knowledge Graph",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn graph_audit(&self) -> Result<CallToolResult, McpError> {
        let vault = self.vault.read().await;
        json_result(&vault.graph_audit())
    }

    #[tool(
        name = "tag_index",
        description = "List all tags with note counts, or return all notes matching a specific tag or hierarchical tag prefix.",
        annotations(
            title = "Tag Index",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn tag_index(
        &self,
        Parameters(args): Parameters<TagIndexArgs>,
    ) -> Result<CallToolResult, McpError> {
        let vault = self.vault.read().await;
        match args.tag.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            Some(tag) => {
                let notes = vault.notes_for_tag(tag);
                json_result(&json!({ "tag": tag, "count": notes.len(), "notes": notes }))
            }
            None => json_result(&vault.tag_counts()),
        }
    }

    #[tool(
        name = "note_create",
        description = "Atomically create a new Markdown note with optional YAML frontmatter (respects --read-only and sandbox path checks).",
        annotations(
            title = "Create Note",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn note_create(
        &self,
        Parameters(args): Parameters<NoteCreateArgs>,
    ) -> Result<CallToolResult, McpError> {
        let mut vault = self.vault.write().await;
        let path = vault
            .create_note(
                &args.path,
                &args.content,
                args.frontmatter.as_ref(),
                args.overwrite.unwrap_or(false),
            )
            .map_err(map_vault_err)?;
        json_result(&MutationResponse {
            status: "created",
            path,
        })
    }

    #[tool(
        name = "note_patch",
        description = "Surgically append, prepend, or replace content under a specific Markdown heading (or append to end of note) atomically without overwriting unrelated sections.",
        annotations(
            title = "Patch Note",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn note_patch(
        &self,
        Parameters(args): Parameters<NotePatchArgs>,
    ) -> Result<CallToolResult, McpError> {
        let op = parse_patch_op(&args.operation)?;
        let mut vault = self.vault.write().await;
        let path = vault
            .patch_note(&args.path, args.heading.as_deref(), op, &args.content)
            .map_err(map_vault_err)?;
        json_result(&MutationResponse {
            status: "patched",
            path,
        })
    }

    #[tool(
        name = "frontmatter_update",
        description = "Surgically set, merge, or remove YAML frontmatter keys while preserving the Markdown note body byte-for-byte.",
        annotations(
            title = "Update Frontmatter",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn frontmatter_update(
        &self,
        Parameters(args): Parameters<FrontmatterUpdateArgs>,
    ) -> Result<CallToolResult, McpError> {
        let set = args.set.unwrap_or_default();
        let remove = args.remove.unwrap_or_default();
        let mut vault = self.vault.write().await;
        let path = vault
            .update_frontmatter(&args.path, &set, &remove)
            .map_err(map_vault_err)?;
        json_result(&MutationResponse {
            status: "frontmatter_updated",
            path,
        })
    }
}

#[tool_handler]
impl ServerHandler for VaultLensServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::from_build_env())
        .with_instructions(
            "VaultLens provides headless direct-disk Obsidian/Markdown hybrid search (Tantivy BM25 + semantic RRF), wikilink graph traversal, graph auditing, and surgical atomic note/frontmatter patching."
                .to_string(),
        )
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let vault = self.vault.read().await;
        let mut resources = vec![
            Resource::new("vault://stats", "Vault Statistics")
                .with_description("JSON overview of vault notes, tags, links, and health metrics")
                .with_mime_type("application/json"),
        ];

        for note in vault.list_notes(&ListFilter {
            limit: 100,
            ..Default::default()
        }) {
            let uri = format!("vault:///{}", note.path);
            resources.push(
                Resource::new(uri, note.title)
                    .with_description(format!("Markdown note: {}", note.path))
                    .with_mime_type("text/markdown"),
            );
        }

        Ok(ListResourcesResult {
            resources,
            ..Default::default()
        })
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        let template = ResourceTemplate::new("vault:///{path}", "Obsidian Markdown Note")
            .with_description("Read raw Markdown content of any note inside the vault")
            .with_mime_type("text/markdown");

        Ok(ListResourceTemplatesResult {
            resource_templates: vec![template],
            ..Default::default()
        })
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri.clone();
        let vault = self.vault.read().await;

        if uri == "vault://stats" {
            let body = serde_json::to_string_pretty(&vault.stats())
                .map_err(|e| McpError::internal_error(e.to_string(), None))?;
            return Ok(ReadResourceResult::new(vec![
                ResourceContents::text(body, uri).with_mime_type("application/json"),
            ])
            .into());
        }

        if let Some(rel) = uri.strip_prefix("vault:///") {
            let decoded = decode_uri_path(rel).map_err(map_vault_err)?;
            let (_, raw) = vault.raw_note_content(&decoded).map_err(|err| match err {
                VaultError::NoteNotFound(_) => {
                    McpError::resource_not_found("note_not_found", Some(json!({ "uri": uri })))
                }
                other => map_vault_err(other),
            })?;
            return Ok(ReadResourceResult::new(vec![
                ResourceContents::text(raw, uri).with_mime_type("text/markdown"),
            ])
            .into());
        }

        Err(McpError::resource_not_found(
            "unsupported_resource_uri",
            Some(json!({ "uri": uri })),
        ))
    }
}

fn json_result<T: Serialize>(value: &T) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn parse_search_mode(raw: Option<&str>) -> Result<SearchMode, McpError> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("hybrid") => Ok(SearchMode::Hybrid),
        Some("bm25") => Ok(SearchMode::Bm25),
        Some("semantic") => Ok(SearchMode::Semantic),
        Some(other) => Err(McpError::invalid_params(
            format!("invalid search mode '{other}'; expected 'hybrid', 'bm25', or 'semantic'"),
            None,
        )),
    }
}

fn parse_patch_op(raw: &str) -> Result<PatchOperation, McpError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "replace_section" => Ok(PatchOperation::ReplaceSection),
        "append_to_section" => Ok(PatchOperation::AppendToSection),
        "prepend_to_section" => Ok(PatchOperation::PrependToSection),
        "append_to_note" => Ok(PatchOperation::AppendToNote),
        other => Err(McpError::invalid_params(
            format!(
                "invalid patch operation '{other}'; expected 'replace_section', 'append_to_section', 'prepend_to_section', or 'append_to_note'"
            ),
            None,
        )),
    }
}

fn map_vault_err(err: VaultError) -> McpError {
    match err {
        VaultError::PathTraversal(msg)
        | VaultError::NoteAlreadyExists(msg)
        | VaultError::HeadingNotFound(msg)
        | VaultError::InvalidFrontmatter(msg) => McpError::invalid_params(msg, None),
        VaultError::NoteNotFound(msg) => McpError::resource_not_found(msg, None),
        VaultError::ReadOnlyMode => {
            McpError::invalid_params("vault is open in read-only mode", None)
        }
        other => McpError::internal_error(other.to_string(), None),
    }
}
