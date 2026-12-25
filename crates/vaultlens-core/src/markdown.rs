use std::collections::{BTreeMap, BTreeSet};

use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

/// A Markdown heading extracted from a vault note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heading {
    pub level: u8,
    pub text: String,
    pub slug: String,
    /// 1-based line number in the full note file.
    pub line: usize,
}

/// A parsed Obsidian `[[wikilink]]`, `![[embed]]`, or local Markdown link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiLink {
    /// Raw link target without heading anchor or alias (e.g., `Architecture`).
    pub target: String,
    /// Optional heading anchor (e.g., `Decisions` from `[[Architecture#Decisions]]`).
    pub anchor: Option<String>,
    /// Optional display alias (e.g., `Arch` from `[[Architecture|Arch]]`).
    pub alias: Option<String>,
    /// True when written as an embed (`![[Note]]`).
    pub is_embed: bool,
    /// 1-based line number where the link appears.
    pub line: usize,
    /// Trimmed surrounding line snippet for backlink context.
    pub context: String,
}

/// Complete parsed representation of a Markdown/Obsidian note.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedNote {
    /// Normalized POSIX relative path inside the vault (e.g., `02_Engineering/Architecture.md`).
    pub path: String,
    /// File stem without `.md` extension.
    pub stem: String,
    /// Derived note title (frontmatter `title`, first H1 heading, or file stem).
    pub title: String,
    /// Parsed YAML frontmatter fields as JSON values.
    pub frontmatter: BTreeMap<String, JsonValue>,
    /// Frontmatter aliases (for Obsidian link resolution).
    pub aliases: Vec<String>,
    /// Deduplicated normalized tags from both frontmatter and inline `#tags` (without leading `#`).
    pub tags: Vec<String>,
    /// Ordered heading outline (`H1`–`H6`).
    pub headings: Vec<Heading>,
    /// All outgoing wikilinks and local `.md` links (excluding links inside code blocks).
    pub links: Vec<WikiLink>,
    /// Plain-text searchable body stripped of Markdown formatting.
    pub plain_text: String,
    /// Total word count of the plain text.
    pub word_count: usize,
    /// Raw byte length of the note file.
    pub size_bytes: usize,
}

/// Split YAML frontmatter (delimited by leading `---`) from the Markdown body.
/// Returns `(Option<raw_yaml>, body_slice, body_start_line_1_based)`.
pub fn split_frontmatter(raw: &str) -> (Option<&str>, &str, usize) {
    let bytes = raw.as_bytes();
    let first_line_end = match bytes.iter().position(|&b| b == b'\n') {
        Some(pos) => pos,
        None => return (None, raw, 1),
    };

    let first_line = raw[..first_line_end].trim_end_matches('\r');
    if first_line != "---" {
        return (None, raw, 1);
    }

    let mut offset = first_line_end + 1;
    let mut line_num = 2usize;

    while offset <= raw.len() {
        let rest = &raw[offset..];
        let (line_len, has_nl) = match rest.as_bytes().iter().position(|&b| b == b'\n') {
            Some(pos) => (pos, true),
            None => (rest.len(), false),
        };
        let line = rest[..line_len].trim_end_matches('\r');
        if line == "---" || line == "..." {
            let yaml_slice = &raw[first_line_end + 1..offset];
            let body_start = if has_nl {
                offset + line_len + 1
            } else {
                offset + line_len
            };
            return (Some(yaml_slice), &raw[body_start..], line_num + 1);
        }
        if !has_nl {
            break;
        }
        offset += line_len + 1;
        line_num += 1;
    }

    (None, raw, 1)
}

