use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::error::{Result, VaultError};
use crate::markdown::{
    detect_opening_fence, is_closing_fence, parse_atx_heading, split_frontmatter,
};

/// Target operation for surgical Markdown note patching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchOperation {
    /// Replace the body under the target heading (preserving the heading line itself).
    ReplaceSection,
    /// Append content to the end of the target heading section.
    AppendToSection,
    /// Insert content immediately below the target heading line.
    PrependToSection,
    /// Append content to the end of the entire note (no heading required).
    AppendToNote,
}

/// Atomically write UTF-8 text to disk by writing to a sibling temporary file, syncing,
/// and renaming into place.
pub fn atomic_write(target: &Path, content: &str) -> Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| VaultError::PathTraversal(target.display().to_string()))?;
    fs::create_dir_all(parent)?;

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    let (tmp_path, mut file) = {
        let mut attempt = 0u32;
        loop {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp_name = format!(".vaultlens-tmp-{}-{nanos}-{seq}", std::process::id());
            let candidate = parent.join(tmp_name);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(f) => break (candidate, f),
                Err(e) if e.kind() == ErrorKind::AlreadyExists && attempt < 16 => {
                    attempt += 1;
                }
                Err(e) => return Err(e.into()),
            }
        }
    };

    let write_res = (|| -> Result<()> {
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

/// Extract a single Markdown heading section (including its heading line) without reading
/// unrelated parts of a large note.
pub fn extract_heading_section(raw: &str, heading_query: &str) -> Result<String> {
    let (_, body, _) = split_frontmatter(raw);
    let body_offset = raw.len() - body.len();
    let span = find_heading_section_span(body, heading_query)
        .ok_or_else(|| VaultError::HeadingNotFound(heading_query.to_string()))?;
    Ok(
        raw[body_offset + span.heading_start..body_offset + span.section_end]
            .trim_end()
            .to_string(),
    )
}

/// Surgically patch a Markdown note under a specific heading or at EOF while preserving
/// frontmatter and all other sections untouched.
pub fn patch_note_content(
    raw: &str,
    heading: Option<&str>,
    op: PatchOperation,
    insertion: &str,
) -> Result<String> {
    let payload = insertion.trim();
    if op == PatchOperation::AppendToNote {
        let mut out = raw.trim_end().to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(payload);
        out.push('\n');
        return Ok(out);
    }

    let target_heading = heading
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            VaultError::HeadingNotFound("heading is required for section patch".into())
        })?;

    let (_, body, _) = split_frontmatter(raw);
    let body_offset = raw.len() - body.len();
    let span = find_heading_section_span(body, target_heading)
        .ok_or_else(|| VaultError::HeadingNotFound(target_heading.to_string()))?;

    let heading_end = body_offset + span.heading_line_end;
    let section_end = body_offset + span.section_end;

    let before_body = &raw[..heading_end];
    let existing_section_body = raw[heading_end..section_end].trim();
    let after_section = &raw[section_end..];

    let new_body = match op {
        PatchOperation::ReplaceSection => payload.to_string(),
        PatchOperation::AppendToSection => {
            if existing_section_body.is_empty() {
                payload.to_string()
            } else {
                format!("{existing_section_body}\n\n{payload}")
            }
        }
        PatchOperation::PrependToSection => {
            if existing_section_body.is_empty() {
                payload.to_string()
            } else {
                format!("{payload}\n\n{existing_section_body}")
            }
        }
        PatchOperation::AppendToNote => unreachable!(),
    };

    let mut result = String::with_capacity(raw.len() + payload.len() + 16);
    result.push_str(before_body.trim_end_matches(['\r', '\n']));
    result.push_str("\n\n");
    result.push_str(&new_body);
    if after_section.trim().is_empty() {
        result.push('\n');
    } else {
        result.push_str("\n\n");
        result.push_str(after_section.trim_start_matches(['\r', '\n']));
    }
    Ok(result)
}

