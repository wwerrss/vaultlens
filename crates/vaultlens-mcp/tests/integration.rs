use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use rmcp::ServerHandler;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::RwLock;
use vaultlens_core::{
    ListFilter, PatchOperation, SearchFilter, SearchMode, Vault, VaultConfig, VaultError,
};
use vaultlens_mcp::mcp::VaultLensServer;

fn create_sample_vault() -> TempDir {
    let dir = TempDir::new().expect("create temp vault");
    let root = dir.path();

    fs::create_dir_all(root.join("00_Home")).unwrap();
    fs::create_dir_all(root.join("01_Engineering")).unwrap();
    fs::create_dir_all(root.join("02_Notes")).unwrap();
    fs::create_dir_all(root.join(".obsidian")).unwrap();

    fs::write(root.join(".obsidian/app.json"), r#"{"theme":"obsidian"}"#).unwrap();

    fs::write(
        root.join("00_Home/Index.md"),
        "\
---
title: Vault Home
tags:
  - moc
  - knowledge
---

# Vault Home

Start here: [[Architecture]] and [[ADR-001]] and [[Nonexistent]].
",
    )
    .unwrap();

    fs::write(
        root.join("01_Engineering/Architecture.md"),
        "\
---
title: System Architecture
tags:
  - rust/mcp
  - architecture
aliases:
  - ADR-001
status: draft
---

# System Architecture

VaultLens combines Tantivy BM25 lexical scoring with dense vector Reciprocal Rank Fusion.
See [[Index]] and [[Search Notes#Hybrid RRF]].

## Decisions

- Use Rust Edition 2024 with zero unsafe code.

## Next Steps

- Ship cross-platform binaries.
",
    )
    .unwrap();

    fs::write(
        root.join("02_Notes/Search Notes.md"),
        "\
# Search Notes

## Hybrid RRF

Reciprocal Rank Fusion balances exact technical keyword matches with conceptual similarity.
Tagged #rust/search and #retrieval.
",
    )
    .unwrap();

    fs::write(
        root.join("02_Notes/Orphan.md"),
        "# Standalone Idea\n\nCompletely isolated draft note.\n",
    )
    .unwrap();

    dir
}

#[test]
fn end_to_end_vault_search_graph_audit_and_atomic_patching() {
    let dir = create_sample_vault();
    let mut vault = Vault::open(VaultConfig::new(dir.path())).expect("open vault");

    let stats = vault.stats();
    assert_eq!(stats.total_notes, 4);
    assert_eq!(stats.broken_links, 1);
    assert_eq!(stats.orphan_notes, 1);

    // Hybrid search finds the architecture note first.
    let hits = vault
        .search(
            "Tantivy BM25 Reciprocal Rank Fusion",
            &SearchFilter {
                mode: SearchMode::Hybrid,
                limit: 5,
                ..Default::default()
            },
        )
        .expect("hybrid search");
    assert!(!hits.is_empty());
    assert_eq!(hits[0].path, "01_Engineering/Architecture.md");

    // Frontmatter filter works cleanly.
    let drafts = vault.list_notes(&ListFilter {
        frontmatter_key: Some("status".into()),
        frontmatter_value: Some("draft".into()),
        ..Default::default()
    });
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].path, "01_Engineering/Architecture.md");

    // Graph audit detects broken link and orphan note.
    let audit = vault.graph_audit();
    assert_eq!(audit.broken_links.len(), 1);
    assert_eq!(audit.broken_links[0].target, "Nonexistent");
    assert_eq!(audit.orphan_notes, vec!["02_Notes/Orphan.md"]);

    // 2-hop neighborhood reaches Search Notes from Index via Architecture.
    let hood = vault.graph_neighbors("00_Home/Index.md", 2).unwrap();
    assert!(
        hood.connected_nodes
            .iter()
            .any(|n| n.path == "02_Notes/Search Notes.md" && n.depth == 2)
    );

    // Surgical section read and heading patch preserve sibling sections.
    let section = vault
        .read_note("Architecture", Some("Decisions"))
        .expect("read section");
    assert!(section.content.contains("zero unsafe code"));
    assert!(!section.content.contains("Next Steps"));

    vault
        .patch_note(
            "ADR-001",
            Some("Decisions"),
            PatchOperation::AppendToSection,
            "- Enforce canonical VaultPath sandboxing.",
        )
        .expect("patch note");

    let updated = vault
        .read_note("01_Engineering/Architecture.md", None)
        .unwrap();
    assert!(updated.content.contains("canonical VaultPath sandboxing"));
    assert!(
        updated
            .content
            .contains("## Next Steps\n\n- Ship cross-platform binaries.")
    );

    // Surgical frontmatter update preserves Markdown body.
    let mut set = BTreeMap::new();
    set.insert("status".into(), json!("approved"));
    vault
        .update_frontmatter("01_Engineering/Architecture.md", &set, &[])
        .expect("update frontmatter");

    let after_fm = vault
        .read_note("01_Engineering/Architecture.md", None)
        .unwrap();
    assert_eq!(after_fm.frontmatter.get("status"), Some(&json!("approved")));

    // Atomic note creation & duplicate guard.
    let created = vault
        .create_note(
            "02_Notes/New Note",
            "# New Note\n\nLinked to [[Architecture]].\n",
            None,
            false,
        )
        .expect("create note");
    assert_eq!(created, "02_Notes/New Note.md");
    assert!(matches!(
        vault.create_note("02_Notes/New Note", "dup", None, false),
        Err(VaultError::NoteAlreadyExists(_))
    ));
}

#[test]
fn enforces_path_traversal_and_read_only_guards() {
    let dir = create_sample_vault();
    let mut ro_cfg = VaultConfig::new(dir.path());
    ro_cfg.read_only = true;
    let mut vault = Vault::open(ro_cfg).expect("open read-only vault");

    assert!(matches!(
        vault.create_note("blocked.md", "hi", None, false),
        Err(VaultError::ReadOnlyMode)
    ));
    assert!(matches!(
        vault.patch_note("00_Home/Index.md", None, PatchOperation::AppendToNote, "x"),
        Err(VaultError::ReadOnlyMode)
    ));

    let mut rw_vault = Vault::open(VaultConfig::new(dir.path())).unwrap();
    assert!(matches!(
        rw_vault.create_note("../../escape.md", "bad", None, false),
        Err(VaultError::PathTraversal(_))
    ));
    assert!(matches!(
        rw_vault.create_note(".obsidian/hijack.md", "bad", None, false),
        Err(VaultError::PathTraversal(_))
    ));
}

#[test]
fn mcp_server_registers_all_eleven_tools_and_capabilities() {
    let dir = create_sample_vault();
    let vault = Vault::open(VaultConfig::new(dir.path())).unwrap();
    let server = VaultLensServer::new(Arc::new(RwLock::new(vault)));

    let info = server.get_info();
    assert!(info.capabilities.tools.is_some());
    assert!(info.capabilities.resources.is_some());

    let tools = VaultLensServer::registered_tool_names();
    assert_eq!(
        tools,
        vec![
            "frontmatter_update",
            "graph_audit",
            "graph_neighbors",
            "note_create",
            "note_outline",
            "note_patch",
            "note_read",
            "tag_index",
            "vault_list",
            "vault_search",
            "vault_stats",
        ]
    );
}
