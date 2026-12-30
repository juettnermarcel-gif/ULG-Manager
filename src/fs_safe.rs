use std::path::{Component, Path, PathBuf};

#[derive(Debug)]
pub enum FsError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Io(String),
}

impl FsError {
    pub fn message(&self) -> &str {
        match self {
            FsError::BadRequest(m)
            | FsError::Forbidden(m)
            | FsError::NotFound(m)
            | FsError::Io(m) => m,
        }
    }
}

pub fn canonical_root(root: &Path) -> Result<PathBuf, FsError> {
    let canon = std::fs::canonicalize(root).map_err(|e| {
        FsError::NotFound(format!(
            "Server-Wurzelverzeichnis nicht erreichbar ({}): {}",
            root.display(),
            e
        ))
    })?;
    if !canon.is_dir() {
        return Err(FsError::BadRequest(
            "Server-Wurzelverzeichnis ist kein Ordner.".into(),
        ));
    }
    Ok(canon)
}

pub fn validate_single_name(name: &str) -> Result<&str, FsError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(FsError::BadRequest("Ungültiger Dateiname.".into()));
    }
    if trimmed.len() > 255 {
        return Err(FsError::BadRequest("Dateiname ist zu lang.".into()));
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(FsError::Forbidden(
            "Dateiname enthält unzulässige Zeichen.".into(),
        ));
    }
    Ok(trimmed)
}

/// Parses and validates a relative path string into safe single path segments.
pub fn parse_relative_segments(rel: &str) -> Result<Vec<String>, FsError> {
    if rel.contains('\0') || rel.contains('\\') {
        return Err(FsError::Forbidden("Ungültiger Pfad.".into()));
    }

    let trimmed = rel.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let mut segments = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() {
            continue;
        }
        if part == "." || part == ".." {
            return Err(FsError::Forbidden(
                "Path-Traversal ('..') ist nicht erlaubt.".into(),
            ));
        }
        if part.contains(':') || part.chars().any(|c| c.is_control()) {
            return Err(FsError::Forbidden("Unzulässige Zeichen im Pfad.".into()));
        }
        segments.push(part.to_string());
    }

    Ok(segments)
}

/// Validates a relative path coming from an archive entry (`.zip` / `.tar.gz`).
pub fn parse_archive_entry_segments(entry_path: &Path) -> Result<Vec<String>, FsError> {
    let mut segments = Vec::new();
    for comp in entry_path.components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(os) => {
                let s = os
                    .to_str()
                    .ok_or_else(|| FsError::Forbidden("Ungültiges UTF-8 im Archivpfad.".into()))?;
                validate_single_name(s)?;
                segments.push(s.to_string());
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(FsError::Forbidden(
                    "Archiv enthält unsicheren Pfad (Zip-Slip blockiert).".into(),
                ));
            }
        }
    }
    Ok(segments)
}

/// Resolves an existing file or directory strictly inside `root` after canonicalization.
pub fn resolve_existing(root: &Path, rel: &str) -> Result<(PathBuf, PathBuf, String), FsError> {
    let canon_root = canonical_root(root)?;
    let segments = parse_relative_segments(rel)?;

    let mut candidate = canon_root.clone();
    for seg in &segments {
        candidate.push(seg);
    }

    let canon_target = std::fs::canonicalize(&candidate).map_err(|_| {
        FsError::NotFound("Pfad existiert nicht.".into())
    })?;

    if !canon_target.starts_with(&canon_root) {
        return Err(FsError::Forbidden(
            "Zugriff außerhalb des Server-Verzeichnisses blockiert.".into(),
        ));
    }

    let clean_rel = segments.join("/");
    Ok((canon_root, canon_target, clean_rel))
}

/// Resolves a target path for creating/writing a file or folder whose parent must already exist
/// inside `root`. Refuses targeting the root directory itself or traversing out via symlinks.
pub fn resolve_target_in_existing_parent(
    root: &Path,
    parent_rel: &str,
    name: &str,
) -> Result<(PathBuf, PathBuf, String), FsError> {
    let valid_name = validate_single_name(name)?;
    let (canon_root, canon_parent, clean_parent) = resolve_existing(root, parent_rel)?;

    if !canon_parent.is_dir() {
        return Err(FsError::BadRequest(
            "Ziel-Elternpfad ist kein Ordner.".into(),
        ));
    }

    let target = canon_parent.join(valid_name);

    // If target already exists, refuse symlinks pointing outside root (or any symlink for write safety)
    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            return Err(FsError::Forbidden(
                "Schreiben über Symlinks ist nicht erlaubt.".into(),
            ));
        }
        let canon_existing = std::fs::canonicalize(&target)
            .map_err(|e| FsError::Io(format!("Pfadprüfung fehlgeschlagen: {}", e)))?;
        if !canon_existing.starts_with(&canon_root) {
            return Err(FsError::Forbidden(
                "Zugriff außerhalb des Server-Verzeichnisses blockiert.".into(),
            ));
        }
    }

    let clean_rel = if clean_parent.is_empty() {
        valid_name.to_string()
    } else {
        format!("{}/{}", clean_parent, valid_name)
    };

    Ok((canon_root, target, clean_rel))
}

