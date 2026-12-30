//! Rule loading and merging from embedded `rules/default.toml` plus optional user TOML overrides.
//!
//! Merging semantics match `plonge`:
//! - Scalar thresholds override defaults when present.
//! - `names`, `skip`, and `protect` append to defaults (deduplicated).
//! - `beside` and `refuse_inside` replace the default entry for that directory name.
//! - `global` and `temp` rules replace a default rule with the same `id`, or append new ones.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_RULES_TOML: &str = include_str!("../rules/default.toml");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GlobalKind {
    Prune,
    Clear,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalRule {
    pub id: String,
    pub tool: String,
    pub path: String,
    #[serde(default)]
    pub path_env: Option<String>,
    #[serde(default)]
    pub path_label: Option<String>,
    #[serde(default)]
    pub path_subdir: Option<String>,
    #[serde(default)]
    pub clean: Option<String>,
    pub kind: GlobalKind,
    #[serde(default)]
    pub delete_contents: bool,
    #[serde(default)]
    pub keep_names: Vec<String>,
    #[serde(default)]
    pub refuse_names: Vec<String>,
    #[serde(default)]
    pub check: Option<String>,
    #[serde(default)]
    pub require: Option<String>,
    #[serde(default)]
    pub refuse: Option<String>,
    #[serde(default)]
    pub refuse_reason: Option<String>,
    /// Skip measuring the directory size at `path` (e.g. for recursive sweep roots like ~/source).
    #[serde(default)]
    pub skip_size: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TempRule {
    pub id: String,
    pub path: String,
    /// Either "temp" (uses `temp_max_age_days`) or "cache" (uses `cache_max_age_days`).
    #[serde(default = "default_temp_age")]
    pub age: String,
}

fn default_temp_age() -> String {
    "temp".to_string()
}

/// Complete, merged cleanup configuration used by the engine.
#[derive(Debug, Clone)]
pub struct RuleSet {
    pub quiet_hours: u64,
    pub orphan_worktree_age_hours: u64,
    pub flight_max_age_hours: u64,
    pub new_branch_min_age_hours: u64,
    pub temp_max_age_days: u64,
    pub cache_max_age_days: u64,
    pub brain_max_age_days: u64,
    pub brain_log_min_size_mb: u64,
    pub brain_scratch_min_size_mb: u64,
    pub skip: Vec<String>,
    pub protect: Vec<String>,
    pub names: Vec<String>,
    pub beside: BTreeMap<String, Vec<String>>,
    pub refuse_inside: BTreeMap<String, Vec<String>>,
    pub global: Vec<GlobalRule>,
    pub temp: Vec<TempRule>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialRuleFile {
    quiet_hours: Option<u64>,
    orphan_worktree_age_hours: Option<u64>,
    flight_max_age_hours: Option<u64>,
    new_branch_min_age_hours: Option<u64>,
    temp_max_age_days: Option<u64>,
    cache_max_age_days: Option<u64>,
    brain_max_age_days: Option<u64>,
    brain_log_min_size_mb: Option<u64>,
    brain_scratch_min_size_mb: Option<u64>,
    #[serde(default)]
    skip: Vec<String>,
    #[serde(default)]
    protect: Vec<String>,
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    beside: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    refuse_inside: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    global: Vec<GlobalRule>,
    #[serde(default)]
    temp: Vec<TempRule>,
}

/// Default user config location: `%APPDATA%\dev-cleanup\rules.toml`.
pub fn default_user_config_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|d| d.join("dev-cleanup").join("rules.toml"))
}

/// Loads built-in defaults and overlays an optional user TOML config file.
/// A missing default user config file is silently ignored; an explicitly specified
/// missing path returns an error.
pub fn load_rules(explicit_config: Option<&Path>) -> Result<RuleSet, String> {
    let base: PartialRuleFile =
        toml::from_str(DEFAULT_RULES_TOML).map_err(|e| format!("invalid embedded rules: {e}"))?;

    let mut rules = RuleSet {
        quiet_hours: base.quiet_hours.unwrap_or(24),
        orphan_worktree_age_hours: base.orphan_worktree_age_hours.unwrap_or(24),
        flight_max_age_hours: base.flight_max_age_hours.unwrap_or(24),
        new_branch_min_age_hours: base.new_branch_min_age_hours.unwrap_or(24),
        temp_max_age_days: base.temp_max_age_days.unwrap_or(7),
        cache_max_age_days: base.cache_max_age_days.unwrap_or(14),
        brain_max_age_days: base.brain_max_age_days.unwrap_or(7),
        brain_log_min_size_mb: base.brain_log_min_size_mb.unwrap_or(1),
        brain_scratch_min_size_mb: base.brain_scratch_min_size_mb.unwrap_or(10),
        skip: base.skip,
        protect: base.protect,
        names: base.names,
        beside: base.beside,
        refuse_inside: base.refuse_inside,
        global: base.global,
        temp: base.temp,
    };

    let overlay_path = match explicit_config {
        Some(p) => {
            if !p.exists() {
                return Err(format!("config file not found: {}", p.display()));
            }
            Some(p.to_path_buf())
        }
        None => default_user_config_path().filter(|p| p.exists()),
    };

    if let Some(path) = overlay_path {
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let user: PartialRuleFile =
            toml::from_str(&raw).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
        merge_overlay(&mut rules, user);
    }

    Ok(rules)
}

