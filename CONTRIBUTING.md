# Contributing

Thanks for helping improve `dev-cleanup`!

## Prerequisites

- Windows 10/11
- Rust (edition 2024) with `rustfmt` and `clippy`
- Git

## Setup

Clone the repository and enable the repo's pre-commit formatting hook:

```sh
sh scripts/install-git-hooks.sh
```

(On Windows, run this with Git Bash if plain `sh` is not on your `PATH`.)

## Local Checks

Before opening a pull request, run the same checks CI enforces:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

For live testing against real repositories, always start with a read-only scan:

```powershell
cargo run --release -- scan --offline
```

For more details on verification, see [docs/TESTING.md](docs/TESTING.md).

## Pull Requests

- Work on a feature branch and open a PR against `main`.
- Keep changes focused and include unit tests for new rules or safety guards.
- Follow the conventions in [docs/ISSUES_AND_PRS.md](docs/ISSUES_AND_PRS.md).
- Pull requests are squash-merged once `scope` and `check` pass.
