//! Git repository discovery, worktree/branch hygiene verdicts, orphan worktree detection,
//! and cache-level Git safety checks.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

static FLIGHT_BRANCH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|/)(test-)?flight-\d+[.-]\d+[.-]\d+(-build-[0-9a-f]+)?$").unwrap()
});

static FLIGHT_COMMIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^chore: (flight version .+, not for main|bump version to .+ for package flight)$")
        .unwrap()
});

#[derive(Debug, Clone)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub head: String,
    pub branch: Option<String>,
    pub detached: bool,
    pub locked: bool,
}

#[derive(Debug, Clone)]
pub struct Verdict {
    pub stale: bool,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct OrphanDir {
    pub path: PathBuf,
    pub age_ok: bool,
    pub reason: String,
}

/// Runs `git -C <repo> <args...>` and returns `(success, stdout_trimmed)`.
pub fn git_output(repo: &Path, args: &[&str]) -> (bool, String) {
    let Ok(out) = Command::new("git").arg("-C").arg(repo).args(args).output() else {
        return (false, String::new());
    };
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success(), stdout)
}

/// Discovers primary Git repositories (directories containing a `.git` folder) up to `max_depth`.
pub fn discover_repos(base_dir: &Path, max_depth: usize) -> Vec<PathBuf> {
    let mut repos = Vec::new();
    let mut stack = vec![(base_dir.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > max_depth {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut has_git_dir = false;
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let p = entry.path();
            if crate::winfs::is_reparse_point(&p) {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if name == ".git" {
                if ft.is_dir() {
                    has_git_dir = true;
                }
                continue;
            }
            if ft.is_dir()
                && !matches!(
                    name.to_str(),
                    Some("node_modules" | "target" | ".venv" | "dist")
                )
            {
                subdirs.push(p);
            }
        }
        if has_git_dir {
            repos.push(dir);
        } else if depth < max_depth {
            for sub in subdirs {
                stack.push((sub, depth + 1));
            }
        }
    }
    repos.sort();
    repos
}

/// Returns the default remote branch reference (`origin/main`, `origin/master`, etc.).
pub fn default_remote_branch(repo: &Path) -> Option<String> {
    let (ok, sym) = git_output(
        repo,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    );
    if ok && !sym.is_empty() {
        return Some(sym);
    }
    let (ok, branches) = git_output(repo, &["branch", "-r"]);
    if !ok {
        return None;
    }
    for line in branches.lines() {
        let trimmed = line.trim();
        if trimmed == "origin/main" {
            return Some("origin/main".into());
        }
        if trimmed == "origin/master" {
            return Some("origin/master".into());
        }
    }
    None
}

/// Returns the top-level working tree path for `repo`.
pub fn repo_root(repo: &Path) -> Option<PathBuf> {
    let (ok, out) = git_output(repo, &["rev-parse", "--show-toplevel"]);
    if ok && !out.is_empty() {
        Some(PathBuf::from(out.replace('/', "\\")))
    } else {
        None
    }
}

/// Parses `git worktree list --porcelain`.
pub fn list_worktrees(repo: &Path) -> Vec<WorktreeEntry> {
    let (ok, out) = git_output(repo, &["worktree", "list", "--porcelain"]);
    if !ok {
        return Vec::new();
    }
    let mut result = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut head = String::new();
    let mut branch: Option<String> = None;
    let mut detached = false;
    let mut locked = false;

    let flush = |result: &mut Vec<WorktreeEntry>,
                 path: &mut Option<PathBuf>,
                 head: &mut String,
                 branch: &mut Option<String>,
                 detached: &mut bool,
                 locked: &mut bool| {
        if let Some(p) = path.take() {
            result.push(WorktreeEntry {
                path: p,
                head: std::mem::take(head),
                branch: branch.take(),
                detached: *detached,
                locked: *locked,
            });
        }
        *detached = false;
        *locked = false;
    };

    for raw in out.lines() {
        let line = raw.trim();
        if line.is_empty() {
            flush(
                &mut result,
                &mut path,
                &mut head,
                &mut branch,
                &mut detached,
                &mut locked,
            );
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(rest.replace('/', "\\")));
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            head = rest.to_string();
        } else if let Some(rest) = line.strip_prefix("branch refs/heads/") {
            branch = Some(rest.to_string());
        } else if line == "detached" {
            detached = true;
        } else if line == "locked" || line.starts_with("locked ") {
            locked = true;
        }
    }
    flush(
        &mut result,
        &mut path,
        &mut head,
        &mut branch,
        &mut detached,
        &mut locked,
    );
    result
}

/// Lists all local branch names under `refs/heads/`.
pub fn list_local_branches(repo: &Path) -> Vec<String> {
    let (ok, out) = git_output(
        repo,
        &["for-each-ref", "refs/heads/", "--format=%(refname:short)"],
    );
    if !ok {
        return Vec::new();
    }
    out.lines()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Returns true if `commit_or_branch` is proven merged into `target_ref`
/// via direct ancestor, synthetic squash-merge check, or cherry-pick equivalence.
pub fn is_merged_into(repo: &Path, target_ref: &str, commit_or_branch: &str) -> bool {
    let (ok, sha) = git_output(repo, &["rev-parse", commit_or_branch]);
    if !ok || sha.is_empty() {
        return false;
    }

    // 1. Direct ancestor check
    let (ok, _) = git_output(repo, &["merge-base", "--is-ancestor", &sha, target_ref]);
    if ok {
        return true;
    }

    let (ok, merge_base) = git_output(repo, &["merge-base", target_ref, &sha]);
    if !ok || merge_base.is_empty() {
        return false;
    }

    // 2. Synthetic squash-merge patch check
    let tree_spec = format!("{sha}^{{tree}}");
    let (ok, tree) = git_output(repo, &["rev-parse", &tree_spec]);
    if ok && !tree.is_empty() {
        let (ok, synthetic) = git_output(
            repo,
            &[
                "commit-tree",
                &tree,
                "-p",
                &merge_base,
                "-m",
                "squash-check",
            ],
        );
        if ok && !synthetic.is_empty() {
            let (ok, cherry) = git_output(repo, &["cherry", target_ref, &synthetic]);
            if ok && cherry.lines().any(|l| l.starts_with('-')) {
                return true;
            }
        }
    }

    // 3. Cherry-pick symmetric difference
    let range = format!("{target_ref}...{sha}");
    let (ok, unmerged) = git_output(
        repo,
        &[
            "log",
            target_ref,
            "--cherry-pick",
            "--right-only",
            "--no-merges",
            &range,
        ],
    );
    ok && unmerged.is_empty()
}

fn is_stale_flight_branch(repo: &Path, target_ref: &str, branch: &str, max_age_hours: u64) -> bool {
    if !FLIGHT_BRANCH_RE.is_match(branch) {
        return false;
    }
    let range = format!("{target_ref}..refs/heads/{branch}");
    let (ok, out) = git_output(repo, &["log", "--no-merges", "--format=%cI|%s", &range]);
    if !ok || out.is_empty() {
        return false;
    }
    let lines: Vec<&str> = out.lines().collect();
    for line in &lines {
        let Some((_date, subject)) = line.split_once('|') else {
            return false;
        };
        if !FLIGHT_COMMIT_RE.is_match(subject) {
            return false;
        }
    }
    let Some((first_date, _)) = lines[0].split_once('|') else {
        return false;
    };
    let Ok(dt) = DateTime::parse_from_rfc3339(first_date) else {
        return false;
    };
    let cutoff = Utc::now() - chrono::Duration::hours(max_age_hours as i64);
    dt.with_timezone(&Utc) < cutoff
}

fn branch_idle_hours(repo: &Path, branch: &str) -> f64 {
    let ref_name = format!("refs/heads/{branch}");
    let (ok, reflog) = git_output(
        repo,
        &[
            "reflog",
            "show",
            "--date=iso-strict",
            "--format=%gd",
            &ref_name,
        ],
    );
    let stamp = if ok {
        reflog
            .lines()
            .next()
            .and_then(|l| l.split("@{").nth(1))
            .and_then(|r| r.strip_suffix('}'))
            .map(String::from)
    } else {
        None
    }
    .or_else(|| {
        let (ok, out) = git_output(repo, &["log", "-1", "--format=%cI", &ref_name]);
        if ok && !out.is_empty() {
            Some(out)
        } else {
            None
        }
    });

    let Some(stamp) = stamp else {
        return 0.0;
    };
    let Ok(dt) = DateTime::parse_from_rfc3339(&stamp) else {
        return 0.0;
    };
    (Utc::now() - dt.with_timezone(&Utc)).num_seconds() as f64 / 3600.0
}

#[derive(Debug, Deserialize)]
struct GhPr {
    number: u64,
    state: String,
    merged_at: Option<String>,
    merge_commit_sha: Option<String>,
    head: GhPrHead,
}

#[derive(Debug, Deserialize)]
struct GhPrHead {
    sha: String,
}

fn commit_pull_requests(repo: &Path, sha: &str) -> Vec<GhPr> {
    let endpoint = format!("repos/{{owner}}/{{repo}}/commits/{sha}/pulls");
    let Ok(out) = Command::new("gh")
        .arg("api")
        .arg(&endpoint)
        .current_dir(repo)
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

fn merged_by_pr(repo: &Path, target_ref: &str, sha: &str, pr: &GhPr) -> bool {
    let (Some(merged_at), Some(merge_sha)) = (&pr.merged_at, &pr.merge_commit_sha) else {
        return false;
    };
    if merged_at.is_empty() || merge_sha.is_empty() {
        return false;
    }
    let (ok, _) = git_output(
        repo,
        &["merge-base", "--is-ancestor", merge_sha, target_ref],
    );
    if !ok {
        return false;
    }
    let obj = format!("{}^{{commit}}", pr.head.sha);
    let (ok, _) = git_output(repo, &["cat-file", "-e", &obj]);
    if !ok {
        let fetch_ref = format!("refs/pull/{}/head", pr.number);
        let _ = git_output(repo, &["fetch", "-q", "origin", &fetch_ref]);
    }
    let (ok, _) = git_output(repo, &["merge-base", "--is-ancestor", sha, &pr.head.sha]);
    ok
}

/// Single authority answering: "may this branch be deleted, and why (or why not)?"
pub fn branch_verdict(
    repo: &Path,
    target_ref: &str,
    branch: &str,
    flight_max_age_hours: u64,
    new_branch_min_age_hours: u64,
    check_github_prs: bool,
) -> Verdict {
    let ref_name = format!("refs/heads/{branch}");
    let (_, track) = git_output(
        repo,
        &["for-each-ref", &ref_name, "--format=%(upstream:track)"],
    );
    let is_gone = track == "[gone]";

    if is_stale_flight_branch(repo, target_ref, branch, flight_max_age_hours) {
        return Verdict {
            stale: true,
            reason: format!("stale flight build (>{flight_max_age_hours}h)"),
        };
    }

    if is_merged_into(repo, target_ref, branch) {
        if !is_gone && branch_idle_hours(repo, branch) < new_branch_min_age_hours as f64 {
            return Verdict {
                stale: false,
                reason: format!(
                    "merged or no commits yet, but changed within {new_branch_min_age_hours}h"
                ),
            };
        }
        return Verdict {
            stale: true,
            reason: format!("merged into {target_ref}"),
        };
    }

    let (_, sha) = git_output(repo, &["rev-parse", &ref_name]);
    let prs = if check_github_prs && !sha.is_empty() {
        commit_pull_requests(repo, &sha)
    } else {
        Vec::new()
    };
    for pr in &prs {
        if merged_by_pr(repo, target_ref, &sha, pr) {
            return Verdict {
                stale: true,
                reason: format!("merged by PR #{}", pr.number),
            };
        }
    }

    let range = format!("{target_ref}..{ref_name}");
    let (_, count) = git_output(repo, &["rev-list", "--count", &range]);
    let count_str = if count.is_empty() { "?" } else { &count };
    let mut why = vec![format!("{count_str} commit(s) not in {target_ref}")];

    let remote_ref = format!("refs/remotes/origin/{branch}");
    let (on_origin, _) = git_output(repo, &["show-ref", "--verify", "--quiet", &remote_ref]);
    if on_origin {
        why.push("on origin".into());
    } else if is_gone {
        why.push("upstream deleted".into());
    } else {
        why.push("not on origin".into());
    }
    for pr in prs.iter().filter(|p| p.state == "open") {
        why.push(format!("open PR #{}", pr.number));
    }
    Verdict {
        stale: false,
        reason: why.join(", "),
    }
}

/// Returns a reason why a worktree must be kept regardless of its branch, or `None`.
pub fn worktree_hold(path: &Path, new_branch_min_age_hours: u64) -> Option<String> {
    if !path.exists() {
        return None;
    }
    let (ok, status) = git_output(path, &["status", "--porcelain"]);
    if !ok {
        return Some("git status failed".into());
    }
    let lines: Vec<&str> = status.lines().filter(|l| !l.trim().is_empty()).collect();
    let untracked: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with("??"))
        .collect();
    if lines.len() > untracked.len() {
        return Some("uncommitted tracked changes".into());
    }
    if !untracked.is_empty() {
        let sample = untracked[0].get(3..).unwrap_or(untracked[0]);
        return Some(format!(
            "{} untracked file(s), e.g. {sample}",
            untracked.len()
        ));
    }

    let (ok, git_dir_str) = git_output(path, &["rev-parse", "--absolute-git-dir"]);
    if ok && !git_dir_str.is_empty() {
        let git_dir = PathBuf::from(git_dir_str.replace('/', "\\"));
        if let Ok(meta) = fs::metadata(&git_dir)
            && let Ok(created) = meta.created()
            && let Ok(age) = SystemTime::now().duration_since(created)
            && age < Duration::from_secs(new_branch_min_age_hours * 3600)
        {
            let (ok, head_ref) = git_output(path, &["symbolic-ref", "-q", "HEAD"]);
            let upstream_gone = if ok && !head_ref.is_empty() {
                let (_, track) = git_output(
                    path,
                    &["for-each-ref", &head_ref, "--format=%(upstream:track)"],
                );
                track == "[gone]"
            } else {
                false
            };
            if !upstream_gone {
                return Some(format!(
                    "worktree created within {new_branch_min_age_hours}h"
                ));
            }
        }
    }

    None
}

/// Normalizes a path for case-insensitive set membership on Windows.
pub fn norm_key(path: &Path) -> String {
    crate::winfs::display_path(path)
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Discovers orphaned worktree directories (not registered in `git worktree list`).
pub fn find_orphan_worktrees(
    repo_root: &Path,
    repo_name: &str,
    registered_keys: &HashSet<String>,
    min_age_hours: u64,
) -> Vec<OrphanDir> {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let mut containers = vec![
        repo_root.join(".claude").join("worktrees"),
        repo_root.join(".worktrees"),
    ];
    if !home.is_empty() {
        let h = PathBuf::from(home);
        containers.push(
            h.join(".gemini")
                .join("antigravity")
                .join("worktrees")
                .join(repo_name),
        );
        containers.push(
            h.join(".gemini")
                .join("antigravity-cli")
                .join("worktrees")
                .join(repo_name),
        );
        containers.push(h.join(".claude").join("worktrees").join(repo_name));
    }

    let cutoff = SystemTime::now() - Duration::from_secs(min_age_hours * 3600);
    let mut out = Vec::new();
    for container in containers {
        let Ok(entries) = fs::read_dir(&container) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let Ok(meta) = fs::symlink_metadata(&dir) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            if registered_keys.contains(&norm_key(&dir)) {
                continue;
            }
            let age_ok = meta.modified().map(|m| m < cutoff).unwrap_or(false);
            let reason = if age_ok {
                "unregistered orphan worktree".into()
            } else {
                format!("unregistered, modified within {min_age_hours}h")
            };
            out.push(OrphanDir {
                path: dir,
                age_ok,
                reason,
            });
        }
    }
    out
}

/// Returns the newest known activity time for `repo_root` based on Git HEAD reflog / commit time.
pub fn last_activity(repo_root: &Path) -> Option<SystemTime> {
    let mut newest: Option<SystemTime> = None;

    let head_log = repo_root.join(".git").join("logs").join("HEAD");
    if let Ok(meta) = fs::metadata(&head_log)
        && let Ok(m) = meta.modified()
    {
        newest = Some(m);
    }

    let (ok, out) = git_output(repo_root, &["log", "-1", "--format=%cI"]);
    if ok
        && !out.is_empty()
        && let Ok(dt) = DateTime::parse_from_rfc3339(&out)
    {
        let sys: SystemTime = dt.with_timezone(&Utc).into();
        newest = Some(newest.map_or(sys, |prev| prev.max(sys)));
    }

    newest
}

/// Verifies that `cache_path` is ignored by Git and contains no tracked files.
/// Returns `Ok(())` when safe, or `Err(reason)` when not.
pub fn check_cache_ignored_and_untracked(
    repo_root: &Path,
    cache_path: &Path,
) -> Result<(), String> {
    let rel = cache_path
        .strip_prefix(repo_root)
        .unwrap_or(cache_path)
        .to_string_lossy()
        .replace('\\', "/");

    let (tracked_ok, tracked_out) = git_output(repo_root, &["ls-files", "--", &rel]);
    if !tracked_ok {
        return Err("git ls-files failed".into());
    }
    if !tracked_out.is_empty() {
        return Err("contains Git-tracked files".into());
    }

    let (ignored_ok, _) = git_output(repo_root, &["check-ignore", "-q", "--", &rel]);
    if !ignored_ok {
        return Err("not ignored by Git".into());
    }

    Ok(())
}
