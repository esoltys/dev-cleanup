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

## Reference Timings (Windows, 20 repos under `~/source`)

| Phase | Before single-pass | After single-pass |
| --- | --- | --- |
| `caches` | 15.63s | 11.74s (-25%) |
| `global` | 28.53s | 17.01s (-40%) |