/// Resolves a nested destination inside `base_dir` (which must already be canonical and inside `canon_root`).
/// Checks every existing path component to ensure no symlink can escape `canon_root`.
pub fn resolve_nested_inside(
    canon_root: &Path,
    canon_base: &Path,
    segments: &[String],
) -> Result<PathBuf, FsError> {
    if !canon_base.starts_with(canon_root) {
        return Err(FsError::Forbidden(
            "Zielverzeichnis liegt außerhalb des Server-Wurzelverzeichnisses.".into(),
        ));
    }

    let mut current = canon_base.to_path_buf();
    for seg in segments {
        validate_single_name(seg)?;
        current.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&current) {
            if meta.file_type().is_symlink() {
                return Err(FsError::Forbidden(
                    "Symlink im Zielpfad blockiert.".into(),
                ));
            }
            let canon_cur = std::fs::canonicalize(&current)
                .map_err(|e| FsError::Io(format!("Pfadprüfung fehlgeschlagen: {}", e)))?;
            if !canon_cur.starts_with(canon_root) {
                return Err(FsError::Forbidden(
                    "Pfad verlässt das Server-Verzeichnis.".into(),
                ));
            }
        }
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_rejects_traversal_patterns() {
        assert!(parse_relative_segments("../etc/passwd").is_err());
        assert!(parse_relative_segments("world/../../etc/passwd").is_err());
        assert!(parse_relative_segments("world\\..\\secret").is_err());
        assert!(parse_relative_segments("foo\0bar").is_err());
        assert!(parse_relative_segments("C:/Windows").is_err());
        assert_eq!(parse_relative_segments("").unwrap(), Vec::<String>::new());
        assert_eq!(parse_relative_segments("/").unwrap(), Vec::<String>::new());
        assert_eq!(
            parse_relative_segments("world/region").unwrap(),
            vec!["world", "region"]
        );
    }

    #[test]
    fn test_archive_zip_slip_blocked() {
        assert!(parse_archive_entry_segments(Path::new("../evil.sh")).is_err());
        assert!(parse_archive_entry_segments(Path::new("/etc/cron.d/evil")).is_err());
        assert!(parse_archive_entry_segments(Path::new("mods/../../evil")).is_err());
        assert_eq!(
            parse_archive_entry_segments(Path::new("mods/plugin.jar")).unwrap(),
            vec!["mods", "plugin.jar"]
        );
    }

    #[test]
    fn test_resolve_within_temp_root() {
        let base = std::env::temp_dir().join(format!("gs_gui_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join("sub/test.txt"), "hello").unwrap();

        let (root, target, rel) = resolve_existing(&base, "sub/test.txt").unwrap();
        assert!(target.starts_with(&root));
        assert_eq!(rel, "sub/test.txt");

        assert!(resolve_existing(&base, "../").is_err());
        assert!(resolve_target_in_existing_parent(&base, "sub", "../escape").is_err());

        let (_, new_file, new_rel) =
            resolve_target_in_existing_parent(&base, "sub", "config.ini").unwrap();
        assert!(new_file.ends_with("config.ini"));
        assert_eq!(new_rel, "sub/config.ini");

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn test_symlink_escape_blocked() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!("gs_gui_sym_{}", uuid::Uuid::new_v4()));
        let outside = std::env::temp_dir().join(format!("gs_gui_out_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "topsecret").unwrap();

        symlink(&outside, base.join("escape_link")).unwrap();

        assert!(resolve_existing(&base, "escape_link").is_err());
        assert!(resolve_existing(&base, "escape_link/secret.txt").is_err());
        assert!(resolve_target_in_existing_parent(&base, "escape_link", "pwn.txt").is_err());

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside);
    }
}
