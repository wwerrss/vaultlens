use std::path::{Component, Path, PathBuf};

use crate::error::{Result, VaultError};

const RESTRICTED_DIRS: &[&str] = &[".git", ".obsidian", ".trash"];

/// Normalize a user-supplied relative note path into POSIX-style forward slashes,
/// rejecting path traversal attempts, absolute paths, and restricted internal directories.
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
        if segment == ".." {
            return Err(VaultError::PathTraversal(input.to_string()));
        }
        if RESTRICTED_DIRS.contains(&segment) {
            return Err(VaultError::PathTraversal(input.to_string()));
        }
        parts.push(segment);
    }

    if parts.is_empty() {
        return Err(VaultError::PathTraversal(input.to_string()));
    }

    Ok(parts.join("/"))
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
                if RESTRICTED_DIRS.contains(&s.as_str()) {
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
/// ancestor directory resolves within `canonical_root` (preventing symlink escapes).
pub fn resolve_write_path(canonical_root: &Path, rel: &str) -> Result<PathBuf> {
    let normalized = ensure_markdown_path(rel)?;
    let candidate = canonical_root.join(&normalized);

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

/// Check whether a directory entry name should be skipped during vault traversal.
pub fn is_restricted_dir_name(name: &str) -> bool {
    RESTRICTED_DIRS.contains(&name)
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
    fn rejects_traversal_and_restricted_paths() {
        assert!(normalize_rel_path("../secret.md").is_err());
        assert!(normalize_rel_path("notes/../../etc/passwd").is_err());
        assert!(normalize_rel_path("/etc/passwd").is_err());
        assert!(normalize_rel_path("C:/Windows/win.ini").is_err());
        assert!(normalize_rel_path(".obsidian/app.json").is_err());
        assert!(normalize_rel_path(".git/config").is_err());
    }
}