/// Surgically set/merge or remove YAML frontmatter keys while preserving the Markdown body
/// byte-for-byte.
pub fn update_frontmatter_content(
    raw: &str,
    set: &BTreeMap<String, JsonValue>,
    remove: &[String],
) -> Result<String> {
    let (raw_yaml, body, _) = split_frontmatter(raw);

    let mut map: BTreeMap<String, JsonValue> = match raw_yaml {
        Some(yaml_text) if !yaml_text.trim().is_empty() => {
            let parsed: JsonValue = yaml_serde::from_str(yaml_text)
                .map_err(|e| VaultError::InvalidFrontmatter(e.to_string()))?;
            match parsed {
                JsonValue::Object(obj) => obj.into_iter().collect(),
                _ => {
                    return Err(VaultError::InvalidFrontmatter(
                        "frontmatter root must be a YAML mapping".into(),
                    ));
                }
            }
        }
        _ => BTreeMap::new(),
    };

    for key in remove {
        map.remove(key);
    }
    for (k, v) in set {
        map.insert(k.clone(), v.clone());
    }

    if map.is_empty() {
        return Ok(body.trim_start_matches(['\r', '\n']).to_string());
    }

    let serialized =
        yaml_serde::to_string(&map).map_err(|e| VaultError::InvalidFrontmatter(e.to_string()))?;
    let clean_yaml = serialized
        .strip_prefix("---\n")
        .unwrap_or(&serialized)
        .trim_end();

    let mut out = String::with_capacity(clean_yaml.len() + body.len() + 16);
    out.push_str("---\n");
    out.push_str(clean_yaml);
    out.push_str("\n---\n");
    if !body.is_empty() {
        out.push_str(body);
    }
    Ok(out)
}

struct SectionSpan {
    heading_start: usize,
    heading_line_end: usize,
    section_end: usize,
}

fn find_heading_section_span(body: &str, query: &str) -> Option<SectionSpan> {
    let needle = query
        .trim()
        .trim_start_matches('#')
        .trim()
        .to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }

    let mut in_fence: Option<(char, usize)> = None;
    let mut matched: Option<(usize, usize, u8)> = None;
    let mut offset = 0usize;

    while offset < body.len() {
        let rest = &body[offset..];
        let (line_len, has_nl) = match rest.as_bytes().iter().position(|&b| b == b'\n') {
            Some(pos) => (pos, true),
            None => (rest.len(), false),
        };
        let line_end = offset + line_len + usize::from(has_nl);
        let line = rest[..line_len].trim_end_matches('\r');
        let trimmed = line.trim_start();

        if let Some((fence_ch, fence_len)) = in_fence {
            if is_closing_fence(trimmed, fence_ch, fence_len) {
                in_fence = None;
            }
            offset = line_end;
            continue;
        }

        if let Some(fence) = detect_opening_fence(trimmed) {
            in_fence = Some(fence);
            offset = line_end;
            continue;
        }

        if let Some((level, text)) = parse_atx_heading(trimmed) {
            if let Some((h_start, h_end, h_level)) = matched {
                if level <= h_level {
                    return Some(SectionSpan {
                        heading_start: h_start,
                        heading_line_end: h_end,
                        section_end: offset,
                    });
                }
            } else if text.to_ascii_lowercase() == needle {
                matched = Some((offset, line_end, level));
            }
        }

        offset = line_end;
    }

    matched.map(|(h_start, h_end, _)| SectionSpan {
        heading_start: h_start,
        heading_line_end: h_end,
        section_end: body.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn patches_specific_heading_without_touching_neighbors() {
        let doc = "\
---
title: Roadmap
---

# Roadmap

## Q1

- Build parser

## Q2

- Ship release
";
        let updated = patch_note_content(
            doc,
            Some("Q1"),
            PatchOperation::AppendToSection,
            "- Add hybrid search",
        )
        .unwrap();

        assert!(updated.contains("- Build parser\n\n- Add hybrid search"));
        assert!(updated.contains("## Q2\n\n- Ship release"));
        assert!(updated.starts_with("---\ntitle: Roadmap\n---"));
    }

    #[test]
    fn updates_frontmatter_preserving_body() {
        let doc = "---\ntitle: Draft\nstatus: wip\n---\n\n# Draft\n\nBody stays intact.\n";
        let mut set = BTreeMap::new();
        set.insert("status".into(), json!("published"));
        set.insert("tags".into(), json!(["rust", "mcp"]));
        let updated = update_frontmatter_content(doc, &set, &[]).unwrap();

        assert!(updated.contains("status: published"));
        assert!(updated.contains("# Draft\n\nBody stays intact.\n"));
    }
}
