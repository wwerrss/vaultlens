use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::markdown::ParsedNote;

/// A resolved outgoing link from one note to another (or unresolved if broken).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedLink {
    pub raw_target: String,
    pub resolved_path: Option<String>,
    pub anchor: Option<String>,
    pub alias: Option<String>,
    pub is_embed: bool,
    pub line: usize,
}

/// An incoming link (backlink) pointing to a target note.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Backlink {
    pub source_path: String,
    pub raw_target: String,
    pub anchor: Option<String>,
    pub line: usize,
    pub context: String,
}

/// A broken (unresolved) wikilink found during graph audit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokenLink {
    pub source_path: String,
    pub target: String,
    pub line: usize,
}

/// A node in a multi-hop neighborhood traversal around a note.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NeighborNode {
    pub path: String,
    pub title: String,
    pub depth: usize,
    pub in_degree: usize,
    pub out_degree: usize,
}

/// Connected graph neighborhood around a focal note.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNeighborhood {
    pub note_path: String,
    pub outgoing: Vec<ResolvedLink>,
    pub backlinks: Vec<Backlink>,
    pub connected_nodes: Vec<NeighborNode>,
}

/// Degree summary for highly connected hub notes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubNote {
    pub path: String,
    pub title: String,
    pub in_degree: usize,
    pub out_degree: usize,
    pub total_degree: usize,
}

/// Duplicate filename stems that can cause Obsidian shortest-path ambiguity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateStem {
    pub stem: String,
    pub paths: Vec<String>,
}

/// Comprehensive knowledge-graph health audit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphAudit {
    pub total_notes: usize,
    pub total_links: usize,
    pub resolved_links: usize,
    pub broken_links: Vec<BrokenLink>,
    pub orphan_notes: Vec<String>,
    pub duplicate_stems: Vec<DuplicateStem>,
    pub top_hubs: Vec<HubNote>,
}

/// Tag frequency summary across the vault.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagCount {
    pub tag: String,
    pub count: usize,
}

/// Directed Obsidian knowledge graph built directly from parsed Markdown notes.
#[derive(Debug, Default, Clone)]
pub struct VaultGraph {
    outgoing: BTreeMap<String, Vec<ResolvedLink>>,
    incoming: BTreeMap<String, Vec<Backlink>>,
    broken: Vec<BrokenLink>,
    duplicate_stems: Vec<DuplicateStem>,
    titles: BTreeMap<String, String>,
    tags: BTreeMap<String, Vec<String>>,
    exact_lookup: HashMap<String, String>,
    stem_lookup: HashMap<String, Vec<String>>,
    alias_lookup: HashMap<String, String>,
}

impl VaultGraph {
    /// Build a complete directed link graph with Obsidian shortest-path resolution.
    pub fn build(notes: &BTreeMap<String, ParsedNote>) -> Self {
        let mut graph = Self::default();

        for (path, note) in notes {
            graph.titles.insert(path.clone(), note.title.clone());
            graph.outgoing.insert(path.clone(), Vec::new());
            graph.incoming.insert(path.clone(), Vec::new());

            let lower_path = path.to_ascii_lowercase();
            let lower_no_ext = lower_path
                .strip_suffix(".md")
                .unwrap_or(&lower_path)
                .to_string();
            graph.exact_lookup.insert(lower_path, path.clone());
            graph.exact_lookup.insert(lower_no_ext, path.clone());

            let lower_stem = note.stem.to_ascii_lowercase();
            graph
                .stem_lookup
                .entry(lower_stem)
                .or_default()
                .push(path.clone());

            for alias in &note.aliases {
                graph
                    .alias_lookup
                    .entry(alias.to_ascii_lowercase())
                    .or_insert_with(|| path.clone());
            }

            for tag in &note.tags {
                graph
                    .tags
                    .entry(tag.clone())
                    .or_default()
                    .push(path.clone());
            }
        }

        for (stem, paths) in &mut graph.stem_lookup {
            paths.sort_by_key(|p| (p.len(), p.clone()));
            if paths.len() > 1 {
                graph.duplicate_stems.push(DuplicateStem {
                    stem: stem.clone(),
                    paths: paths.clone(),
                });
            }
        }
        graph.duplicate_stems.sort_by(|a, b| a.stem.cmp(&b.stem));

        for (source_path, note) in notes {
            let source_dir = source_path.rsplit_once('/').map(|(d, _)| d);
            for link in &note.links {
                let resolved = graph.resolve_target(&link.target, source_dir);
                if let Some(target_path) = &resolved {
                    graph
                        .incoming
                        .entry(target_path.clone())
                        .or_default()
                        .push(Backlink {
                            source_path: source_path.clone(),
                            raw_target: link.target.clone(),
                            anchor: link.anchor.clone(),
                            line: link.line,
                            context: link.context.clone(),
                        });
                } else {
                    graph.broken.push(BrokenLink {
                        source_path: source_path.clone(),
                        target: link.target.clone(),
                        line: link.line,
                    });
                }

                graph
                    .outgoing
                    .entry(source_path.clone())
                    .or_default()
                    .push(ResolvedLink {
                        raw_target: link.target.clone(),
                        resolved_path: resolved,
                        anchor: link.anchor.clone(),
                        alias: link.alias.clone(),
                        is_embed: link.is_embed,
                        line: link.line,
                    });
            }
        }

        graph
    }

