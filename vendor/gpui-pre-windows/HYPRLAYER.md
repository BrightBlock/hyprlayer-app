`gpui-pre-windows` 0.3.14 as published on crates.io (`.crate` SHA-256 `8badbaa4129a88e4d2fdaa1615fc61b2a59d4ebb2ac36e5de51f75598f0dd992`, the checksum `Cargo.lock` held for it), wired in by `[patch.crates-io]` in the workspace `Cargo.toml`.

One change, `vendor/patches/gpui-pre-windows/build.rs.patch`: on a non-Windows host building a Windows release, `build.rs` copies `prebuilt/shaders_bytes.rs` into `OUT_DIR`, and refuses to build when any `src/*.hlsl` differs from its copy in `prebuilt/`. A Windows host still runs `fxc.exe` as upstream does.

Why: upstream compiles its HLSL with `fxc.exe` only on a Windows host, so the cargo-xwin container could not build a Windows release (ADR-0013).

`prebuilt/shaders_bytes.rs` is fxc 10.0.26100.7705's output on the Windows test host, SHA-256 `8724ed494ac93171bcb81a3e6be21b348c055c3d203aeef68fc8d12d3a4edb32`. On a `gpui-pre` bump, replace this copy with the new crate, reapply the patch and build. If the guard fails, run `scripts/regen-shaders.sh vendor/gpui-pre-windows`.

Drop this copy once upstream builds a Windows release on a non-Windows host.
