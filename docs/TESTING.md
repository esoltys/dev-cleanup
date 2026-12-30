# Testing

Run the unit test suite, formatter check, and lints locally:

```powershell
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

For safe live verification against real repositories, always start with a read-only scan:

```powershell
cargo run --release -- scan --offline
```
