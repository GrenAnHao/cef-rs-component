# cef-rs-component

A **Windows x64** UI-framework-agnostic [CEF](https://bitbucket.org/chromiumembedded/cef) (`156.0.31`) component scaffold in Rust, with explicit ownership boundaries, zero UI-toolkit dependencies, and multi-mode rendering capture.

- **Offscreen D3D11 zero-copy (`Offscreen`):** Captures Chromium textures via `OnAcceleratedPaint` (`IDXGIKeyedMutex` or `SharedTextureExportMode::D3d12NamedFence` NT handles + `--use-adapter-luid`) with zero CPU pixel readback (`maps == 0`).
- **Offscreen software (`RenderPreference::SoftwareRequired`):** Bounded CPU BGRA capture (`OnPaint`) into `FrameMailbox` / `FrameBudget`.
- **Native child HWND (`NativeChildHwnd`):** Opt-in Alloy `SetAsChild` hosting controller (`NativeSlotController`).
- **Official Rune UI host:** [`cef-rs-rune`](https://github.com/GrenAnHao/cef-rs-rune) builds on this repository for [Rune](https://github.com/anomalyco/rune) (`D3d12NamedFence` zero-copy into `NativeSurface`).

| Item | Value |
| --- | --- |
| Platform | Windows x64 MSVC (`x86_64-pc-windows-msvc`) |
| CEF | `156.0.31+ge603d97+chromium-156.0.8078.100` |
| Rust bindings | [`cef-rs`](https://github.com/tauri-apps/cef-rs/tree/7b6bf84e76e919790bd61df077e29dc4132eb5e2) `156.7.0+156.0.31` |
| Behavioral reference | CefSharp `156.0.15` |
| Repo source license | [MIT](LICENSE) |

---

## Workspace Layout

```text
  crates/cef-rs-component   Public facade re-exporting core / runtime / ui
  crates/cef-rs-ui          UI-toolkit-agnostic surface, input, IME, drag, menu, and wake pipeline
  crates/cef-rs-runtime     CEF 156.0.31 runtime host, D3D11/CPU capture, handlers, popups, deployment
  crates/cef-rs-helper      Independent CEF subprocess executable (cef-rs-helper.exe)
  crates/cef-rs-core        Pure-std contracts, policies, state machines, and bounds (zero deps)
```

| Crate / Script | Purpose |
| --- | --- |
| [`crates/cef-rs-component`](crates/cef-rs-component/src/lib.rs) | Public facade re-exporting `core`, `runtime`, and `ui` (Windows-only runtime items `cfg`-gated) |
| [`crates/cef-rs-core`](crates/cef-rs-core/src/lib.rs) | Pure-`std` contracts, Find/session/policy state machines, keymap, and bounds |
| [`crates/cef-rs-runtime`](crates/cef-rs-runtime/src/lib.rs) | CEF `156.0.31` runtime host, capture backends, handlers, JS repository bridge, deployment |
| [`crates/cef-rs-ui`](crates/cef-rs-ui/src/lib.rs) | Reusable UI-thread `SurfacePipeline`, `InputLane`, `NativeSlotController`, `UiWakeSender`/`UiWakeReceiver` |
| [`crates/cef-rs-helper`](crates/cef-rs-helper/src/main.rs) | Standalone CEF subprocess binary (`cef-rs-helper.exe`) with manifest & `/STACK:8388608` |
| [`scripts/package-component.ps1`](scripts/package-component.ps1) | Stages host + `cef-rs-helper.exe` + CEF runtime + `component-runtime.json` |
| [`scripts/check.ps1`](scripts/check.ps1) | Formatting, [`scripts/lint-invariants.py`](scripts/lint-invariants.py), and pure-`core` unit tests |

> **Limitations**
>
> - **Windows x64 runtime only for now.** `cef-rs-core` runs its pure-`std` tests on Linux/macOS/Windows, and `cef-rs-ui` / `cef-rs-component` pass `cargo check --locked` cross-platform with Windows x64 runtime items `cfg`-gated out.
> - First Windows build exports CEF `156.0.31` into `.cef/156.0.31_windows_x86_64` (several GB). Git, CMake, MSVC Build Tools, and a native Ninja binary are required.
> - Default is **`no_sandbox=1`**. Use only with built-in or otherwise **trusted** content.
> - **Not on crates.io.** `publish = false`; consume via pinned Cargo `git` dependencies.

---

## Consuming `cef-rs-component` in a Host Adapter

Add `cef-rs-component` (or individual `cef-rs-core` / `cef-rs-runtime` / `cef-rs-ui` crates) to your `Cargo.toml` pinned to a commit of this repository:

```toml
[dependencies]
cef-rs-component = { git = "https://github.com/GrenAnHao/cef-rs-component", rev = "<commit-sha>" }
```

Your host application also needs a matching `cef-rs-helper.exe` built from the exact same `cef-rs-runtime` revision (`CEF-RS-COMPONENT|helper|schema=1|...` stamp check). Package your host binary, `cef-rs-helper.exe`, and the CEF `156.0.31` runtime side by side using [`scripts/package-component.ps1`](scripts/package-component.ps1), or see [`crates/cef-rs-runtime/src/deployment.rs`](crates/cef-rs-runtime/src/deployment.rs) for `RuntimeFiles` and `validate_files`.

---

## Verification

```powershell
# Pure-std core checks, formatting, and architectural invariants
.\scripts\check.ps1

# Cross-platform core tests & UI/component check
cargo test --locked -p cef-rs-core
cargo check --locked -p cef-rs-ui -p cef-rs-component

# Full Windows x64 MSVC workspace check & unit tests (requires CEF SDK / MSVC / Ninja)
cargo check --locked --workspace --target x86_64-pc-windows-msvc
cargo test --locked --target x86_64-pc-windows-msvc -p cef-rs-ui
cargo test --locked --target x86_64-pc-windows-msvc -p cef-rs-runtime --lib
cargo test --locked --target x86_64-pc-windows-msvc -p cef-rs-helper --lib
```

CI configuration lives in [`.github/workflows/ci.yml`](.github/workflows/ci.yml).

---

## License

Source code in this repository is released under the [MIT License](LICENSE).

That MIT license covers **this project's source**, not the Chromium Embedded Framework binaries you download, export, or ship beside your executables. CEF and Chromium have their **own licenses and attribution requirements** (`LICENSE.txt` and Chromium `about:credits` in the CEF distribution).
