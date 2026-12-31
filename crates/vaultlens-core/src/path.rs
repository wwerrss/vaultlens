use std::path::{Component, Path, PathBuf};

use crate::error::{Result, VaultError};

const RESTRICTED_DIRS: &[&str] = &[".git", ".obsidian", ".trash"];
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Normalize a user-supplied relative note path into POSIX-style forward slashes,
/// rejecting path traversal attempts, absolute paths, Windows reserved device names,
/// and restricted internal directories (case-insensitively).
pub fn normalize_rel_path(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(VaultError::PathTraversal(input.to_string()));
    }

    let unified = trimmed.replace('\\', "/");
    if unified.starts_with('/') || unified.contains(':') {
        return Err(VaultError::PathTraversal(input.to_string()));
    }

    let mut parts: Vec<&str> = Vec::new();
    for segment in unified.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || is_restricted_dir_name(segment) {
            return Err(VaultError::PathTraversal(input.to_string()));
        }
        if segment.ends_with('.') || segment.ends_with(' ') || is_windows_reserved_name(segment) {
            return Err(VaultError::PathTraversal(input.to_string()));
        }
        parts.push(segment);
    }

    if parts.is_empty() {
        return Err(VaultError::PathTraversal(input.to_string()));
    }

    Ok(parts.join("/"))
}

/// Percent-decode a single URI path component/string (e.g., `vault:///My%20Note.md`).
/// Rejects malformed percent escapes and encoded null bytes (`%00`).
/// Callers must still pass the decoded result through [`normalize_rel_path`] to block
/// encoded traversal sequences such as `%2e%2e%2f`.
pub fn decode_uri_path(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(VaultError::PathTraversal(input.to_string()));
            }
            let hi = hex_val(bytes[i + 1])
                .ok_or_else(|| VaultError::PathTraversal(input.to_string()))?;
            let lo = hex_val(bytes[i + 2])
                .ok_or_else(|| VaultError::PathTraversal(input.to_string()))?;
            let decoded = (hi << 4) | lo;
            if decoded == 0 {
                return Err(VaultError::PathTraversal(input.to_string()));
            }
            out.push(decoded);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return Err(VaultError::PathTraversal(input.to_string()));
            }
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8(out).map_err(|_| VaultError::PathTraversal(input.to_string()))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Normalize a relative note path and append `.md` if missing.
pub fn ensure_markdown_path(input: &str) -> Result<String> {
    let normalized = normalize_rel_path(input)?;
    if normalized.to_ascii_lowercase().ends_with(".md") {
        Ok(normalized)
    } else {
        Ok(format!("{normalized}.md"))
    }
}

/// Convert an absolute disk path inside `canonical_root` into a normalized POSIX relative string.
pub fn relative_from_root(canonical_root: &Path, full_path: &Path) -> Result<String> {
    let rel = full_path
        .strip_prefix(canonical_root)
        .map_err(|_| VaultError::PathTraversal(full_path.display().to_string()))?;

    let mut parts: Vec<String> = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(os) => {
                let s = os.to_string_lossy().into_owned();
                if is_restricted_dir_name(&s) {
                    return Err(VaultError::PathTraversal(full_path.display().to_string()));
                }
                parts.push(s);
            }
            _ => return Err(VaultError::PathTraversal(full_path.display().to_string())),
        }
    }

    if parts.is_empty() {
        return Err(VaultError::PathTraversal(full_path.display().to_string()));
    }

    Ok(parts.join("/"))
}

/// Resolve an existing note path on disk and verify canonical containment inside `canonical_root`.
pub fn resolve_existing_path(canonical_root: &Path, rel: &str) -> Result<PathBuf> {
    let normalized = normalize_rel_path(rel)?;
    let candidate = canonical_root.join(&normalized);
    if !candidate.exists() {
        return Err(VaultError::NoteNotFound(normalized));
    }
    let canon = candidate.canonicalize()?;
    if !canon.starts_with(canonical_root) {
        return Err(VaultError::PathTraversal(normalized));
    }
    Ok(canon)
}

/// Resolve a target write path inside `canonical_root`, verifying that the deepest existing
/// ancestor directory resolves within `canonical_root` and refusing symlink targets.
pub fn resolve_write_path(canonical_root: &Path, rel: &str) -> Result<PathBuf> {
    let normalized = ensure_markdown_path(rel)?;
    let candidate = canonical_root.join(&normalized);

    if let Ok(meta) = std::fs::symlink_metadata(&candidate)
        && meta.file_type().is_symlink()
    {
        return Err(VaultError::PathTraversal(normalized));
    }

    let mut ancestor = candidate.as_path();
    while !ancestor.exists() {
        ancestor = ancestor
            .parent()
            .ok_or_else(|| VaultError::PathTraversal(normalized.clone()))?;
    }

    let canon_ancestor = ancestor.canonicalize()?;
    if !canon_ancestor.starts_with(canonical_root) {
        return Err(VaultError::PathTraversal(normalized));
    }

    let suffix = candidate
        .strip_prefix(ancestor)
        .map_err(|_| VaultError::PathTraversal(normalized.clone()))?;

    if suffix.as_os_str().is_empty() {
        Ok(canon_ancestor)
    } else {
        Ok(canon_ancestor.join(suffix))
    }
}

/// Check whether a directory entry name should be skipped during vault traversal
/// (case-insensitive to match Windows and macOS filesystems).
pub fn is_restricted_dir_name(name: &str) -> bool {
    RESTRICTED_DIRS
        .iter()
        .any(|restricted| name.eq_ignore_ascii_case(restricted))
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_clean_paths() {
        assert_eq!(
            normalize_rel_path("notes\\rust.md").unwrap(),
            "notes/rust.md"
        );
        assert_eq!(
            ensure_markdown_path("./guides/mcp").unwrap(),
            "guides/mcp.md"
        );
    }

    #[test]
    fn rejects_traversal_restricted_and_reserved_paths() {
        for bad in [
            "../secret.md",
            "notes/../../etc/passwd",
            "/etc/passwd",
            "C:/Windows/win.ini",
            ".obsidian/app.json",
            ".OBSIDIAN/app.json",
            ".git/config",
            ".GIT/HEAD",
            ".Trash/deleted.md",
            "notes/CON.md",
            "notes/nul",
            "notes/trail.",
            "notes/space ",
            "notes/bad\0name.md",
        ] {
            assert!(
                normalize_rel_path(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn decodes_uri_paths_safely() {
        assert_eq!(
            decode_uri_path("01_Engineering/My%20Note.md").unwrap(),
            "01_Engineering/My Note.md"
        );
        assert!(decode_uri_path("bad%2").is_err());
        assert!(decode_uri_path("bad%ZZ").is_err());
        assert!(decode_uri_path("null%00byte.md").is_err());

        let decoded = decode_uri_path("%2e%2e%2fsecret.md").unwrap();
        assert!(normalize_rel_path(&decoded).is_err());
    }
}