/// Parse a raw Markdown/Obsidian note into structured metadata, outline, links, and plain text.
pub fn parse_note(rel_path: &str, raw: &str) -> ParsedNote {
    let stem = rel_path
        .rsplit('/')
        .next()
        .unwrap_or(rel_path)
        .strip_suffix(".md")
        .or_else(|| {
            rel_path
                .rsplit('/')
                .next()
                .unwrap_or(rel_path)
                .strip_suffix(".MD")
        })
        .unwrap_or(rel_path)
        .to_string();

    let (raw_yaml, body, body_start_line) = split_frontmatter(raw);
    let frontmatter = parse_frontmatter_map(raw_yaml);

    let mut tag_set: BTreeSet<String> = BTreeSet::new();
    let mut aliases: Vec<String> = Vec::new();

    if let Some(val) = frontmatter.get("tags").or_else(|| frontmatter.get("tag")) {
        for tag in extract_string_list(val) {
            if let Some(clean) = normalize_tag(&tag) {
                tag_set.insert(clean);
            }
        }
    }

    if let Some(val) = frontmatter
        .get("aliases")
        .or_else(|| frontmatter.get("alias"))
    {
        for alias in extract_string_list(val) {
            let trimmed = alias.trim();
            if !trimmed.is_empty() {
                aliases.push(trimmed.to_string());
            }
        }
    }

    let mut headings: Vec<Heading> = Vec::new();
    let mut links: Vec<WikiLink> = Vec::new();
    scan_body_lines(
        body,
        body_start_line,
        &mut headings,
        &mut links,
        &mut tag_set,
    );

    let title = frontmatter
        .get("title")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            headings
                .iter()
                .find(|h| h.level == 1)
                .map(|h| h.text.clone())
        })
        .unwrap_or_else(|| stem.clone());

    let plain_text = extract_plain_text(body);
    let word_count = plain_text.split_whitespace().count();

    ParsedNote {
        path: rel_path.to_string(),
        stem,
        title,
        frontmatter,
        aliases,
        tags: tag_set.into_iter().collect(),
        headings,
        links,
        plain_text,
        word_count,
        size_bytes: raw.len(),
    }
}

fn parse_frontmatter_map(raw_yaml: Option<&str>) -> BTreeMap<String, JsonValue> {
    let Some(yaml_text) = raw_yaml else {
        return BTreeMap::new();
    };
    if yaml_text.trim().is_empty() {
        return BTreeMap::new();
    }

    match yaml_serde::from_str::<JsonValue>(yaml_text) {
        Ok(JsonValue::Object(map)) => map.into_iter().collect(),
        _ => BTreeMap::new(),
    }
}

fn extract_string_list(val: &JsonValue) -> Vec<String> {
    match val {
        JsonValue::String(s) => s
            .split([',', ' '])
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        JsonValue::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                JsonValue::String(s) => Some(s.trim().to_string()),
                JsonValue::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// Normalize a tag by removing leading `#` and lowercasing.
pub fn normalize_tag(raw: &str) -> Option<String> {
    let stripped = raw.trim().trim_start_matches('#').trim();
    if stripped.is_empty() {
        return None;
    }
    if !stripped
        .chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_')
    {
        return None;
    }
    if stripped
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/'))
    {
        Some(stripped.to_lowercase())
    } else {
        None
    }
}

/// Produce a URL/Obsidian-friendly slug from heading text.
pub fn slugify(text: &str) -> String {
    let mut slug = String::with_capacity(text.len());
    let mut prev_dash = false;
    for ch in text.trim().chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                slug.push(lower);
            }
            prev_dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    slug.trim_end_matches('-').to_string()
}

fn scan_body_lines(
    body: &str,
    start_line: usize,
    headings: &mut Vec<Heading>,
    links: &mut Vec<WikiLink>,
    tags: &mut BTreeSet<String>,
) {
    let mut in_fence: Option<(char, usize)> = None;

    for (idx, raw_line) in body.lines().enumerate() {
        let line_no = start_line + idx;
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim_start();

        if let Some((fence_ch, fence_len)) = in_fence {
            if is_closing_fence(trimmed, fence_ch, fence_len) {
                in_fence = None;
            }
            continue;
        }

        if let Some(fence) = detect_opening_fence(trimmed) {
            in_fence = Some(fence);
            continue;
        }

        if let Some((level, text)) = parse_atx_heading(trimmed) {
            headings.push(Heading {
                level,
                slug: slugify(&text),
                text,
                line: line_no,
            });
        }

        let cleaned = strip_inline_code_spans(line);
        let context = trim_context(line, 160);
        extract_wikilinks_from_line(&cleaned, line_no, &context, links);
        extract_md_links_from_line(&cleaned, line_no, &context, links);
        extract_inline_tags_from_line(&cleaned, tags);
    }
}

pub(crate) fn detect_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

pub(crate) fn is_closing_fence(trimmed: &str, fence_ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_ch).count();
    count >= min_len && trimmed[count * fence_ch.len_utf8()..].trim().is_empty()
}