fn merge_overlay(rules: &mut RuleSet, user: PartialRuleFile) {
    if let Some(v) = user.quiet_hours {
        rules.quiet_hours = v;
    }
    if let Some(v) = user.orphan_worktree_age_hours {
        rules.orphan_worktree_age_hours = v;
    }
    if let Some(v) = user.flight_max_age_hours {
        rules.flight_max_age_hours = v;
    }
    if let Some(v) = user.new_branch_min_age_hours {
        rules.new_branch_min_age_hours = v;
    }
    if let Some(v) = user.temp_max_age_days {
        rules.temp_max_age_days = v;
    }
    if let Some(v) = user.cache_max_age_days {
        rules.cache_max_age_days = v;
    }
    if let Some(v) = user.brain_max_age_days {
        rules.brain_max_age_days = v;
    }
    if let Some(v) = user.brain_log_min_size_mb {
        rules.brain_log_min_size_mb = v;
    }
    if let Some(v) = user.brain_scratch_min_size_mb {
        rules.brain_scratch_min_size_mb = v;
    }

    append_unique(&mut rules.skip, user.skip);
    append_unique(&mut rules.names, user.names);
    rules.protect.extend(user.protect);

    for (k, v) in user.beside {
        rules.beside.insert(k, v);
    }
    for (k, v) in user.refuse_inside {
        rules.refuse_inside.insert(k, v);
    }
    for g in user.global {
        if let Some(pos) = rules.global.iter().position(|existing| existing.id == g.id) {
            rules.global[pos] = g;
        } else {
            rules.global.push(g);
        }
    }
    for t in user.temp {
        if let Some(pos) = rules.temp.iter().position(|existing| existing.id == t.id) {
            rules.temp[pos] = t;
        } else {
            rules.temp.push(t);
        }
    }
}

fn append_unique(target: &mut Vec<String>, extra: Vec<String>) {
    let mut seen: BTreeSet<String> = target.iter().cloned().collect();
    for item in extra {
        if seen.insert(item.clone()) {
            target.push(item);
        }
    }
}

/// Expands `~`, `%VAR%` environment placeholders, and returns matching directories
/// (supporting simple `*` wildcards in the final path component, e.g. `%LOCALAPPDATA%\*-updater`).
pub fn expand_paths(template: &str) -> Vec<PathBuf> {
    let expanded = expand_env_and_home(template);
    let path = PathBuf::from(&expanded);

    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return if path.exists() { vec![path] } else { vec![] };
    };
    if !file_name.contains('*') && !file_name.contains('?') {
        return vec![path];
    }

    let Some(parent) = path.parent() else {
        return vec![];
    };
    let Ok(glob) = globset::GlobBuilder::new(file_name)
        .case_insensitive(cfg!(windows))
        .build()
        .map(|g| g.compile_matcher())
    else {
        return vec![];
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return vec![];
    };
    entries
        .flatten()
        .filter(|e| glob.is_match(e.file_name()))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect()
}

/// Expands leading `~` and Windows `%ENV%` variables in a path or command string.
pub fn expand_env_and_home(input: &str) -> String {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();

    let mut out = if let Some(rest) = input
        .strip_prefix("~/")
        .or_else(|| input.strip_prefix("~\\"))
    {
        format!("{home}\\{rest}")
    } else if input == "~" {
        home.clone()
    } else {
        input.to_string()
    };

    // Expand occurrences of " ~/" or " ~\" inside commands.
    if !home.is_empty() {
        out = out.replace(" ~/", &format!(" {home}\\"));
    }

    // Expand %VAR% tokens.
    let mut result = String::with_capacity(out.len());
    let bytes = out.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(end) = out[i + 1..].find('%')
        {
            let var_name = &out[i + 1..i + 1 + end];
            if !var_name.is_empty()
                && var_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                && let Ok(val) = std::env::var(var_name)
            {
                result.push_str(&val);
                i = i + 1 + end + 1;
                continue;
            }
        }
        let ch = out[i..].chars().next().unwrap();
        result.push(ch);
        i += ch.len_utf8();
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_default_rules_parse() {
        let rules = load_rules(None).unwrap();
        assert!(rules.names.contains(&"node_modules".to_string()));
        assert!(rules.names.contains(&"target".to_string()));
        assert!(rules.beside.contains_key("target"));
        assert!(rules.global.iter().any(|g| g.id == "uv"));
        assert!(rules.global.iter().any(|g| g.id == "cargo-sweep-source"));
        assert!(rules.temp.iter().any(|t| t.id == "local-temp"));
    }

    #[test]
    fn env_and_home_expansion() {
        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default();
        if !home.is_empty() {
            assert_eq!(expand_env_and_home("~/source"), format!("{home}\\source"));
        }
        assert_eq!(
            expand_env_and_home("%PATH%").is_empty(),
            std::env::var("PATH").unwrap_or_default().is_empty()
        );
    }
}
