# dev-cleanup

Safe, rule-driven Windows developer cleanup tool combining Git worktree/branch hygiene with strict cache safety guards (Git ignored/untracked checks, quiet windows, nested-repo refusal, and process-in-use detection).

## Build & Run

```powershell
cargo build --release
.\target\release\dev-cleanup.exe scan
.\target\release\dev-cleanup.exe clean            # dry-run
.\target\release\dev-cleanup.exe clean --apply    # delete selected items
.\target\release\dev-cleanup.exe disk
.\target\release\dev-cleanup.exe protect C:\path\to\repo --note "service checkout"
```

## Configuration

Built-in rules are embedded from [rules/default.toml](rules/default.toml). To override or extend them, create `%APPDATA%\dev-cleanup\rules.toml` (or pass `--config <path>`). See [rules/example.toml](rules/example.toml) for a commented starter file and merging rules.

## Documentation

- [Architecture](docs/ARCHITECTURE.md)
- [Testing](docs/TESTING.md)
- [CI](docs/CI.md)
- [Issues & PRs](docs/ISSUES_AND_PRS.md)
- [Issue Priority & Status](docs/ISSUE_PRIORITY.md)
- [Troubleshooting](docs/TROUBLESHOOTING.md)

## License

MIT License — see [LICENSE](LICENSE).