pub(crate) fn parse_atx_heading(trimmed: &str) -> Option<(u8, String)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    if text.is_empty() {
        return None;
    }
    Some((hashes as u8, text.to_string()))
}

fn strip_inline_code_spans(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    for ch in line.chars() {
        if ch == '`' {
            in_code = !in_code;
            out.push(' ');
        } else if in_code {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn trim_context(line: &str, max_chars: usize) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn extract_wikilinks_from_line(
    line: &str,
    line_no: usize,
    context: &str,
    out: &mut Vec<WikiLink>,
) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'[' && bytes[i + 1] == b'[' {
            let is_embed = i > 0 && bytes[i - 1] == b'!';
            let content_start = i + 2;
            if let Some(rel_end) = line[content_start..].find("]]") {
                let inner = line[content_start..content_start + rel_end].trim();
                if let Some(link) = parse_wikilink_inner(inner, is_embed, line_no, context) {
                    out.push(link);
                }
                i = content_start + rel_end + 2;
                continue;
            }
        }
        i += 1;
    }
}

fn parse_wikilink_inner(
    inner: &str,
    is_embed: bool,
    line: usize,
    context: &str,
) -> Option<WikiLink> {
    if inner.is_empty() {
        return None;
    }
    let (target_part, alias) = match inner.split_once('|') {
        Some((left, right)) => {
            let a = right.trim();
            (
                left.trim(),
                if a.is_empty() {
                    None
                } else {
                    Some(a.to_string())
                },
            )
        }
        None => (inner.trim(), None),
    };

    let (raw_target, anchor) = match target_part.split_once('#') {
        Some((t, a)) => {
            let anc = a.trim();
            (
                t.trim(),
                if anc.is_empty() {
                    None
                } else {
                    Some(anc.to_string())
                },
            )
        }
        None => (target_part.trim(), None),
    };

    if raw_target.is_empty() {
        return None;
    }

    Some(WikiLink {
        target: raw_target.to_string(),
        anchor,
        alias,
        is_embed,
        line,
        context: context.to_string(),
    })
}

fn extract_md_links_from_line(line: &str, line_no: usize, context: &str, out: &mut Vec<WikiLink>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                i += 2;
                continue;
            }
            if let Some(close_bracket) = line[i + 1..].find(']') {
                let label = line[i + 1..i + 1 + close_bracket].trim();
                let after_bracket = i + 1 + close_bracket + 1;
                if after_bracket < bytes.len()
                    && bytes[after_bracket] == b'('
                    && let Some(close_paren) = line[after_bracket + 1..].find(')')
                {
                    let dest = line[after_bracket + 1..after_bracket + 1 + close_paren].trim();
                    if is_local_markdown_dest(dest) {
                        let (raw_target, anchor) = match dest.split_once('#') {
                            Some((t, a)) => (t.trim(), Some(a.trim().to_string())),
                            None => (dest, None),
                        };
                        if !raw_target.is_empty() {
                            out.push(WikiLink {
                                target: raw_target.to_string(),
                                anchor: anchor.filter(|a| !a.is_empty()),
                                alias: if label.is_empty() {
                                    None
                                } else {
                                    Some(label.to_string())
                                },
                                is_embed: i > 0 && bytes[i - 1] == b'!',
                                line: line_no,
                                context: context.to_string(),
                            });
                        }
                    }
                    i = after_bracket + 1 + close_paren + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn is_local_markdown_dest(dest: &str) -> bool {
    let lower = dest.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with('#')
    {
        return false;
    }
    let path_only = lower.split('#').next().unwrap_or("");
    path_only.ends_with(".md")
}

fn extract_inline_tags_from_line(line: &str, tags: &mut BTreeSet<String>) {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (_, ch) = chars[i];
        if ch == '#' {
            let preceded_ok = i == 0 || {
                let prev = chars[i - 1].1;
                prev.is_whitespace() || matches!(prev, '(' | '[' | ',' | ';' | ':')
            };
            if preceded_ok && i + 1 < chars.len() {
                let start = chars[i + 1].0;
                let mut end_idx = i + 1;
                while end_idx < chars.len() {
                    let c = chars[end_idx].1;
                    if c.is_alphanumeric() || matches!(c, '_' | '-' | '/') {
                        end_idx += 1;
                    } else {
                        break;
                    }
                }
                let end = if end_idx < chars.len() {
                    chars[end_idx].0
                } else {
                    line.len()
                };
                if end > start
                    && let Some(clean) = normalize_tag(&line[start..end])
                {
                    tags.insert(clean);
                }
                i = end_idx;
                continue;
            }
        }
        i += 1;
    }
}

fn extract_plain_text(body: &str) -> String {
    let parser = Parser::new(body);
    let mut out = String::with_capacity(body.len());
    let mut in_code_block = false;

    for event in parser {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code_block = true,
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
                out.push('\n');
            }
            Event::Text(text) | Event::Code(text) => {
                out.push_str(&text);
                if !in_code_block {
                    out.push(' ');
                }
            }
            Event::SoftBreak | Event::HardBreak | Event::End(TagEnd::Paragraph) => {
                out.push('\n');
            }
            Event::End(TagEnd::Heading(_)) => out.push('\n'),
            _ => {}
        }
    }

    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_wikilinks_tags_and_ignores_code() {
        let raw = "\
---
title: Architecture Decision Record
tags:
  - rust/async
  - MCP
aliases:
  - ADR-01
---

# Architecture Decision Record

See [[Storage Engine#WAL|WAL Design]] and ![[Diagram]] plus [Guide](docs/guide.md).
Also tagged #obsidian-vault and #rust/mcp.

```rust
// #not-a-tag and [[NotALink]]
let arr = vec![[1, 2]];
```

Inline `#also-not-a-tag` and `[[InlineCodeLink]]`.

## Decisions

We chose Tantivy + RRF.
";

        let note = parse_note("engineering/adr-01.md", raw);
        assert_eq!(note.title, "Architecture Decision Record");
        assert_eq!(note.aliases, vec!["ADR-01"]);
        assert_eq!(
            note.tags,
            vec!["mcp", "obsidian-vault", "rust/async", "rust/mcp"]
        );
        assert_eq!(note.headings.len(), 2);
        assert_eq!(note.headings[0].text, "Architecture Decision Record");
        assert_eq!(note.headings[1].text, "Decisions");

        assert_eq!(note.links.len(), 3);
        assert_eq!(note.links[0].target, "Storage Engine");
        assert_eq!(note.links[0].anchor.as_deref(), Some("WAL"));
        assert_eq!(note.links[0].alias.as_deref(), Some("WAL Design"));
        assert!(!note.links[0].is_embed);
        assert!(note.links[1].is_embed);
        assert_eq!(note.links[1].target, "Diagram");
        assert_eq!(note.links[2].target, "docs/guide.md");
    }

    #[test]
    fn handles_crlf_frontmatter() {
        let raw = "---\r\ntitle: Windows Note\r\ntags: [win, test]\r\n---\r\n\r\nHello #crlf\r\n";
        let note = parse_note("win.md", raw);
        assert_eq!(note.title, "Windows Note");
        assert_eq!(note.tags, vec!["crlf", "test", "win"]);
    }
}
