//! Windows-safe filesystem helpers encapsulating extended-length paths (`\\?\`),
//! reparse-point/junction safety, read-only attribute clearing, locked-file tolerance,
//! and volume free-space queries.

use globset::{GlobBuilder, GlobSetBuilder};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Result of a single-pass inspection of a project cache directory.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CacheInspection {
    pub size_bytes: u64,
    pub nested_git: Option<PathBuf>,
    pub refused_inside: Option<String>,
}

/// Result of removing a path or its contents.
/// Locked files are skipped without aborting the rest of the cleanup.
#[derive(Debug, Default, Clone)]
pub struct RemoveOutcome {
    pub removed_files: u64,
    pub removed_dirs: u64,
    pub freed_bytes: u64,
    pub locked_skipped: u64,
    pub error: Option<String>,
}

impl RemoveOutcome {
    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

/// Converts a path into a Windows extended-length path (`\\?\...` or `\\?\UNC\...`)
/// so operations work reliably beyond MAX_PATH (260 chars).
#[cfg(windows)]
pub fn extended_path(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let s = abs.to_string_lossy();
    if s.starts_with(r"\\?\") {
        return abs;
    }
    let normalized = s.replace('/', "\\");
    let trimmed = if normalized.len() > 3 {
        normalized.trim_end_matches('\\')
    } else {
        normalized.as_str()
    };
    if let Some(rest) = trimmed.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{rest}"))
    } else {
        PathBuf::from(format!(r"\\?\{trimmed}"))
    }
}

