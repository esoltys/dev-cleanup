//! Safety guard: the single authority answering whether a cleanup candidate may be deleted.
//!
//! Combines checkout protection marks/patterns, quiet-window filtering, process-in-use
//! checks, Git ignored/untracked verification, nested Git repository refusal, and
//! rule-specific `refuse_inside` / `refuse_names` checks.

use crate::procs::ProcSnapshot;
use crate::winfs;
use globset::{GlobBuilder, GlobSetBuilder};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const PROTECT_MARK: &str = "dev-cleanup-protect";
const PLONGE_PROTECT_MARK: &str = "plonge-protect";

#[derive(Debug, Clone)]
pub enum SafetyVerdict {
    Allow,
    Refuse { reason: String },
}

/// Information about whether a checkout is protected from cache deletion.
#[derive(Debug, Clone)]
pub struct Protection {
    pub reason: String,
}

/// Returns protection status if a checkout carries a mark file or matches a `protect` pattern.
pub fn checkout_protection(repo_root: &Path, patterns: &[String]) -> Option<Protection> {
    let git_dir = repo_root.join(".git");
    for mark_name in [PROTECT_MARK, PLONGE_PROTECT_MARK] {
        let mark = git_dir.join(mark_name);
        if mark.is_file() {
            let note = fs::read_to_string(&mark)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "protected checkout".into());
            return Some(Protection { reason: note });
        }
    }

    // Gitignore-style pattern matching: last matching pattern decides.
    let display = winfs::display_path(repo_root).replace('\\', "/");
    let mut protected = false;
    let mut matched_pat: Option<String> = None;
    for pat in patterns {
        let trimmed = pat.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, body) = if let Some(rest) = trimmed.strip_prefix('!') {
            (true, rest)
        } else {
            (false, trimmed)
        };
        let norm_body = body.replace('\\', "/");
        if let Ok(glob) = GlobBuilder::new(&norm_body)
            .case_insensitive(cfg!(windows))
            .build()
            .map(|g| g.compile_matcher())
            && glob.is_match(&display)
        {
            protected = !negated;
            matched_pat = Some(trimmed.to_string());
        }
    }

    if protected {
        return Some(Protection {
            reason: format!(
                "matches protect pattern {}",
                matched_pat.unwrap_or_default()
            ),
        });
    }
    None
}

/// Writes the protection mark inside `<repo>/.git/dev-cleanup-protect`.
pub fn write_protect_mark(repo_root: &Path, note: &str) -> Result<PathBuf, String> {
    let git_dir = repo_root.join(".git");
    if !git_dir.is_dir() {
        return Err(format!(
            "not a primary git repository: {}",
            repo_root.display()
        ));
    }
    let mark = git_dir.join(PROTECT_MARK);
    fs::write(&mark, format!("{}\n", note.trim()))
        .map_err(|e| format!("failed to write {}: {e}", mark.display()))?;
    Ok(mark)
}

/// Removes the protection mark if present (no-op if absent).
pub fn remove_protect_mark(repo_root: &Path) -> Result<bool, String> {
    let mark = repo_root.join(".git").join(PROTECT_MARK);
    if !mark.exists() {
        return Ok(false);
    }
    fs::remove_file(&mark).map_err(|e| format!("failed to remove {}: {e}", mark.display()))?;
    Ok(true)
}

/// Walks `dir` without following reparse points and returns the relative path of the
/// first nested `.git` directory or file found, if any.
pub fn find_nested_git_repo(dir: &Path) -> Option<PathBuf> {
    let ext = winfs::extended_path(dir);
    let mut stack = vec![ext.clone()];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name == ".git" {
                let child = entry.path();
                let rel = child.strip_prefix(&ext).unwrap_or(&child);
                return Some(rel.to_path_buf());
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() && !ft.is_symlink() {
                let child = entry.path();
                if !winfs::is_reparse_point(&child) {
                    stack.push(child);
                }
            }
        }
    }
    None
}

