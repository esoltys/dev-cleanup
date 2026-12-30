# Architecture

`dev-cleanup` is structured as a thin CLI over a two-phase cleanup engine:

1. **`rules`**: Loads embedded `rules/default.toml` and merges optional user overrides from `%APPDATA%\dev-cleanup\rules.toml` (or `--config`).
2. **`winfs`**: Encapsulates Windows extended-length paths (`\\?\`), NTFS reparse-point/junction safety, read-only attribute clearing, locked-file tolerance, and `GetDiskFreeSpaceExW` free-space queries.
3. **`procs`**: Snapshots active processes via `CreateToolhelp32Snapshot` + `QueryFullProcessImageNameW`. Fails closed when unavailable.
4. **`git`**: Discovers repos under configured roots, evaluates worktree/branch staleness (direct ancestor, squash-merge, GitHub PR via `gh`, stale flight builds), finds orphaned worktree dirs, and verifies cache ignored/untracked status.
5. **`safety`**: Single authority returning `Allow` or `Refuse { reason }` based on checkout protection marks/patterns, process usage, quiet window, Git status, nested `.git` detection, and `refuse_inside` / `refuse_names`.
6. **`engine`**: `plan()` classifies every candidate without deleting anything. `execute()` re-verifies safety for every project cache immediately before removal (TOCTOU guard) and aggregates errors without halting early.
