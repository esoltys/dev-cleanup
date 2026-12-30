# CI

| Workflow | Trigger | What it runs |
| --- | --- | --- |
| `ci.yml` | PRs and pushes to `main` | Scope gate (`scripts/ci-should-run.sh`), then `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` on `windows-latest`. Dependabot PRs also run `cargo build --release`. |
| `audit.yml` | Weekly (Mon 09:00 UTC) + manual | `rustsec/audit-check` for Rust dependency advisories. |
| `codeql.yml` | Push to `main`, weekly + manual | CodeQL advanced analysis for `rust` and `actions`. |
| `release.yml` | Tags `v*` + manual | Builds release binary on `windows-latest`, zips binary + docs with SHA256 checksum, and publishes a GitHub Release with generated notes. |

## Running locally

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```