    /// Resolve an Obsidian wikilink or relative markdown target to a canonical vault note path.
    pub fn resolve_target(&self, raw_target: &str, source_dir: Option<&str>) -> Option<String> {
        let cleaned = raw_target
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_string();
        if cleaned.is_empty() {
            return None;
        }
        let lower = cleaned.to_ascii_lowercase();

        // 1. Relative to the source note's directory (for `./foo.md` or `sub/foo.md`).
        if let Some(dir) = source_dir {
            let rel_candidate = format!("{dir}/{lower}");
            if let Some(found) = self.exact_lookup.get(&rel_candidate) {
                return Some(found.clone());
            }
        }

        // 2. Exact vault-relative path (with or without `.md`).
        if let Some(found) = self.exact_lookup.get(&lower) {
            return Some(found.clone());
        }

        // 3. Obsidian shortest-path stem lookup.
        let stem_key = lower.strip_suffix(".md").unwrap_or(&lower);
        if let Some(candidates) = self.stem_lookup.get(stem_key)
            && let Some(best) = candidates.first()
        {
            return Some(best.clone());
        }

        // 4. Suffix match for partial folder paths (e.g., `guides/rust` matching `01/guides/rust.md`).
        let suffix_md = if lower.ends_with(".md") {
            format!("/{lower}")
        } else {
            format!("/{lower}.md")
        };
        let mut suffix_matches: Vec<&String> = self
            .titles
            .keys()
            .filter(|p| p.to_ascii_lowercase().ends_with(&suffix_md))
            .collect();
        suffix_matches.sort_by_key(|p| (p.len(), (*p).clone()));
        if let Some(best) = suffix_matches.first() {
            return Some((*best).clone());
        }

        // 5. Frontmatter alias match.
        self.alias_lookup.get(&lower).cloned()
    }

    /// Outgoing links from a note.
    pub fn outgoing(&self, path: &str) -> Vec<ResolvedLink> {
        self.outgoing.get(path).cloned().unwrap_or_default()
    }

    /// Incoming backlinks targeting a note.
    pub fn backlinks(&self, path: &str) -> Vec<Backlink> {
        self.incoming.get(path).cloned().unwrap_or_default()
    }

    /// Explore the undirected N-hop neighborhood around a note via breadth-first search.
    pub fn neighbors(&self, note_path: &str, max_depth: usize) -> GraphNeighborhood {
        let clamped_depth = max_depth.clamp(1, 4);
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<(String, usize)> = VecDeque::new();
        let mut connected: Vec<NeighborNode> = Vec::new();

        visited.insert(note_path.to_string());
        queue.push_back((note_path.to_string(), 0));

        while let Some((current, depth)) = queue.pop_front() {
            if depth >= clamped_depth {
                continue;
            }
            let mut adjacent: BTreeSet<String> = BTreeSet::new();
            if let Some(links) = self.outgoing.get(&current) {
                for l in links {
                    if let Some(dest) = &l.resolved_path {
                        adjacent.insert(dest.clone());
                    }
                }
            }
            if let Some(backs) = self.incoming.get(&current) {
                for b in backs {
                    adjacent.insert(b.source_path.clone());
                }
            }

            for next in adjacent {
                if visited.insert(next.clone()) {
                    let in_deg = self.incoming.get(&next).map_or(0, Vec::len);
                    let out_deg = self.outgoing.get(&next).map_or(0, |v| {
                        v.iter().filter(|l| l.resolved_path.is_some()).count()
                    });
                    let title = self
                        .titles
                        .get(&next)
                        .cloned()
                        .unwrap_or_else(|| next.clone());
                    connected.push(NeighborNode {
                        path: next.clone(),
                        title,
                        depth: depth + 1,
                        in_degree: in_deg,
                        out_degree: out_deg,
                    });
                    queue.push_back((next, depth + 1));
                }
            }
        }

        connected.sort_by(|a, b| {
            a.depth
                .cmp(&b.depth)
                .then_with(|| {
                    (b.in_degree + b.out_degree).cmp(&(a.in_degree + a.out_degree))
                })
                .then_with(|| a.path.cmp(&b.path))
        });

        GraphNeighborhood {
            note_path: note_path.to_string(),
            outgoing: self.outgoing(note_path),
            backlinks: self.backlinks(note_path),
            connected_nodes: connected,
        }
    }