/// Returns the first relative path inside `dir` matching any glob in `patterns`.
pub fn find_refused_inside(dir: &Path, patterns: &[String]) -> Option<String> {
    if patterns.is_empty() {
        return None;
    }
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        if let Ok(g) = GlobBuilder::new(&pat.replace('\\', "/"))
            .case_insensitive(cfg!(windows))
            .literal_separator(true)
            .build()
        {
            builder.add(g);
        }
    }
    let Ok(set) = builder.build() else {
        return None;
    };

    let ext = winfs::extended_path(dir);
    let mut stack = vec![(ext.clone(), 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > 4 {
            continue;
        }
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            let rel = child
                .strip_prefix(&ext)
                .unwrap_or(&child)
                .to_string_lossy()
                .replace('\\', "/");
            if set.is_match(&rel) {
                return Some(rel);
            }
            let Ok(meta) = fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.is_dir() && !winfs::is_reparse_point(&child) {
                stack.push((child, depth + 1));
            }
        }
    }
    None
}

/// Returns the first file/dir name inside `dir` matching any name in `refuse_names`.
pub fn find_refused_name(dir: &Path, refuse_names: &[String]) -> Option<String> {
    if refuse_names.is_empty() {
        return None;
    }
    let targets: Vec<String> = refuse_names
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let ext = winfs::extended_path(dir);
    let mut stack = vec![ext];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if targets.contains(&fname) {
                return Some(entry.file_name().to_string_lossy().into_owned());
            }
            let Ok(meta) = fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.is_dir() && !winfs::is_reparse_point(&child) {
                stack.push(child);
            }
        }
    }
    None
}

/// Parameters for evaluating whether a project cache directory may be deleted.
pub struct CacheCheck<'a> {
    pub repo_root: &'a Path,
    pub cache_path: &'a Path,
    pub refuse_inside: &'a [String],
    pub protect_patterns: &'a [String],
    pub last_activity: Option<SystemTime>,
    pub quiet_hours: u64,
    pub include_active: bool,
    pub procs: Option<&'a ProcSnapshot>,
}

/// Evaluates all safety preconditions for deleting a project cache directory.
pub fn evaluate_project_cache(check: &CacheCheck<'_>) -> SafetyVerdict {
    let repo_root = check.repo_root;
    let cache_path = check.cache_path;
    let refuse_inside = check.refuse_inside;
    let protect_patterns = check.protect_patterns;
    let last_activity = check.last_activity;
    let quiet_hours = check.quiet_hours;
    let include_active = check.include_active;
    let procs = check.procs;
    if let Some(prot) = checkout_protection(repo_root, protect_patterns) {
        return SafetyVerdict::Refuse {
            reason: format!("protected checkout ({})", prot.reason),
        };
    }

    if !cache_path.exists() {
        return SafetyVerdict::Refuse {
            reason: "directory no longer exists".into(),
        };
    }

    if winfs::is_reparse_point(cache_path) {
        return SafetyVerdict::Refuse {
            reason: "path is a symlink or junction".into(),
        };
    }

    if !cache_path.starts_with(repo_root) {
        return SafetyVerdict::Refuse {
            reason: "path escaped repository root".into(),
        };
    }

    let Some(procs) = procs else {
        return SafetyVerdict::Refuse {
            reason: "process inspection unavailable (failing closed)".into(),
        };
    };
    if let Some(user) = procs.find_user(cache_path) {
        return SafetyVerdict::Refuse {
            reason: format!("in use by {} (PID {})", user.name, user.pid),
        };
    }

    if !include_active {
        match last_activity {
            Some(t) => {
                let quiet_cutoff = SystemTime::now() - Duration::from_secs(quiet_hours * 3600);
                if t >= quiet_cutoff {
                    return SafetyVerdict::Refuse {
                        reason: format!("project active within {quiet_hours}h"),
                    };
                }
            }
            None => {
                return SafetyVerdict::Refuse {
                    reason: "project activity unknown (treated as active)".into(),
                };
            }
        }
    }

    if let Err(reason) = crate::git::check_cache_ignored_and_untracked(repo_root, cache_path) {
        return SafetyVerdict::Refuse { reason };
    }

    if let Some(rel) = find_refused_inside(cache_path, refuse_inside) {
        return SafetyVerdict::Refuse {
            reason: format!("contains protected entry {rel}"),
        };
    }

    if let Some(nested) = find_nested_git_repo(cache_path) {
        return SafetyVerdict::Refuse {
            reason: format!("contains nested Git repository at {}", nested.display()),
        };
    }

    SafetyVerdict::Allow
}
