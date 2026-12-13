# ADR 0001: Rust workspace layout and re-declared CLI config types

**Status:** accepted · 2026-06-12

## Decision

- The desktop app and server live in a single Cargo workspace layered as
  `hyprlayer-models` (dependency-light shared contracts) → `hyprlayer-core`
  (all application logic behind the `HyprlayerRuntime` facade) → `hyprlayer-server`
  (the standalone runtime process, ADR-0009), paired with the GPUI desktop client
  `hyprlayer-client → hyprlayer-ui → hyprlayer-desktop` (ADR-0013).
- Enforcement is local (no CI by design — releases are built on the release Mac
  via `cargo xtask release`): the compile gate runs `cargo fmt --all --check`,
  `cargo clippy --workspace --all-targets --features hyprlayer-e2e/gpui -- -D warnings`,
  and `cargo xtask lint`, and `cargo xtask gate` runs the E2E scenarios with
  `cargo nextest run -p hyprlayer-e2e`. The E2E scenarios are the only Rust tests
  the repository keeps.
- The hyprlayer CLI's config types (schema v4) are **re-declared** in
  `hyprlayer-core/src/config/types.rs`, not imported: the CLI is a binary-only crate
  (no `lib.rs`) and drags clap/dialoguer/vendored-OpenSSL. The E2E sandboxes are seeded from a
  released CLI's own config, so upstream drift breaks the scenarios that read it, and a version
  peek fails loudly on schema > 4.

## Consequences

- Core logic runs headless: the E2E scenarios drive the real `hyprlayer-server`
  (macOS and Linux locally; Windows on the test host).
- When upstream extracts a `hyprlayer-types` crate, `config/types.rs` is drop-in replaceable.