#[cfg(not(windows))]
pub fn extended_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Strips the `\\?\` prefix for display purposes.
pub fn display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

/// Returns true if `path` is a symlink, NTFS junction, or other reparse point.
/// Uses `symlink_metadata` so it never follows the link target.
pub fn is_reparse_point(path: &Path) -> bool {
    let ext = extended_path(path);
    match fs::symlink_metadata(&ext) {
        Ok(meta) => meta_is_reparse(&meta),
        Err(_) => false,
    }
}

#[cfg(windows)]
fn meta_is_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn meta_is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Returns true if `path` is a filesystem root (e.g. `C:\`, `\`, or `\\server\share`).
pub fn is_root_path(path: &Path) -> bool {
    let clean = display_path(path);
    let trimmed = clean.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return true;
    }
    // Drive root like "C:" or "C:\"
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    // UNC share root like \\server\share
    if let Some(rest) = trimmed.strip_prefix(r"\\") {
        let parts: Vec<&str> = rest.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
        if parts.len() <= 2 {
            return true;
        }
    }
    false
}

/// Returns `Some(path)` when `entry` is a real directory (not a symlink or NTFS junction).
pub(crate) fn real_subdir(entry: &fs::DirEntry, ft: &fs::FileType) -> Option<PathBuf> {
    if !ft.is_dir() || ft.is_symlink() {
        return None;
    }
    let child = entry.path();
    // Double-check reparse attribute for junctions on Windows when std does not classify them as symlinks.
    let m = fs::symlink_metadata(&child).ok()?;
    if meta_is_reparse(&m) {
        None
    } else {
        Some(child)
    }
}

/// Inspects a directory in a single pass, optionally computing its apparent size
/// while checking for nested `.git` entries (files or directories) and `refuse_inside`
/// relative globs (checked up to depth 4). Stops early on the first refusal condition.
///
/// Never descends into NTFS junctions or symlinks.
pub fn inspect_cache(dir: &Path, refuse_inside: &[String]) -> CacheInspection {
    inspect_dir(dir, refuse_inside, true)
}

/// Returns the relative path of the first nested `.git` entry inside `dir` without
/// paying per-file metadata syscalls to compute total size.
pub fn find_nested_git(dir: &Path) -> Option<PathBuf> {
    inspect_dir(dir, &[], false).nested_git
}

fn inspect_dir(dir: &Path, refuse_inside: &[String], measure_size: bool) -> CacheInspection {
    let mut inspection = CacheInspection::default();
    let ext = extended_path(dir);
    let Ok(root_meta) = fs::symlink_metadata(&ext) else {
        return inspection;
    };
    if meta_is_reparse(&root_meta) || !root_meta.is_dir() {
        return inspection;
    }

    let glob_set = if refuse_inside.is_empty() {
        None
    } else {
        let mut builder = GlobSetBuilder::new();
        for pat in refuse_inside {
            if let Ok(g) = GlobBuilder::new(&pat.replace('\\', "/"))
                .case_insensitive(cfg!(windows))
                .literal_separator(true)
                .build()
            {
                builder.add(g);
            }
        }
        builder.build().ok()
    };

    let mut stack = vec![(ext.clone(), 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let check_glob = glob_set.is_some() && depth <= 4;

            if name == ".git" {
                let child = entry.path();
                let rel = child.strip_prefix(&ext).unwrap_or(&child);
                inspection.nested_git = Some(rel.to_path_buf());
                return inspection;
            }

            if check_glob {
                let child = entry.path();
                let rel = child
                    .strip_prefix(&ext)
                    .unwrap_or(&child)
                    .to_string_lossy()
                    .replace('\\', "/");
                if let Some(set) = &glob_set
                    && set.is_match(&rel)
                {
                    inspection.refused_inside = Some(rel);
                    return inspection;
                }
            }

            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if let Some(child) = real_subdir(&entry, &ft) {
                stack.push((child, depth + 1));
            } else if measure_size
                && ft.is_file()
                && let Ok(m) = entry.metadata()
            {
                inspection.size_bytes = inspection.size_bytes.saturating_add(m.len());
            }
        }
    }

    inspection
}

/// Measures apparent size in bytes beneath `path` without descending into
/// reparse points (junctions or symlinks). Missing/inaccessible paths return 0.
pub fn dir_size(path: &Path) -> u64 {
    let ext = extended_path(path);
    let meta = match fs::symlink_metadata(&ext) {
        Ok(m) => m,
        Err(_) => return 0,
    };
    if meta.is_file() {
        return meta.len();
    }
    if meta_is_reparse(&meta) || !meta.is_dir() {
        return 0;
    }

    let mut total: u64 = 0;
    let mut stack = vec![ext];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if let Some(entry_path) = real_subdir(&entry, &ft) {
                stack.push(entry_path);
            } else if ft.is_file()
                && let Ok(m) = entry.metadata()
            {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

/// Clears the read-only attribute on a file or directory when present.
#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

/// Removes a file, clearing read-only if needed. Returns `Ok(true)` if removed (or absent),
/// `Ok(false)` if locked/denied.
fn remove_file_tolerant(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            clear_readonly(path);
            match fs::remove_file(path) {
                Ok(()) => true,
                Err(e2) if e2.kind() == io::ErrorKind::NotFound => true,
                Err(_) => false,
            }
        }
        Err(_) => false,
    }
}

/// Removes an empty directory or unlinks a directory junction without descending into targets.
fn remove_empty_dir_tolerant(path: &Path) -> bool {
    match fs::remove_dir(path) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            clear_readonly(path);
            match fs::remove_dir(path) {
                Ok(()) => true,
                Err(e2) if e2.kind() == io::ErrorKind::NotFound => true,
                Err(_) => false,
            }
        }
        Err(_) => false,
    }
}

/// Removes `path` (or only its contents if `contents_only` is true).
///
/// Contracts:
/// - Refuses filesystem/UNC roots and returns an error in `RemoveOutcome.error`.
/// - Removing a nonexistent path succeeds as a no-op.
/// - Never descends into junctions or symlinks; unlinks them directly when deleting a parent.
/// - Locked files are skipped and counted in `locked_skipped` rather than aborting cleanup.
pub fn remove_path(path: &Path, contents_only: bool) -> RemoveOutcome {
    let mut outcome = RemoveOutcome::default();
    if is_root_path(path) {
        outcome.error = Some(format!(
            "refusing to recursively delete root path: {}",
            display_path(path)
        ));
        return outcome;
    }

    let ext = extended_path(path);
    let root_meta = match fs::symlink_metadata(&ext) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return outcome,
        Err(e) => {
            outcome.error = Some(format!("stat failed for {}: {e}", display_path(path)));
            return outcome;
        }
    };

    if root_meta.is_file() || meta_is_reparse(&root_meta) {
        if contents_only {
            outcome.error = Some(format!(
                "refusing contents-only delete on non-directory or reparse point: {}",
                display_path(path)
            ));
            return outcome;
        }
        let len = if root_meta.is_file() {
            root_meta.len()
        } else {
            0
        };
        let removed = if root_meta.is_dir() {
            remove_empty_dir_tolerant(&ext)
        } else {
            remove_file_tolerant(&ext)
        };
        if removed {
            outcome.removed_files = 1;
            outcome.freed_bytes = len;
        } else {
            outcome.locked_skipped = 1;
        }
        return outcome;
    }

    // Iterative post-order traversal so junctions are never entered and long paths work.
    let mut visit_stack = vec![ext.clone()];
    let mut dirs_to_remove = Vec::new();

    while let Some(dir) = visit_stack.pop() {
        if !contents_only || dir != ext {
            dirs_to_remove.push(dir.clone());
        }

        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            let Ok(m) = fs::symlink_metadata(&child) else {
                continue;
            };
            if meta_is_reparse(&m) {
                let removed = if m.is_dir() {
                    remove_empty_dir_tolerant(&child)
                } else {
                    remove_file_tolerant(&child)
                };
                if removed {
                    outcome.removed_files += 1;
                } else {
                    outcome.locked_skipped += 1;
                }
            } else if m.is_dir() {
                visit_stack.push(child);
            } else {
                let len = m.len();
                if remove_file_tolerant(&child) {
                    outcome.removed_files += 1;
                    outcome.freed_bytes = outcome.freed_bytes.saturating_add(len);
                } else {
                    outcome.locked_skipped += 1;
                }
            }
        }
    }

    for dir in dirs_to_remove.into_iter().rev() {
        if remove_empty_dir_tolerant(&dir) {
            outcome.removed_dirs += 1;
        }
    }

    outcome
}

/// Scans `root` for files older than `cutoff`, returning `(count, total_bytes)`.
/// If `apply` is true, deletes matching files (skipping locked ones) and prunes empty subdirectories.
pub fn clean_stale_entries(root: &Path, cutoff: SystemTime, apply: bool) -> RemoveOutcome {
    let mut outcome = RemoveOutcome::default();
    let ext = extended_path(root);
    let Ok(meta) = fs::symlink_metadata(&ext) else {
        return outcome;
    };
    if !meta.is_dir() || meta_is_reparse(&meta) {
        return outcome;
    }

    let mut stack = vec![ext.clone()];
    let mut dirs = Vec::new();

    while let Some(dir) = stack.pop() {
        if dir != ext {
            dirs.push(dir.clone());
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if let Some(child) = real_subdir(&entry, &ft) {
                stack.push(child);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let child = entry.path();
            let Ok(m) = entry.metadata() else {
                continue;
            };
            let modified = match m.modified() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if modified >= cutoff {
                continue;
            }
            let len = m.len();
            if apply {
                if remove_file_tolerant(&child) {
                    outcome.removed_files += 1;
                    outcome.freed_bytes = outcome.freed_bytes.saturating_add(len);
                } else {
                    outcome.locked_skipped += 1;
                }
            } else {
                outcome.removed_files += 1;
                outcome.freed_bytes = outcome.freed_bytes.saturating_add(len);
            }
        }
    }

    if apply {
        for dir in dirs.into_iter().rev() {
            if let Ok(mut it) = fs::read_dir(&dir)
                && it.next().is_none()
                && remove_empty_dir_tolerant(&dir)
            {
                outcome.removed_dirs += 1;
            }
        }
    }

    outcome
}

/// Returns free bytes available to the current user on the volume hosting `path`.
#[cfg(windows)]
pub fn free_space(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let display = display_path(path);
    let target = if Path::new(&display).exists() {
        PathBuf::from(display)
    } else {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\"))
    };

    let wide: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_available: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut total_free: u64 = 0;

    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            &mut total_bytes,
            &mut total_free,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free_available)
}

#[cfg(not(windows))]
pub fn free_space(_path: &Path) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "free_space is only implemented on Windows",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn root_path_detection() {
        assert!(is_root_path(Path::new(r"C:\")));
        assert!(is_root_path(Path::new(r"C:")));
        assert!(is_root_path(Path::new(r"\\server\share")));
        assert!(!is_root_path(Path::new(r"C:\Users\user\source")));
        assert!(!is_root_path(Path::new(r"\\server\share\subdir")));
    }

    #[test]
    fn remove_missing_path_is_noop() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        let outcome = remove_path(&missing, false);
        assert!(outcome.ok());
        assert_eq!(outcome.removed_files, 0);
        assert_eq!(outcome.removed_dirs, 0);
    }

    #[test]
    fn remove_readonly_and_nested_files() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("a").join("b");
        fs::create_dir_all(&sub).unwrap();
        let file = sub.join("ro.txt");
        fs::write(&file, b"hello world").unwrap();
        let mut perms = fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file, perms).unwrap();

        let target = tmp.path().join("a");
        assert_eq!(dir_size(&target), 11);
        let outcome = remove_path(&target, false);
        assert!(outcome.ok());
        assert_eq!(outcome.removed_files, 1);
        assert_eq!(outcome.freed_bytes, 11);
        assert!(!target.exists());
    }

    #[test]
    fn inspect_cache_reports_size_nested_git_and_refuse_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("node_modules");
        fs::create_dir_all(cache.join("pkg")).unwrap();
        fs::write(cache.join("pkg").join("index.js"), vec![0u8; 42]).unwrap();

        let clean = inspect_cache(&cache, &["*/rel".into()]);
        assert_eq!(clean.size_bytes, 42);
        assert!(clean.nested_git.is_none());
        assert!(clean.refused_inside.is_none());

        // refuse_inside match stops early and reports relative path
        fs::create_dir_all(cache.join("dev").join("rel")).unwrap();
        let refused = inspect_cache(&cache, &["*/rel".into()]);
        assert_eq!(refused.refused_inside.as_deref(), Some("dev/rel"));
        fs::remove_dir_all(cache.join("dev")).unwrap();

        // nested .git file (worktree pointer) triggers refusal
        fs::write(
            cache.join("pkg").join(".git"),
            b"gitdir: ../.git/worktrees/x",
        )
        .unwrap();
        let nested = inspect_cache(&cache, &[]);
        assert_eq!(nested.nested_git.as_deref(), Some(Path::new(r"pkg\.git")));
    }

    #[test]
    fn remove_contents_only_preserves_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("cache");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub").join("f.bin"), vec![1u8; 64]).unwrap();

        let outcome = remove_path(&root, true);
        assert!(outcome.ok());
        assert!(root.exists());
        assert!(fs::read_dir(&root).unwrap().next().is_none());
    }

    #[test]
    fn clean_stale_entries_dry_run_and_apply() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("old.log");
        fs::write(&f, vec![0u8; 100]).unwrap();

        let future_cutoff = SystemTime::now() + Duration::from_secs(60);
        let dry = clean_stale_entries(tmp.path(), future_cutoff, false);
        assert_eq!(dry.removed_files, 1);
        assert_eq!(dry.freed_bytes, 100);
        assert!(f.exists());

        let applied = clean_stale_entries(tmp.path(), future_cutoff, true);
        assert_eq!(applied.removed_files, 1);
        assert!(!f.exists());
    }
}
