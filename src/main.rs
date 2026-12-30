mod engine;
mod git;
mod notify;
mod procs;
mod rules;
mod safety;
mod winfs;

use clap::{Parser, Subcommand};
use engine::PlanOptions;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "dev-cleanup",
    version,
    about = "Safe, rule-driven Windows developer cleanup tool"
)]
struct Cli {
    /// Optional path to a custom rules TOML overlay.
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Output JSON instead of human-readable text.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Scan repositories, global caches, temp dirs, and brain logs (read-only).
    Scan(TargetArgs),

    /// Preview or apply cleanup actions (dry-run by default unless --apply is passed).
    Clean {
        #[command(flatten)]
        targets: TargetArgs,

        /// Actually delete selected items and run cleanup commands.
        #[arg(long)]
        apply: bool,

        /// Send a toast notification when finished (requires `toasty` on PATH).
        #[arg(long)]
        notify: bool,
    },

    /// Protect a Git checkout from project cache deletion.
    Protect {
        /// Path to the repository checkout.
        path: PathBuf,

        /// Optional note explaining why this checkout is protected.
        #[arg(long, default_value = "protected checkout")]
        note: String,
    },

    /// Remove the protection mark from a Git checkout.
    Unprotect {
        /// Path to the repository checkout.
        path: PathBuf,
    },

    /// Print free space on the volume hosting your home directory.
    Disk {
        /// Warn only when free space is below this threshold in GiB (exits 0).
        #[arg(long)]
        warn_below_gib: Option<f64>,
    },
}

#[derive(clap::Args, Clone)]
struct TargetArgs {
    /// Repository or workspace root to scan (defaults to ~/source). Repeatable.
    #[arg(long = "root")]
    roots: Vec<PathBuf>,

    /// Include project caches even if the repo was active recently.
    #[arg(long)]
    include_active: bool,

    /// Include `clear` global rules (may force re-downloads).
    #[arg(long)]
    include_clear: bool,

    /// Skip project cache scanning.
    #[arg(long)]
    skip_caches: bool,

    /// Skip global tool cache rules.
    #[arg(long)]
    skip_global: bool,

    /// Skip Windows temp & stale cache directories.
    #[arg(long)]
    skip_temp: bool,

    /// Skip Antigravity brain log cleanup.
    #[arg(long)]
    skip_brain: bool,

    /// Skip Git worktree/branch/orphan cleanup.
    #[arg(long)]
    skip_git: bool,

    /// Skip GitHub PR lookup via `gh` when evaluating branches.
    #[arg(long)]
    offline: bool,

    /// Minimum project cache size in MiB to include.
    #[arg(long, default_value_t = 0)]
    min_size_mb: u64,
}

impl TargetArgs {
    fn to_options(&self) -> PlanOptions {
        let mut roots = self.roots.clone();
        if roots.is_empty()
            && let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from)
        {
            roots.push(home.join("source"));
        }
        PlanOptions {
            roots,
            include_active: self.include_active,
            include_caches: !self.skip_caches,
            include_global: !self.skip_global,
            include_clear: self.include_clear,
            include_temp: !self.skip_temp,
            include_brain: !self.skip_brain,
            include_git: !self.skip_git,
            check_github_prs: !self.offline,
            min_size_bytes: self.min_size_mb.saturating_mul(1024 * 1024),
        }
    }
}

fn fmt_bytes(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else if mb >= 0.1 {
        format!("{mb:.1} MB")
    } else {
        format!("{} KB", (bytes as f64 / 1024.0).round() as u64)
    }
}

fn print_plan(plan: &engine::Plan, dry_run: bool) {
    let heading = if dry_run {
        "DRY RUN PLAN"
    } else {
        "SCAN REPORT"
    };
    println!(
        "=== dev-cleanup {heading} ({} repos scanned) ===",
        plan.repos_scanned
    );

    if !plan.worktrees.is_empty() {
        println!("\nStale worktrees ({}):", plan.worktrees.len());
        for wt in &plan.worktrees {
            let label = wt
                .branch
                .as_deref()
                .or(wt.detached_head.as_deref().map(|h| &h[..h.len().min(7)]))
                .unwrap_or("detached");
            println!(
                "  [-] {} [{label}] ({})",
                winfs::display_path(&wt.path),
                wt.reason
            );
        }
    }

    if !plan.orphans.is_empty() {
        println!("\nOrphaned worktree dirs ({}):", plan.orphans.len());
        for o in &plan.orphans {
            println!(
                "  [-] {} ({}, {})",
                winfs::display_path(&o.path),
                fmt_bytes(o.size_bytes),
                o.reason
            );
        }
    }

    if !plan.branches.is_empty() {
        println!("\nStale local branches ({}):", plan.branches.len());
        for br in &plan.branches {
            println!("  [-] {} [{}] ({})", br.repo, br.branch, br.reason);
        }
    }

    if !plan.project_caches.is_empty() {
        println!("\nProject caches ({}):", plan.project_caches.len());
        for c in &plan.project_caches {
            println!(
                "  [-] {} ({}, rule: {})",
                winfs::display_path(&c.path),
                fmt_bytes(c.size_bytes),
                c.rule
            );
        }
    }

    if !plan.global_caches.is_empty() {
        println!("\nGlobal rules ({}):", plan.global_caches.len());
        for g in &plan.global_caches {
            let size = if g.size_bytes > 0 {
                format!(" ({} whole cache)", fmt_bytes(g.size_bytes))
            } else {
                String::new()
            };
            println!("  [-] {} [{:?}]{size} -> {}", g.id, g.kind, g.action);
        }
    }

    if !plan.temp_dirs.is_empty() {
        println!("\nTemp & stale cache dirs ({}):", plan.temp_dirs.len());
        for t in &plan.temp_dirs {
            println!(
                "  [-] {} ({} file(s), {}, >{}d)",
                winfs::display_path(&t.path),
                t.files,
                fmt_bytes(t.size_bytes),
                t.max_age_days
            );
        }
    }

    if !plan.brain_files.is_empty() {
        let total: u64 = plan.brain_files.iter().map(|b| b.size_bytes).sum();
        println!(
            "\nAntigravity brain logs ({} file(s), {}):",
            plan.brain_files.len(),
            fmt_bytes(total)
        );
        for b in &plan.brain_files {
            println!(
                "  [-] {} ({}, {})",
                winfs::display_path(&b.path),
                fmt_bytes(b.size_bytes),
                b.kind
            );
        }
    }

    if !plan.refused.is_empty() {
        println!("\nRefused / kept ({}):", plan.refused.len());
        for r in &plan.refused {
            let sz = if r.size_bytes > 0 {
                format!(" [{}]", fmt_bytes(r.size_bytes))
            } else {
                String::new()
            };
            println!("  [~] ({}) {}{sz}: {}", r.category, r.path, r.reason);
        }
    }

    for w in &plan.warnings {
        eprintln!("warning: {w}");
    }

    println!(
        "\nEstimated reclaimable (excluding whole-cache global rules): {}",
        fmt_bytes(plan.estimated_bytes())
    );
}