    /// Produce a full graph health report: broken links, orphans, duplicate stems, and top hubs.
    pub fn audit(&self) -> GraphAudit {
        let total_notes = self.titles.len();
        let total_links: usize = self.outgoing.values().map(Vec::len).sum();
        let resolved_links = total_links.saturating_sub(self.broken.len());

        let mut orphan_notes: Vec<String> = Vec::new();
        let mut hubs: Vec<HubNote> = Vec::new();

        for (path, title) in &self.titles {
            let in_degree = self.incoming.get(path).map_or(0, Vec::len);
            let out_degree = self.outgoing.get(path).map_or(0, |v| {
                v.iter().filter(|l| l.resolved_path.is_some()).count()
            });
            let total_degree = in_degree + out_degree;
            if total_degree == 0 {
                orphan_notes.push(path.clone());
            } else {
                hubs.push(HubNote {
                    path: path.clone(),
                    title: title.clone(),
                    in_degree,
                    out_degree,
                    total_degree,
                });
            }
        }

        hubs.sort_by(|a, b| {
            b.total_degree
                .cmp(&a.total_degree)
                .then_with(|| b.in_degree.cmp(&a.in_degree))
                .then_with(|| a.path.cmp(&b.path))
        });
        hubs.truncate(10);

        GraphAudit {
            total_notes,
            total_links,
            resolved_links,
            broken_links: self.broken.clone(),
            orphan_notes,
            duplicate_stems: self.duplicate_stems.clone(),
            top_hubs: hubs,
        }
    }

    /// List all tags across the vault sorted by frequency descending.
    pub fn tag_counts(&self) -> Vec<TagCount> {
        let mut counts: Vec<TagCount> = self
            .tags
            .iter()
            .map(|(tag, notes)| TagCount {
                tag: tag.clone(),
                count: notes.len(),
            })
            .collect();
        counts.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.tag.cmp(&b.tag)));
        counts
    }

    /// Return all note paths carrying `tag` or a nested child tag (`tag/...`).
    pub fn notes_for_tag(&self, query_tag: &str) -> Vec<String> {
        let needle = query_tag.trim().trim_start_matches('#').to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let prefix = format!("{needle}/");
        let mut matched: BTreeSet<String> = BTreeSet::new();
        for (tag, paths) in &self.tags {
            if tag == &needle || tag.starts_with(&prefix) {
                for p in paths {
                    matched.insert(p.clone());
                }
            }
        }
        matched.into_iter().collect()
    }

    pub fn broken_link_count(&self) -> usize {
        self.broken.len()
    }

    pub fn total_link_count(&self) -> usize {
        self.outgoing.values().map(Vec::len).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse_note;

    #[test]
    fn resolves_shortest_path_aliases_and_detects_orphans_and_broken_links() {
        let mut notes = BTreeMap::new();
        notes.insert(
            "00_Home.md".into(),
            parse_note(
                "00_Home.md",
                "# Home\nLink to [[Architecture]] and [[ADR-01]] and [[Missing Note]].",
            ),
        );
        notes.insert(
            "02_Eng/Architecture.md".into(),
            parse_note(
                "02_Eng/Architecture.md",
                "---\naliases: [ADR-01]\n---\n# Architecture\nBack to [[00_Home]].",
            ),
        );
        notes.insert(
            "99_Orphan.md".into(),
            parse_note("99_Orphan.md", "# Lonely Note\nNo links here."),
        );

        let graph = VaultGraph::build(&notes);
        let audit = graph.audit();
        assert_eq!(audit.total_notes, 3);
        assert_eq!(audit.broken_links.len(), 1);
        assert_eq!(audit.broken_links[0].target, "Missing Note");
        assert_eq!(audit.orphan_notes, vec!["99_Orphan.md"]);

        let backlinks = graph.backlinks("02_Eng/Architecture.md");
        assert_eq!(backlinks.len(), 2);

        let hood = graph.neighbors("00_Home.md", 2);
        assert_eq!(hood.connected_nodes.len(), 1);
        assert_eq!(hood.connected_nodes[0].path, "02_Eng/Architecture.md");
    }
}
