# dev-cleanup

Safe, rule-driven Windows developer cleanup tool combining Git worktree/branch hygiene with strict cache safety guards (Git ignored/untracked checks, quiet windows, nested-repo refusal, and process-in-use detection).

## Product Scope

A single Rust CLI binary (`dev-cleanup.exe`) designed for Windows that replaces fragmented PowerShell cleanup scripts and scheduled tasks with one unified, dry-run-first engine:

- Stale Git worktrees, orphaned worktree directories, and merged/stale branches (direct ancestor, squash-merge, GitHub PR via `gh`, stale flight builds)
- Project caches (`node_modules`, `target`, `.venv`, `bin`, `obj`, etc.) with quiet-window, Git ignored/untracked, nested-`.git`, `refuse_inside`, checkout protection, and Windows process-in-use guards
- Global tool caches (`uv`, `cargo-sweep`, `pnpm`, `npm`, `bun`, `pip`, `cargo` registry, `dotnet nuget`, `go`)
- Windows temp/stale cache directories (`%LOCALAPPDATA%\Temp`, `CrashDumps`, `D3DSCache`, `*-updater`, `sccache`, etc.)
- Strictly scoped Antigravity brain log cleanup (task logs, step outputs, conversation scratch files only — never transcripts, artifacts, or memory)

## Project Structure

- `rules/default.toml` — embedded default cleanup rules (overridden/extended via `%APPDATA%\dev-cleanup\rules.toml` or `--config`)
- `src/main.rs` — thin CLI (`scan`, `clean`, `protect`, `unprotect`, `disk`), JSON output, optional `toasty` notification
- `src/engine.rs` — two-phase `plan()` → `execute()` orchestrator with TOCTOU re-verification
- `src/rules.rs` — TOML rule schema, merging, and `%VAR%` / `~` / glob expansion
- `src/safety.rs` — checkout protection marks (`.git/dev-cleanup-protect`; also honors `.git/plonge-protect`), quiet window, nested `.git` refusal, `refuse_inside` / `refuse_names`
- `src/git.rs` — repository discovery, worktree/branch verdicts, orphan dir detection, Git cache checks
- `src/procs.rs` — Windows process snapshot (`CreateToolhelp32Snapshot` + `QueryFullProcessImageNameW`)
- `src/winfs.rs` — `\\?\` extended-length paths, reparse-point/junction-safe sizing & deletion, `GetDiskFreeSpaceExW`

## Package Manager

- Cargo (`Cargo.toml` / `Cargo.lock`), Rust edition 2024. No JavaScript toolchain.

## Quick Start Commands

```powershell
cargo build --release
cargo run -- scan --offline
cargo run -- clean --apply --notify
cargo run -- disk
cargo run -- protect <path> --note "why"
```

## Testing

```powershell
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

## Architecture Invariants

- Never descend into NTFS junctions or symlinks during sizing, scanning, or deletion (`winfs::is_reparse_point`).
- Never delete filesystem roots or UNC share roots (`winfs::is_root_path`).
- Deletion of a nonexistent path is a successful no-op.
- Project cache deletion fails closed if process inspection fails or if checkout protection matches.
- `execute()` always re-runs `safety::evaluate_project_cache()` immediately before deleting a project cache (TOCTOU guard).
- Antigravity brain cleanup only targets `<brain-root>\<conv-id>\.system_generated\tasks\task-*.log`, `<brain-root>\<conv-id>\.system_generated\steps\*\output.txt`, and `<brain-root>\<conv-id>\scratch\*`.

## Dependency Updates

- Weekly Dependabot updates for `cargo` and `github-actions` (`.github/dependabot.yml`).

## Development Workflow

- Use feature branches and pull requests (squash merges, auto-delete merged branches).
- Priority (`P1`–`P4`) and Status (`Todo`, `In Progress`, `Done`, `Parked`) live on the GitHub Project board, never as labels.
- See [docs/ISSUES_AND_PRS.md](docs/ISSUES_AND_PRS.md) and [docs/ISSUE_PRIORITY.md](docs/ISSUE_PRIORITY.md).