fn format_toast_message(report: &engine::Report) -> String {
    let freed = fmt_bytes(report.estimated_freed_bytes);
    if report.errors.is_empty() {
        format!(
            "Recovered {freed} ({} worktrees, {} orphans, {} branches, {} caches, {} temp files).",
            report.worktrees_removed,
            report.orphans_removed,
            report.branches_deleted,
            report.caches_removed,
            report.temp_files_removed,
        )
    } else {
        format!(
            "Recovered {freed} with {} error(s). See %LOCALAPPDATA%\\dev-cleanup\\logs.",
            report.errors.len()
        )
    }
}

fn main() {
    let cli = Cli::parse();
    let rules = match rules::load_rules(cli.config.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };

    match cli.command {
        Commands::Scan(targets) => {
            let opts = targets.to_options();
            let plan = engine::plan(&rules, &opts);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&plan).unwrap());
            } else {
                print_plan(&plan, false);
            }
        }
        Commands::Clean {
            targets,
            apply,
            notify,
        } => {
            let opts = targets.to_options();
            let plan = engine::plan(&rules, &opts);
            if !apply {
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&plan).unwrap());
                } else {
                    print_plan(&plan, true);
                    println!("\nRe-run with --apply to execute.");
                }
                return;
            }
            let report = engine::execute(&plan, &rules, opts.include_active);
            let summary = report.summary();
            let log_result = notify::write_run_log(&report);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            } else {
                println!("{summary}");
                if let (Some(before), Some(after)) =
                    (report.free_before_bytes, report.free_after_bytes)
                {
                    let delta = after as i128 - before as i128;
                    println!(
                        "Volume free space: {} -> {} (delta {:+} MB)",
                        fmt_bytes(before),
                        fmt_bytes(after),
                        delta / (1024 * 1024)
                    );
                }
                match &log_result {
                    Ok(p) => println!("Log written to {}", winfs::display_path(p)),
                    Err(e) => eprintln!("warning: failed to write run log: {e}"),
                }
                for s in &report.skipped {
                    println!("  [~] {s}");
                }
                for e in &report.errors {
                    eprintln!("  [!] {e}");
                }
            }
            if notify {
                notify::send_toast("Dev Cleanup", &format_toast_message(&report));
            }
            if !report.errors.is_empty() {
                std::process::exit(1);
            }
        }
        Commands::Protect { path, note } => {
            let Some(root) = git::repo_root(&path) else {
                eprintln!("error: not a git repository: {}", path.display());
                std::process::exit(1);
            };
            match safety::write_protect_mark(&root, &note) {
                Ok(mark) => println!(
                    "Protected {}: mark at {}",
                    winfs::display_path(&root),
                    winfs::display_path(&mark)
                ),
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Unprotect { path } => {
            let Some(root) = git::repo_root(&path) else {
                eprintln!("error: not a git repository: {}", path.display());
                std::process::exit(1);
            };
            match safety::remove_protect_mark(&root) {
                Ok(true) => println!("Unprotected {}", winfs::display_path(&root)),
                Ok(false) => println!("No protection mark on {}", winfs::display_path(&root)),
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Disk { warn_below_gib } => {
            let home = std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\"));
            match winfs::free_space(&home) {
                Ok(free) => {
                    let gib = free as f64 / (1024.0 * 1024.0 * 1024.0);
                    if let Some(threshold) = warn_below_gib {
                        if gib < threshold {
                            println!(
                                "Warning: only {gib:.1} GiB free on {} (threshold {threshold:.1} GiB)",
                                winfs::display_path(&home)
                            );
                        }
                    } else if cli.json {
                        println!(
                            "{}",
                            serde_json::json!({ "path": winfs::display_path(&home), "free_bytes": free, "free_gib": gib })
                        );
                    } else {
                        println!("{gib:.1} GiB free on {}", winfs::display_path(&home));
                    }
                }
                Err(e) => {
                    eprintln!("error: cannot read free space: {e}");
                    if warn_below_gib.is_none() {
                        std::process::exit(1);
                    }
                }
            }
        }
    }
}
