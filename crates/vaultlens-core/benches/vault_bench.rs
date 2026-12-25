use std::collections::BTreeMap;
use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use vaultlens_core::{
    ParsedNote, SearchFilter, SearchMode, VaultGraph, parse_note,
    search::HybridSearchIndex,
};

fn build_synthetic_notes(count: usize) -> BTreeMap<String, ParsedNote> {
    let mut notes = BTreeMap::new();
    for i in 0..count {
        let next = (i + 1) % count;
        let hub = i % 10;
        let path = format!("notes/topic-{hub}/note-{i:04}.md");
        let raw = format!(
            "---\ntitle: Engineering Note {i}\ntags: [rust/systems, topic-{hub}]\n---\n\n\
             # Engineering Note {i}\n\n\
             Design overview for async indexing, Tantivy BM25 ranking, and Obsidian graph traversal.\n\
             Related: [[note-{next:04}]] and [[note-{hub:04}]].\n\n\
             ## Decisions\n\n\
             Use zero-copy buffers and Reciprocal Rank Fusion for hybrid search latency.\n"
        );
        notes.insert(path.clone(), parse_note(&path, &raw));
    }
    notes
}

fn bench_vaultlens(c: &mut Criterion) {
    let sample_md = "\
---
title: Architecture ADR
tags: [rust/mcp, obsidian]
aliases: [ADR-42]
---
# Architecture ADR
Links to [[Storage#WAL|WAL]] and [[Search]].
## Decisions
Use Tantivy BM25 fused with local vectors via RRF.
";

    c.bench_function("parse_markdown_note", |b| {
        b.iter(|| parse_note(black_box("eng/adr.md"), black_box(sample_md)));
    });

    let notes = build_synthetic_notes(250);

    c.bench_function("build_graph_250_notes", |b| {
        b.iter(|| VaultGraph::build(black_box(&notes)));
    });

    let index = HybridSearchIndex::build_local(&notes).expect("build search index");
    let bm25_filter = SearchFilter {
        mode: SearchMode::Bm25,
        limit: 10,
        ..Default::default()
    };
    let hybrid_filter = SearchFilter {
        mode: SearchMode::Hybrid,
        limit: 10,
        ..Default::default()
    };

    c.bench_function("search_bm25_250_notes", |b| {
        b.iter(|| {
            index
                .search_sync(
                    black_box("Tantivy Reciprocal Rank Fusion"),
                    black_box(&notes),
                    black_box(&bm25_filter),
                )
                .unwrap()
        });
    });

    c.bench_function("search_hybrid_rrf_250_notes", |b| {
        b.iter(|| {
            index
                .search_sync(
                    black_box("Tantivy Reciprocal Rank Fusion"),
                    black_box(&notes),
                    black_box(&hybrid_filter),
                )
                .unwrap()
        });
    });
}

criterion_group!(benches, bench_vaultlens);
criterion_main!(benches);
