//! Two-phase cleanup engine: `plan()` discovers and classifies every candidate without
//! deleting anything; `execute()` re-verifies safety right before deleting (TOCTOU guard)
//! and aggregates errors cleanly.

use crate::git;
use crate::procs::ProcSnapshot;
use crate::rules::{GlobalKind, GlobalRule, RuleSet};
use crate::safety::{self, SafetyVerdict};
use crate::winfs;
use globset::GlobBuilder;
use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone)]
pub struct PlanOptions {
    pub roots: Vec<PathBuf>,
    pub include_active: bool,
    pub include_caches: bool,
    pub include_global: bool,
    pub include_clear: bool,
    pub include_temp: bool,
    pub include_brain: bool,
    pub include_git: bool,
    pub check_github_prs: bool,
    pub min_size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheItem {
    pub repo: String,
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub rule: String,
    pub size_bytes: u64,
    pub refuse_inside: Vec<String>,
    pub last_activity: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RefusedItem {
    pub category: String,
    pub path: String,
    pub reason: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeItem {
    pub repo: String,
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub detached_head: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BranchItem {
    pub repo: String,
    pub repo_root: PathBuf,
    pub branch: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrphanItem {
    pub repo: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GlobalItem {
    pub id: String,
    pub tool: String,
    pub kind: GlobalKind,
    pub path: Option<PathBuf>,
    pub size_bytes: u64,
    pub action: String,
    pub delete_contents: bool,
    pub keep_names: Vec<String>,
    pub refuse_names: Vec<String>,
    pub clean_cmd: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TempItem {
    pub id: String,
    pub path: PathBuf,
    pub max_age_days: u64,
    pub files: u64,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrainFileItem {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub kind: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Plan {
    pub repos_scanned: usize,
    pub project_caches: Vec<CacheItem>,
    pub worktrees: Vec<WorktreeItem>,
    pub branches: Vec<BranchItem>,
    pub orphans: Vec<OrphanItem>,
    pub global_caches: Vec<GlobalItem>,
    pub temp_dirs: Vec<TempItem>,
    pub brain_files: Vec<BrainFileItem>,
    pub refused: Vec<RefusedItem>,
    pub warnings: Vec<String>,
}

impl Plan {
    pub fn estimated_bytes(&self) -> u64 {
        let caches: u64 = self.project_caches.iter().map(|c| c.size_bytes).sum();
        let orphans: u64 = self.orphans.iter().map(|o| o.size_bytes).sum();
        let temp: u64 = self.temp_dirs.iter().map(|t| t.size_bytes).sum();
        let brain: u64 = self.brain_files.iter().map(|b| b.size_bytes).sum();
        caches + orphans + temp + brain
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub caches_removed: usize,
    pub worktrees_removed: usize,
    pub branches_deleted: usize,
    pub orphans_removed: usize,
    pub global_ran: usize,
    pub temp_files_removed: u64,
    pub brain_files_removed: usize,
    pub locked_skipped: u64,
    pub estimated_freed_bytes: u64,
    pub free_before_bytes: Option<u64>,
    pub free_after_bytes: Option<u64>,
    pub errors: Vec<String>,
    pub skipped: Vec<String>,
}

impl Report {
    pub fn summary(&self) -> String {
        let mb = self.estimated_freed_bytes as f64 / (1024.0 * 1024.0);
        let gb = mb / 1024.0;
        let size_str = if gb >= 1.0 {
            format!("{gb:.2} GB")
        } else {
            format!("{mb:.1} MB")
        };
        format!(
            "Cleaned {} worktree(s), {} orphan(s), {} branch(es), {} project cache(s), {} global rule(s), {} temp file(s), {} brain log(s) (~{size_str} freed)",
            self.worktrees_removed,
            self.orphans_removed,
            self.branches_deleted,
            self.caches_removed,
            self.global_ran,
            self.temp_files_removed,
            self.brain_files_removed,
        )
    }
}

/// Discovers all cleanup candidates and evaluates safety rules without deleting anything.
pub fn plan(rules: &RuleSet, opts: &PlanOptions) -> Plan {
    let mut plan = Plan::default();
    let procs = match ProcSnapshot::capture() {
        Ok(p) => Some(p),
        Err(e) => {
            plan.warnings.push(format!("process snapshot failed: {e}"));
            None
        }
    };

    let repos = collect_repos(&opts.roots);
    plan.repos_scanned = repos.len();

    for repo in &repos {
        let repo_name = repo
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string();

        if opts.include_git {
            plan_git_repo(repo, &repo_name, rules, opts, &mut plan);
        }
        if opts.include_caches {
            plan_project_caches(repo, &repo_name, rules, opts, procs.as_ref(), &mut plan);
        }
    }

    if opts.include_global {
        plan_global(rules, opts, &mut plan);
    }
    if opts.include_temp {
        plan_temp(rules, &mut plan);
    }
    if opts.include_brain {
        plan_brain(rules, &mut plan);
    }

    plan
}

fn collect_repos(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut repos = Vec::new();
    for root in roots {
        if !root.exists() {
            continue;
        }
        let discovered = if root.join(".git").is_dir() {
            vec![root.clone()]
        } else {
            git::discover_repos(root, 3)
        };
        for r in discovered {
            let key = git::norm_key(&r);
            if seen.insert(key) {
                repos.push(r);
            }
        }
    }
    repos
}

fn plan_git_repo(
    repo: &Path,
    repo_name: &str,
    rules: &RuleSet,
    opts: &PlanOptions,
    plan: &mut Plan,
) {
    let Some(repo_root) = git::repo_root(repo) else {
        return;
    };
    let norm_root = git::norm_key(&repo_root);
    let Some(main_ref) = git::default_remote_branch(&repo_root) else {
        plan.warnings.push(format!(
            "{repo_name}: could not determine origin/HEAD, origin/main, or origin/master"
        ));
        return;
    };

    let worktrees = git::list_worktrees(&repo_root);
    let mut registered_keys = HashSet::new();
    let mut active_branches = HashSet::new();

    for wt in &worktrees {
        registered_keys.insert(git::norm_key(&wt.path));
        if let Some(b) = &wt.branch {
            active_branches.insert(b.clone());
        }
        if git::norm_key(&wt.path) == norm_root {
            continue;
        }
        if wt.locked {
            plan.refused.push(RefusedItem {
                category: "worktree".into(),
                path: winfs::display_path(&wt.path),
                reason: "locked".into(),
                size_bytes: 0,
            });
            continue;
        }
        if let Some(hold) = git::worktree_hold(&wt.path, rules.new_branch_min_age_hours) {
            plan.refused.push(RefusedItem {
                category: "worktree".into(),
                path: winfs::display_path(&wt.path),
                reason: hold,
                size_bytes: 0,
            });
            continue;
        }

        if wt.detached {
            if git::is_merged_into(&repo_root, &main_ref, &wt.head) {
                plan.worktrees.push(WorktreeItem {
                    repo: repo_name.into(),
                    repo_root: repo_root.clone(),
                    path: wt.path.clone(),
                    branch: None,
                    detached_head: Some(wt.head.clone()),
                    reason: format!("merged into {main_ref}"),
                });
            } else {
                plan.refused.push(RefusedItem {
                    category: "worktree".into(),
                    path: winfs::display_path(&wt.path),
                    reason: format!("detached, not merged into {main_ref}"),
                    size_bytes: 0,
                });
            }
            continue;
        }

        if let Some(branch) = &wt.branch {
            let v = git::branch_verdict(
                &repo_root,
                &main_ref,
                branch,
                rules.flight_max_age_hours,
                rules.new_branch_min_age_hours,
                opts.check_github_prs,
            );
            if v.stale {
                plan.worktrees.push(WorktreeItem {
                    repo: repo_name.into(),
                    repo_root: repo_root.clone(),
                    path: wt.path.clone(),
                    branch: Some(branch.clone()),
                    detached_head: None,
                    reason: v.reason,
                });
            } else {
                plan.refused.push(RefusedItem {
                    category: "worktree".into(),
                    path: format!("{} [{branch}]", winfs::display_path(&wt.path)),
                    reason: v.reason,
                    size_bytes: 0,
                });
            }
        }
    }

    for orphan in git::find_orphan_worktrees(
        &repo_root,
        repo_name,
        &registered_keys,
        rules.orphan_worktree_age_hours,
    ) {
        if orphan.age_ok {
            let size_bytes = winfs::dir_size(&orphan.path);
            plan.orphans.push(OrphanItem {
                repo: repo_name.into(),
                path: orphan.path,
                size_bytes,
                reason: orphan.reason,
            });
        } else {
            plan.refused.push(RefusedItem {
                category: "orphan".into(),
                path: winfs::display_path(&orphan.path),
                reason: orphan.reason,
                size_bytes: 0,
            });
        }
    }

    for branch in git::list_local_branches(&repo_root) {
        if branch == "main" || branch == "master" || active_branches.contains(&branch) {
            continue;
        }
        let v = git::branch_verdict(
            &repo_root,
            &main_ref,
            &branch,
            rules.flight_max_age_hours,
            rules.new_branch_min_age_hours,
            opts.check_github_prs,
        );
        if v.stale {
            plan.branches.push(BranchItem {
                repo: repo_name.into(),
                repo_root: repo_root.clone(),
                branch,
                reason: v.reason,
            });
        } else {
            plan.refused.push(RefusedItem {
                category: "branch".into(),
                path: format!("{repo_name} [{branch}]"),
                reason: v.reason,
                size_bytes: 0,
            });
        }
    }
}

fn plan_project_caches(
    repo: &Path,
    repo_name: &str,
    rules: &RuleSet,
    opts: &PlanOptions,
    procs: Option<&ProcSnapshot>,
    plan: &mut Plan,
) {
    let Some(repo_root) = git::repo_root(repo) else {
        return;
    };
    let last_act = git::last_activity(&repo_root);
    let last_act_secs = last_act
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());

    let skip_set: HashSet<&str> = rules.skip.iter().map(String::as_str).collect();
    let single_names: HashSet<&str> = rules
        .names
        .iter()
        .filter(|n| !n.contains('/'))
        .map(String::as_str)
        .collect();
    let path_names: Vec<&str> = rules
        .names
        .iter()
        .filter(|n| n.contains('/'))
        .map(String::as_str)
        .collect();

    let mut stack = vec![repo_root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if skip_set.contains(name_str) {
                continue;
            }
            if winfs::is_reparse_point(&child) {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }

            // Check multi-segment rules like "vendor/bundle" or "tmp/cache".
            let mut matched_rule: Option<String> = None;
            for pn in &path_names {
                let first = pn.split('/').next().unwrap_or("");
                if first == name_str {
                    let candidate = dir.join(pn.replace('/', "\\"));
                    if candidate.is_dir() && beside_matches(&dir, rules.beside.get(*pn)) {
                        matched_rule = Some((*pn).to_string());
                        consider_cache(
                            &repo_root,
                            repo_name,
                            candidate,
                            matched_rule.clone().unwrap(),
                            rules,
                            opts,
                            last_act,
                            last_act_secs,
                            procs,
                            plan,
                        );
                    }
                }
            }

            if single_names.contains(name_str) && beside_matches(&dir, rules.beside.get(name_str)) {
                consider_cache(
                    &repo_root,
                    repo_name,
                    child,
                    name_str.to_string(),
                    rules,
                    opts,
                    last_act,
                    last_act_secs,
                    procs,
                    plan,
                );
                // Do not descend inside a matched cache directory.
                continue;
            }

            if matched_rule.is_none() {
                stack.push(child);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn consider_cache(
    repo_root: &Path,
    repo_name: &str,
    path: PathBuf,
    rule: String,
    rules: &RuleSet,
    opts: &PlanOptions,
    last_act: Option<SystemTime>,
    last_act_secs: Option<u64>,
    procs: Option<&ProcSnapshot>,
    plan: &mut Plan,
) {
    let refuse_inside = rules.refuse_inside.get(&rule).cloned().unwrap_or_default();
    let verdict = safety::evaluate_project_cache(&safety::CacheCheck {
        repo_root,
        cache_path: &path,
        refuse_inside: &refuse_inside,
        protect_patterns: &rules.protect,
        last_activity: last_act,
        quiet_hours: rules.quiet_hours,
        include_active: opts.include_active,
        procs,
    });
    match verdict {
        SafetyVerdict::Allow { size_bytes } => {
            if size_bytes >= opts.min_size_bytes {
                plan.project_caches.push(CacheItem {
                    repo: repo_name.into(),
                    repo_root: repo_root.to_path_buf(),
                    path,
                    rule,
                    size_bytes,
                    refuse_inside,
                    last_activity: last_act_secs,
                });
            }
        }
        SafetyVerdict::Refuse { reason } => {
            plan.refused.push(RefusedItem {
                category: "cache".into(),
                path: winfs::display_path(&path),
                reason,
                size_bytes: 0,
            });
        }
    }
}

fn beside_matches(parent: &Path, patterns: Option<&Vec<String>>) -> bool {
    let Some(patterns) = patterns else {
        return true;
    };
    if patterns.is_empty() {
        return true;
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return false;
    };
    let names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    for pat in patterns {
        if !pat.contains('*') && !pat.contains('?') {
            if names.iter().any(|n| n.eq_ignore_ascii_case(pat)) {
                return true;
            }
        } else if let Ok(g) = GlobBuilder::new(pat)
            .case_insensitive(cfg!(windows))
            .build()
            .map(|g| g.compile_matcher())
            && names.iter().any(|n| g.is_match(n))
        {
            return true;
        }
    }
    false
}

fn tool_exists(tool: &str) -> bool {
    Command::new("where.exe")
        .arg(tool)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_simple_cmd(cmd_str: &str) -> Result<String, String> {
    let expanded = crate::rules::expand_env_and_home(cmd_str);
    let parts = split_cmd(&expanded);
    let Some((prog, args)) = parts.split_first() else {
        return Err("empty command".into());
    };
    let out = Command::new(prog)
        .args(args)
        .output()
        .map_err(|e| format!("{prog}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("{prog} exited with {}", out.status)
        } else {
            stderr
        });
    }
    Ok(stdout)
}

fn split_cmd(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in s.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ' ' | '\t' if !in_quotes => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

fn resolve_global_path(rule: &GlobalRule) -> Option<PathBuf> {
    if let Some(env_var) = &rule.path_env
        && let Ok(val) = std::env::var(env_var)
        && !val.trim().is_empty()
    {
        let mut p = PathBuf::from(val.trim());
        if let Some(sub) = &rule.path_subdir {
            p = p.join(sub);
        }
        return Some(p);
    }

    let raw = &rule.path;
    let is_fixed = raw.starts_with('~')
        || raw.starts_with('%')
        || raw.contains(":\\")
        || raw.starts_with("\\\\");

    if is_fixed {
        let mut p = PathBuf::from(crate::rules::expand_env_and_home(raw));
        if let Some(sub) = &rule.path_subdir {
            p = p.join(sub);
        }
        return Some(p);
    }

    let out = run_simple_cmd(raw).ok()?;
    let selected = if let Some(label) = &rule.path_label {
        let prefix = format!("{label}: ");
        out.lines()
            .rev()
            .find_map(|l| l.split_once(&prefix).map(|(_, after)| after.trim()))
            .map(String::from)?
    } else {
        out.lines().last()?.trim().to_string()
    };
    if selected.is_empty() {
        return None;
    }
    let mut p = PathBuf::from(selected);
    if let Some(sub) = &rule.path_subdir {
        p = p.join(sub);
    }
    Some(p)
}

fn check_global_guard(rule: &GlobalRule) -> Result<(), String> {
    let Some(check_cmd) = &rule.check else {
        return Ok(());
    };
    let out = run_simple_cmd(check_cmd)?;
    if let Some(req) = &rule.require
        && let Ok(re) = Regex::new(req)
        && !out.lines().any(|l| re.is_match(l.trim()))
    {
        return Err(rule
            .refuse_reason
            .clone()
            .unwrap_or_else(|| format!("check output did not match {req}")));
    }
    if let Some(refuse) = &rule.refuse
        && let Ok(re) = Regex::new(refuse)
        && out.lines().any(|l| re.is_match(l.trim()))
    {
        return Err(rule
            .refuse_reason
            .clone()
            .unwrap_or_else(|| format!("check output matched refuse pattern {refuse}")));
    }
    Ok(())
}

fn plan_global(rules: &RuleSet, opts: &PlanOptions, plan: &mut Plan) {
    for rule in &rules.global {
        if rule.kind == GlobalKind::Clear && !opts.include_clear {
            continue;
        }
        if !tool_exists(&rule.tool) {
            continue;
        }
        if let Err(reason) = check_global_guard(rule) {
            plan.refused.push(RefusedItem {
                category: "global".into(),
                path: rule.id.clone(),
                reason,
                size_bytes: 0,
            });
            continue;
        }
        let path = resolve_global_path(rule);
        if rule.delete_contents {
            let Some(ref p) = path else {
                continue;
            };
            if !p.exists() {
                continue;
            }
            if winfs::is_reparse_point(p) {
                plan.refused.push(RefusedItem {
                    category: "global".into(),
                    path: winfs::display_path(p),
                    reason: "global cache path is a symlink or junction".into(),
                    size_bytes: 0,
                });
                continue;
            }
            if let Some(found) = safety::find_refused_name(p, &rule.refuse_names) {
                plan.refused.push(RefusedItem {
                    category: "global".into(),
                    path: winfs::display_path(p),
                    reason: format!("contains protected file {found}"),
                    size_bytes: 0,
                });
                continue;
            }
            if let Some(nested) = safety::find_nested_git_repo(p) {
                plan.refused.push(RefusedItem {
                    category: "global".into(),
                    path: winfs::display_path(p),
                    reason: format!("contains nested Git repository at {}", nested.display()),
                    size_bytes: 0,
                });
                continue;
            }
        }
        let size_bytes = if rule.skip_size {
            0
        } else {
            path.as_ref()
                .filter(|p| p.exists())
                .map(|p| winfs::dir_size(p))
                .unwrap_or(0)
        };
        let action = if rule.delete_contents {
            format!(
                "delete contents of {}",
                path.as_ref()
                    .map(|p| winfs::display_path(p))
                    .unwrap_or_default()
            )
        } else {
            rule.clean.clone().unwrap_or_default()
        };
        plan.global_caches.push(GlobalItem {
            id: rule.id.clone(),
            tool: rule.tool.clone(),
            kind: rule.kind.clone(),
            path,
            size_bytes,
            action,
            delete_contents: rule.delete_contents,
            keep_names: rule.keep_names.clone(),
            refuse_names: rule.refuse_names.clone(),
            clean_cmd: rule.clean.clone(),
        });
    }
}

fn plan_temp(rules: &RuleSet, plan: &mut Plan) {
    let now = SystemTime::now();
    for rule in &rules.temp {
        let max_days = if rule.age == "cache" {
            rules.cache_max_age_days
        } else {
            rules.temp_max_age_days
        };
        let cutoff = now - Duration::from_secs(max_days * 86_400);
        for dir in crate::rules::expand_paths(&rule.path) {
            if !dir.is_dir() {
                continue;
            }
            let dry = winfs::clean_stale_entries(&dir, cutoff, false);
            if dry.removed_files > 0 {
                plan.temp_dirs.push(TempItem {
                    id: rule.id.clone(),
                    path: dir,
                    max_age_days: max_days,
                    files: dry.removed_files,
                    size_bytes: dry.freed_bytes,
                });
            }
        }
    }
}

/// Strictly scoped Antigravity brain cleanup:
/// Only targets `<brain-root>\<conv-id>\.system_generated\tasks\task-*.log`,
/// `<brain-root>\<conv-id>\.system_generated\steps\*\output.txt`, and
/// `<brain-root>\<conv-id>\scratch\*`. Never touches transcripts, artifacts, or memory.
fn plan_brain(rules: &RuleSet, plan: &mut Plan) {
    let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) else {
        return;
    };
    let brain_roots = [
        home.join(".gemini").join("antigravity").join("brain"),
        home.join(".gemini").join("antigravity-cli").join("brain"),
    ];
    let cutoff = SystemTime::now() - Duration::from_secs(rules.brain_max_age_days * 86_400);
    let log_min = rules.brain_log_min_size_mb * 1024 * 1024;
    let scratch_min = rules.brain_scratch_min_size_mb * 1024 * 1024;

    for root in brain_roots {
        let Ok(convs) = fs::read_dir(&root) else {
            continue;
        };
        for conv in convs.flatten() {
            let conv_dir = conv.path();
            if !conv_dir.is_dir() || winfs::is_reparse_point(&conv_dir) {
                continue;
            }

            // 1. .system_generated\tasks\task-*.log
            let tasks_dir = conv_dir.join(".system_generated").join("tasks");
            if let Ok(entries) = fs::read_dir(&tasks_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with("task-") && name.ends_with(".log") {
                        maybe_add_brain_file(&entry.path(), cutoff, log_min, "task-log", plan);
                    }
                }
            }

            // 2. .system_generated\steps\*\output.txt
            let steps_dir = conv_dir.join(".system_generated").join("steps");
            if let Ok(steps) = fs::read_dir(&steps_dir) {
                for step in steps.flatten() {
                    let out_file = step.path().join("output.txt");
                    if out_file.is_file() {
                        maybe_add_brain_file(&out_file, cutoff, log_min, "step-output", plan);
                    }
                }
            }

            // 3. <conv-id>\scratch\*
            let scratch_dir = conv_dir.join("scratch");
            if scratch_dir.is_dir() && !winfs::is_reparse_point(&scratch_dir) {
                scan_scratch_dir(&scratch_dir, cutoff, scratch_min, plan);
            }
        }
    }
}

/// Walks a conversation's `scratch` directory for stale large files while refusing any
/// subtree that contains a `.git` entry (directory or worktree pointer file), so cloned
/// repositories are never partially corrupted.
fn scan_scratch_dir(scratch_dir: &Path, cutoff: SystemTime, min_bytes: u64, plan: &mut Plan) {
    let mut stack = vec![scratch_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if fs::symlink_metadata(dir.join(".git")).is_ok() {
            plan.refused.push(RefusedItem {
                category: "brain".into(),
                path: winfs::display_path(&dir),
                reason: "contains Git repository".into(),
                size_bytes: 0,
            });
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if let Some(sub) = winfs::real_subdir(&entry, &ft) {
                stack.push(sub);
            } else if ft.is_file() && !ft.is_symlink() {
                maybe_add_brain_file(&entry.path(), cutoff, min_bytes, "scratch", plan);
            }
        }
    }
}

fn maybe_add_brain_file(
    path: &Path,
    cutoff: SystemTime,
    min_bytes: u64,
    kind: &str,
    plan: &mut Plan,
) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.len() < min_bytes {
        return;
    }
    let Ok(modified) = meta.modified() else {
        return;
    };
    if modified >= cutoff {
        return;
    }
    plan.brain_files.push(BrainFileItem {
        path: path.to_path_buf(),
        size_bytes: meta.len(),
        kind: kind.into(),
    });
}

/// Executes a previously computed `Plan`.
/// Re-verifies safety for every project cache immediately before deleting it (TOCTOU guard).
pub fn execute(plan: &Plan, rules: &RuleSet, include_active: bool) -> Report {
    let mut report = Report::default();
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\"));
    report.free_before_bytes = winfs::free_space(&home).ok();

    let procs = ProcSnapshot::capture().ok();

    // 1. Git worktrees
    for wt in &plan.worktrees {
        let _ = git::git_output(
            &wt.repo_root,
            &[
                "-c",
                "core.longpaths=true",
                "worktree",
                "remove",
                "--force",
                &wt.path.to_string_lossy(),
            ],
        );
        let outcome = winfs::remove_path(&wt.path, false);
        report.locked_skipped += outcome.locked_skipped;
        if outcome.ok() && !wt.path.exists() {
            let _ = git::git_output(&wt.repo_root, &["worktree", "prune"]);
            if let Some(branch) = &wt.branch {
                let _ = git::git_output(&wt.repo_root, &["branch", "-D", branch]);
            }
            report.worktrees_removed += 1;
        } else {
            report.errors.push(format!(
                "failed to remove worktree {}: {}",
                winfs::display_path(&wt.path),
                outcome
                    .error
                    .unwrap_or_else(|| "files may be locked".into())
            ));
        }
    }

    // 2. Orphaned worktrees
    for orphan in &plan.orphans {
        let outcome = winfs::remove_path(&orphan.path, false);
        report.locked_skipped += outcome.locked_skipped;
        if outcome.ok() && !orphan.path.exists() {
            report.orphans_removed += 1;
            report.estimated_freed_bytes += orphan.size_bytes.max(outcome.freed_bytes);
        } else {
            report.errors.push(format!(
                "failed to remove orphan {}: {}",
                winfs::display_path(&orphan.path),
                outcome
                    .error
                    .unwrap_or_else(|| "files may be locked".into())
            ));
        }
    }

    // 3. Standalone merged branches
    for br in &plan.branches {
        let (ok, _) = git::git_output(&br.repo_root, &["branch", "-D", &br.branch]);
        if ok {
            report.branches_deleted += 1;
        } else {
            report.errors.push(format!(
                "failed to delete branch {} in {}",
                br.branch, br.repo
            ));
        }
    }

    // 4. Project caches (re-verify safety right before deleting!)
    for cache in &plan.project_caches {
        let last_act = git::last_activity(&cache.repo_root);
        let verdict = safety::evaluate_project_cache(&safety::CacheCheck {
            repo_root: &cache.repo_root,
            cache_path: &cache.path,
            refuse_inside: &cache.refuse_inside,
            protect_patterns: &rules.protect,
            last_activity: last_act,
            quiet_hours: rules.quiet_hours,
            include_active,
            procs: procs.as_ref(),
        });
        if let SafetyVerdict::Refuse { reason } = verdict {
            report.skipped.push(format!(
                "skipped {}: {reason}",
                winfs::display_path(&cache.path)
            ));
            continue;
        }
        let outcome = winfs::remove_path(&cache.path, false);
        report.locked_skipped += outcome.locked_skipped;
        if outcome.ok() {
            report.caches_removed += 1;
            report.estimated_freed_bytes += cache.size_bytes.max(outcome.freed_bytes);
        } else {
            report.errors.push(format!(
                "failed to remove cache {}: {}",
                winfs::display_path(&cache.path),
                outcome.error.unwrap_or_default()
            ));
        }
    }

    // 5. Global caches
    for g in &plan.global_caches {
        if g.delete_contents {
            let Some(ref p) = g.path else { continue };
            let outcome = winfs::remove_path(p, true);
            report.locked_skipped += outcome.locked_skipped;
            if outcome.ok() {
                report.global_ran += 1;
                report.estimated_freed_bytes += outcome.freed_bytes;
            } else {
                report
                    .errors
                    .push(format!("global rule {} failed: {:?}", g.id, outcome.error));
            }
        } else if let Some(cmd) = &g.clean_cmd {
            match run_simple_cmd(cmd) {
                Ok(_) => report.global_ran += 1,
                Err(e) => report
                    .errors
                    .push(format!("global rule {} failed: {e}", g.id)),
            }
        }
    }

    // 6. Temp & stale dev caches
    for t in &plan.temp_dirs {
        let cutoff = SystemTime::now() - Duration::from_secs(t.max_age_days * 86_400);
        let outcome = winfs::clean_stale_entries(&t.path, cutoff, true);
        report.temp_files_removed += outcome.removed_files;
        report.locked_skipped += outcome.locked_skipped;
        report.estimated_freed_bytes += outcome.freed_bytes;
    }

    // 7. Antigravity brain logs
    for bf in &plan.brain_files {
        let outcome = winfs::remove_path(&bf.path, false);
        report.locked_skipped += outcome.locked_skipped;
        if outcome.ok() {
            report.brain_files_removed += 1;
            report.estimated_freed_bytes += bf.size_bytes.max(outcome.freed_bytes);
        } else {
            report.errors.push(format!(
                "failed to remove brain file {}: {}",
                winfs::display_path(&bf.path),
                outcome.error.unwrap_or_default()
            ));
        }
    }

    report.free_after_bytes = winfs::free_space(&home).ok();
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_scratch_dir_refuses_git_repos_and_selects_regular_files() {
        let tmp = tempfile::tempdir().unwrap();
        let scratch = tmp.path().join("scratch");

        // Regular stale large file should be selected.
        let dump = scratch.join("dump.bin");
        fs::create_dir_all(&scratch).unwrap();
        fs::write(&dump, vec![0u8; 64]).unwrap();

        // Subtree with .git directory must be refused entirely.
        let repo = scratch.join("repo");
        let pack_dir = repo.join(".git").join("objects").join("pack");
        fs::create_dir_all(&pack_dir).unwrap();
        fs::write(pack_dir.join("big.pack"), vec![0u8; 128]).unwrap();

        // Subtree with .git file (worktree pointer) must also be refused.
        let wt = scratch.join("wt");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), b"gitdir: ../.git/worktrees/wt").unwrap();
        fs::write(wt.join("artifact.bin"), vec![0u8; 128]).unwrap();

        let future_cutoff = SystemTime::now() + Duration::from_secs(60);
        let mut plan = Plan::default();
        scan_scratch_dir(&scratch, future_cutoff, 16, &mut plan);

        assert_eq!(plan.brain_files.len(), 1);
        assert_eq!(plan.brain_files[0].path, dump);
        assert_eq!(plan.refused.len(), 2);
        assert!(plan.refused.iter().all(|r| r.category == "brain"));
        assert!(
            plan.refused
                .iter()
                .all(|r| r.reason == "contains Git repository")
        );
    }
}
