# Backstage for Windows

The Rust workspace targets Windows 11 24H2 or later on x64 and ARM64. The Windows build plan is in [the repository research docs](../docs/research/windows-build-plan.md).

Run package checks from this directory.

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
```

In a Windows EWDK shell, select the build target for the matching MSVC tools, then add and build the Rust target with rustup and Cargo.

```powershell
rustup target add aarch64-pc-windows-msvc x86_64-pc-windows-msvc
cargo build --workspace --locked --target aarch64-pc-windows-msvc
cargo build --workspace --locked --target x86_64-pc-windows-msvc
```
