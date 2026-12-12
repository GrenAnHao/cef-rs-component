# cef-rs-component

A **Windows x64** (`x86_64-pc-windows-msvc`) UI-framework-agnostic [CEF](https://bitbucket.org/chromiumembedded/cef) (`156.0.31`) browser component in Rust with zero UI-toolkit dependencies. Official Rune host adapter: [`cef-rs-rune`](https://github.com/GrenAnHao/cef-rs-rune).

> **Operational & Build Caveats**
>
> - **Default `no_sandbox=1`:** Use only with built-in or otherwise **trusted** content.
> - **Windows x64 runtime:** `cef-rs-core` tests run cross-platform (`std` only); Windows runtime items are `cfg`-gated so `cef-rs-ui` and `cef-rs-component` check cross-platform. First Windows build exports CEF `156.0.31` into `.cef/156.0.31_windows_x86_64` (requires Git, CMake, MSVC Build Tools, and native Ninja).
> - **Not on crates.io (`publish = false`):** Consume via pinned Git dependencies.

## Consuming `cef-rs-component`

```toml
[dependencies]
cef-rs-component = { git = "https://github.com/GrenAnHao/cef-rs-component", rev = "<commit-sha>" }
```

Your host must ship a matching `cef-rs-helper.exe` from the exact same revision (`CEF-RS-COMPONENT|helper|schema=1|...` stamp check). Stage the host binary, `cef-rs-helper.exe`, and CEF `156.0.31` side by side with [`scripts/package-component.ps1`](scripts/package-component.ps1) (see [`crates/cef-rs-runtime/src/deployment.rs`](crates/cef-rs-runtime/src/deployment.rs)).

## Verification

Run `.\scripts\check.ps1` for formatting, architectural invariants, and pure-core tests; see [`.github/workflows/ci.yml`](.github/workflows/ci.yml) for full cross-platform and Windows x64 MSVC checks.

## License

Source code is released under the [MIT License](LICENSE). Chromium Embedded Framework binaries carry their own licenses and attribution requirements (`LICENSE.txt` and Chromium `about:credits` in the CEF distribution).
