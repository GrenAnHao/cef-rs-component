#!/usr/bin/env python3
"""Enforce structural, dependency, security, and hygiene invariants as code."""
from __future__ import annotations

import argparse
from pathlib import Path
import re
import subprocess
import sys
import tomllib


FORBIDDEN_UI_DEPS = {
    "gpui",
    "gpui-pre",
    "gpui-pre-platform",
    "gpui-pre-windows",
    "gpui-component",
    "cef-rs-gpui",
    "rune",
    "rune-core",
    "rune-edit",
    "rune-gpu",
    "rune-image",
    "rune-kit",
    "rune-media",
    "cef-rs-rune",
    "egui",
    "iced",
    "slint",
    "winit",
    "wry",
    "tauri",
    "eframe",
    "dioxus",
    "gtk",
    "gtk4",
    "fltk",
    "makepad",
    "druid",
    "xilem",
    "vizia",
    "relm4",
}
EXPECTED_DEFAULT_MEMBERS = [
    "crates/cef-rs-core",
    "crates/cef-rs-runtime",
    "crates/cef-rs-helper",
    "crates/cef-rs-ui",
    "crates/cef-rs-component",
]
EXPECTED_LOCKFILES = [
    "Cargo.lock",
]
EXPECTED_CEF_VERSION = "156.0.31"
EXPECTED_CEF_RS_REV = "7b6bf84e76e919790bd61df077e29dc4132eb5e2"
WINDOWS_CFG_ATTR = '#[cfg(all(target_os = "windows", target_arch = "x86_64"))]'
AGENTS_MD_MAX_BYTES = 400
STALE_POC_NEEDLE = "gpui-cef-poc"
CORE_FACADE_COLLISIONS = {
    "accessibility",
    "input",
    "outbound_drag",
    "profiles",
    "runtime",
    "url_request",
}


def strip_rust_comments_and_strings(src: str, keep_strings: bool = False) -> str:
    """Strip Rust comments (and optionally string literals) while preserving line numbers."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        ch = src[i]
        # Line comment
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            while i < n and src[i] != "\n":
                i += 1
            continue
        # Block comment (nested)
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if src[i] == "/" and i + 1 < n and src[i + 1] == "*":
                    depth += 1
                    i += 2
                elif src[i] == "*" and i + 1 < n and src[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if src[i] == "\n":
                        out.append("\n")
                    i += 1
            continue
        # Raw string r#"..."# / br#"..."#
        if (ch == "r" or (ch == "b" and i + 1 < n and src[i + 1] == "r")) and i + 1 < n:
            j = i + (2 if ch == "b" else 1)
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                start = i
                j += 1
                end_seq = '"' + ("#" * hashes)
                idx = src.find(end_seq, j)
                end = n if idx == -1 else idx + len(end_seq)
                chunk = src[start:end]
                if keep_strings:
                    out.append(chunk)
                else:
                    out.append("".join("\n" if c == "\n" else " " for c in chunk))
                i = end
                continue
        # Normal / byte string literal
        if ch == '"' or (ch == "b" and i + 1 < n and src[i + 1] == '"'):
            start = i
            i += 2 if ch == "b" else 1
            while i < n:
                if src[i] == "\\":
                    i += 2
                    continue
                if src[i] == '"':
                    i += 1
                    break
                i += 1
            chunk = src[start:i]
            if keep_strings:
                out.append(chunk)
            else:
                out.append("".join("\n" if c == "\n" else " " for c in chunk))
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def strip_cfg_test_blocks(code: str) -> str:
    """Remove `#[cfg(test)] mod ... { ... }` and `#[cfg(all(test, ...))] mod ... { ... }` blocks."""
    out: list[str] = []
    i = 0
    n = len(code)
    cfg_test_re = re.compile(r"#\[\s*cfg\s*\(\s*(?:test|all\s*\(\s*test\b[^)]*\))\s*\)\s*\]")
    while i < n:
        m = cfg_test_re.search(code, i)
        if not m:
            out.append(code[i:])
            break
        out.append(code[i : m.start()])
        j = m.end()
        brace_pos = code.find("{", j)
        semi_pos = code.find(";", j)
        if semi_pos != -1 and (brace_pos == -1 or semi_pos < brace_pos):
            i = semi_pos + 1
            continue
        if brace_pos == -1:
            break
        depth = 1
        k = brace_pos + 1
        while k < n and depth > 0:
            if code[k] == "{":
                depth += 1
            elif code[k] == "}":
                depth -= 1
            k += 1
        out.append("".join("\n" if c == "\n" else " " for c in code[m.start() : k]))
        i = k
    return "".join(out)


def collect_toml_dep_names(cargo_toml: dict) -> set[str]:
    names: set[str] = set()
    for section_key in ("dependencies", "dev-dependencies", "build-dependencies"):
        sec = cargo_toml.get(section_key)
        if isinstance(sec, dict):
            names.update(sec.keys())
    target_sec = cargo_toml.get("target")
    if isinstance(target_sec, dict):
        for cfg_table in target_sec.values():
            if isinstance(cfg_table, dict):
                for section_key in ("dependencies", "dev-dependencies", "build-dependencies"):
                    sec = cfg_table.get(section_key)
                    if isinstance(sec, dict):
                        names.update(sec.keys())
    return names


def check_pinned_versions(root: Path, errors: list[str]) -> None:
    root_toml = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    ws_deps = root_toml.get("workspace", {}).get("dependencies", {})
    cef_dep = ws_deps.get("cef", {})
    if not isinstance(cef_dep, dict) or cef_dep.get("rev") != EXPECTED_CEF_RS_REV:
        errors.append(f"Cargo.toml workspace.dependencies.cef.rev must be {EXPECTED_CEF_RS_REV}")

    cargo_cfg = tomllib.loads((root / ".cargo" / "config.toml").read_text(encoding="utf-8"))
    cef_path_val = cargo_cfg.get("env", {}).get("CEF_PATH", {})
    if isinstance(cef_path_val, dict):
        cef_path_str = str(cef_path_val.get("value", ""))
    else:
        cef_path_str = str(cef_path_val)
    if EXPECTED_CEF_VERSION not in cef_path_str:
        errors.append(f".cargo/config.toml CEF_PATH must reference {EXPECTED_CEF_VERSION}")

    common_ps1 = (root / "scripts" / "common.ps1").read_text(encoding="utf-8")
    if EXPECTED_CEF_RS_REV not in common_ps1 or EXPECTED_CEF_VERSION not in common_ps1:
        errors.append("scripts/common.ps1 must pin both CEF_VERSION and cef-rs revision")

    wf_path = root / ".github" / "workflows" / "ci.yml"
    wf_text = wf_path.read_text(encoding="utf-8")
    if EXPECTED_CEF_VERSION not in wf_text or EXPECTED_CEF_RS_REV not in wf_text:
        errors.append(f".github/workflows/ci.yml must pin CEF {EXPECTED_CEF_VERSION} and rev {EXPECTED_CEF_RS_REV}")

    subproc_rs = (root / "crates" / "cef-rs-runtime" / "src" / "subprocess.rs").read_text(encoding="utf-8")
    if "[156, 0, 31]" not in subproc_rs:
        errors.append("crates/cef-rs-runtime/src/subprocess.rs must enforce [156, 0, 31]")

    stamp_path = root / "crates" / "cef-rs-runtime" / "src" / "build_stamp.rs"
    if stamp_path.is_file():
        stamp_text = stamp_path.read_text(encoding="utf-8")
        if EXPECTED_CEF_VERSION not in stamp_text or EXPECTED_CEF_RS_REV not in stamp_text:
            errors.append(
                f"crates/cef-rs-runtime/src/build_stamp.rs must pin CEF {EXPECTED_CEF_VERSION} and rev {EXPECTED_CEF_RS_REV}"
            )


def check_workspace_and_deps(root: Path, errors: list[str]) -> None:
    root_toml = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    if "package" in root_toml:
        errors.append("Root Cargo.toml must remain a virtual workspace without [package]")

    ws = root_toml.get("workspace", {})
    default_members = ws.get("default-members", [])
    if default_members != EXPECTED_DEFAULT_MEMBERS:
        errors.append(f"Root Cargo.toml default-members must be {EXPECTED_DEFAULT_MEMBERS}, got {default_members}")

    ws_deps = ws.get("dependencies", {})
    bad_ws = set(ws_deps.keys()) & FORBIDDEN_UI_DEPS
    if bad_ws:
        errors.append(f"Root Cargo.toml [workspace.dependencies] must not include UI deps: {sorted(bad_ws)}")

    core_toml = tomllib.loads((root / "crates" / "cef-rs-core" / "Cargo.toml").read_text(encoding="utf-8"))
    core_deps = collect_toml_dep_names(core_toml)
    if core_deps:
        errors.append(f"crates/cef-rs-core must have zero external/workspace dependencies, found {sorted(core_deps)}")

    for crate_dir in EXPECTED_DEFAULT_MEMBERS:
        manifest_path = root / crate_dir / "Cargo.toml"
        data = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        deps = collect_toml_dep_names(data)
        ui_leaks = deps & FORBIDDEN_UI_DEPS
        if ui_leaks:
            errors.append(f"{crate_dir}/Cargo.toml must not depend on UI crates: {sorted(ui_leaks)}")


def check_publish_false(root: Path, errors: list[str]) -> None:
    for crate_dir in EXPECTED_DEFAULT_MEMBERS:
        manifest_path = root / crate_dir / "Cargo.toml"
        data = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        if data.get("package", {}).get("publish") is not False:
            errors.append(f"{crate_dir}/Cargo.toml must set `publish = false`")


def check_no_static_globals(root: Path, errors: list[str]) -> None:
    scan_roots = [
        root / "crates" / "cef-rs-core" / "src",
        root / "crates" / "cef-rs-runtime" / "src",
        root / "crates" / "cef-rs-ui" / "src",
        root / "crates" / "cef-rs-component" / "src",
    ]
    static_mut_re = re.compile(r"\bstatic\s+mut\b")
    core_static_re = re.compile(r"\bstatic\s+([A-Z_][A-Z0-9_]*)\b")
    for base in scan_roots:
        if not base.exists():
            continue
        is_core = base == root / "crates" / "cef-rs-core" / "src"
        for rs in sorted(base.rglob("*.rs")):
            rel = rs.relative_to(root).as_posix()
            parts = set(rs.relative_to(base).parts)
            if "bin" in parts or "testing" in parts or "tests" in parts or rs.name in {"tests.rs", "review_tests.rs"}:
                continue
            raw = rs.read_text(encoding="utf-8")
            stripped = strip_cfg_test_blocks(strip_rust_comments_and_strings(raw, keep_strings=False))
            if static_mut_re.search(stripped):
                errors.append(f"Library source {rel} must not use `static mut`")
            if is_core:
                for m in core_static_re.finditer(stripped):
                    name = m.group(1)
                    if rel == "crates/cef-rs-core/src/menu.rs" and name == "EPOCH":
                        continue
                    errors.append(f"Core library source {rel} must not define global static `{name}`")


def check_no_process_hijack(root: Path, errors: list[str]) -> None:
    scan_roots = [
        root / "crates" / "cef-rs-core" / "src",
        root / "crates" / "cef-rs-runtime" / "src",
        root / "crates" / "cef-rs-ui" / "src",
        root / "crates" / "cef-rs-component" / "src",
    ]
    for base in scan_roots:
        if not base.exists():
            continue
        for rs in sorted(base.rglob("*.rs")):
            rel = rs.relative_to(root).as_posix()
            parts = set(rs.relative_to(base).parts)
            if "bin" in parts or "testing" in parts or "tests" in parts or rs.name in {"tests.rs", "review_tests.rs"}:
                continue
            raw = rs.read_text(encoding="utf-8")
            stripped = strip_cfg_test_blocks(strip_rust_comments_and_strings(raw, keep_strings=False))
            for pattern, label in (
                ("std::process::exit", "std::process::exit"),
                ("fast_exit(", "fast_exit("),
                ("orderly_exit(", "orderly_exit("),
            ):
                if pattern in stripped:
                    errors.append(f"Library source {rel} must not call {label}")


def check_single_cargo_runner(root: Path, errors: list[str]) -> None:
    root_runner = root / "scripts" / "cargo-run.ps1"
    if not root_runner.is_file():
        errors.append("Missing scripts/cargo-run.ps1")
        return
    crates_dir = root / "crates"
    if crates_dir.exists():
        for runner in sorted(crates_dir.rglob("cargo-run.ps1")):
            rel = runner.relative_to(root).as_posix()
            size = runner.stat().st_size
            txt = runner.read_text(encoding="utf-8")
            if size > 250 or "scripts/cargo-run.ps1" not in txt or "$LASTEXITCODE" not in txt:
                errors.append(f"Package runner {rel} must be a thin forwarder (<=250 B) to scripts/cargo-run.ps1")


def check_runtime_testing_isolation(root: Path, errors: list[str]) -> None:
    lib_rs = (root / "crates" / "cef-rs-runtime" / "src" / "lib.rs").read_text(encoding="utf-8")
    if not re.search(r'#\[cfg\(feature\s*=\s*"test-support"\)\]\s*mod\s+testing\s*;', lib_rs):
        errors.append('crates/cef-rs-runtime/src/lib.rs must gate `mod testing;` with #[cfg(feature = "test-support")]')

    src_dir = root / "crates" / "cef-rs-runtime" / "src"
    for rs in sorted(src_dir.rglob("*.rs")):
        rel = rs.relative_to(root).as_posix()
        parts = set(rs.relative_to(src_dir).parts)
        if "bin" in parts or "testing" in parts or "tests" in parts or rs.name in {"lib.rs", "tests.rs"}:
            continue
        stripped = strip_cfg_test_blocks(strip_rust_comments_and_strings(rs.read_text(encoding="utf-8")))
        if "crate::testing" in stripped:
            errors.append(f"Production runtime file {rel} references crate::testing outside #[cfg(test)]")


def check_component_windows_gating(root: Path, errors: list[str]) -> None:
    comp_lib = (root / "crates" / "cef-rs-component" / "src" / "lib.rs").read_text(encoding="utf-8")
    if WINDOWS_CFG_ATTR not in comp_lib:
        errors.append(f"crates/cef-rs-component/src/lib.rs must contain {WINDOWS_CFG_ATTR}")
        return
    cross_platform_found: set[str] = set()
    lines = comp_lib.splitlines()
    for i, line in enumerate(lines):
        if "cef_rs_runtime::" in line and "pub use" in line:
            window = "\n".join(lines[max(0, i - 5) : i + 1])
            has_win_cfg = WINDOWS_CFG_ATTR in window
            cross_mods = [m for m in ("deployment", "policy", "subprocess") if re.search(rf"\b{m}\b", line)]
            if cross_mods:
                if has_win_cfg:
                    errors.append(
                        f"crates/cef-rs-component/src/lib.rs line {i + 1} must NOT gate cross-platform module(s) {cross_mods} behind Windows cfg"
                    )
                else:
                    cross_platform_found.update(cross_mods)
                continue
            if not has_win_cfg:
                errors.append(f"crates/cef-rs-component/src/lib.rs line {i + 1} exports Windows-only cef_rs_runtime item without Windows x64 cfg gate")
    missing_cross = sorted({"deployment", "policy", "subprocess"} - cross_platform_found)
    if missing_cross:
        errors.append(f"crates/cef-rs-component/src/lib.rs must publicly re-export cross-platform runtime modules {missing_cross}")


def check_component_core_reexports(root: Path, errors: list[str]) -> None:
    core_lib_path = root / "crates" / "cef-rs-core" / "src" / "lib.rs"
    comp_lib_path = root / "crates" / "cef-rs-component" / "src" / "lib.rs"
    if not core_lib_path.is_file() or not comp_lib_path.is_file():
        return
    core_mods = set(re.findall(r"^pub\s+mod\s+([a-zA-Z0-9_]+)\s*;", core_lib_path.read_text(encoding="utf-8"), re.MULTILINE))
    comp_text = comp_lib_path.read_text(encoding="utf-8")
    m = re.search(r"pub\s+use\s+cef_rs_core::\{([^}]+)\};", comp_text, re.DOTALL)
    reexported = set(re.findall(r"\b([a-zA-Z0-9_]+)\b", m.group(1))) if m else set()
    expected = core_mods - CORE_FACADE_COLLISIONS
    missing = sorted(expected - reexported)
    if missing:
        errors.append(
            f"crates/cef-rs-component/src/lib.rs must cross-platform re-export cef_rs_core module(s) {missing}"
        )


def check_lockfiles_and_hygiene(root: Path, errors: list[str]) -> None:
    for lf in EXPECTED_LOCKFILES:
        if not (root / lf).is_file():
            errors.append(f"Missing expected Cargo.lock: {lf}")
    for stray_log in root.glob("*.log"):
        errors.append(f"Stray log file in repo root: {stray_log.name}")
    if (root / "scripts" / "__pycache__").exists():
        errors.append("Remove scripts/__pycache__ from source tree")
    gi = (root / ".gitignore").read_text(encoding="utf-8")
    for required in ("/target/", "__pycache__/"):
        if required not in gi:
            errors.append(f".gitignore must include {required}")
    scripts_dir = root / "scripts"
    if scripts_dir.exists():
        for sf in sorted(scripts_dir.rglob("*")):
            if not sf.is_file() or "selftest" in sf.parts or "__pycache__" in sf.parts or sf.name == "lint-invariants.py":
                continue
            if STALE_POC_NEEDLE in sf.read_text(encoding="utf-8", errors="replace"):
                rel = sf.relative_to(root).as_posix()
                errors.append(f"Stale `{STALE_POC_NEEDLE}` reference in {rel}")


def check_docs_hygiene(root: Path, errors: list[str]) -> None:
    if (root / "openspec" / ".agents").exists():
        errors.append("Duplicate openspec/.agents/ must not exist")
    if (root / "openspec" / "openspec").exists():
        errors.append("Nested openspec/openspec/ must not exist")

    agents_md = root / "AGENTS.md"
    if agents_md.is_file() and agents_md.stat().st_size > AGENTS_MD_MAX_BYTES:
        errors.append(f"AGENTS.md exceeds {AGENTS_MD_MAX_BYTES}-byte cap ({agents_md.stat().st_size} bytes)")

    link_re = re.compile(r"\]\(([^)#\s]+)(?:#[^)\s]*)?\)")
    for md in sorted(root.rglob("*.md")):
        rel = md.relative_to(root).as_posix()
        if any(part in {".git", ".cef", ".deps", ".cargo-home", ".codegraph", "target"} for part in md.relative_to(root).parts):
            continue
        text = md.read_text(encoding="utf-8", errors="replace")
        if STALE_POC_NEEDLE in text:
            errors.append(f"Stale `{STALE_POC_NEEDLE}` reference in {rel}")
        for m in link_re.finditer(text):
            href = m.group(1)
            if href.startswith(("http://", "https://", "mailto:", "file://")):
                continue
            target = (md.parent / href).resolve()
            if not target.exists():
                errors.append(f"Broken relative markdown link in {rel}: {href}")


def run_checks(root: Path, check_docs: bool = False, check_fmt: bool = False) -> list[str]:
    errors: list[str] = []
    check_pinned_versions(root, errors)
    check_workspace_and_deps(root, errors)
    check_publish_false(root, errors)
    check_no_process_hijack(root, errors)
    check_no_static_globals(root, errors)
    check_single_cargo_runner(root, errors)
    check_runtime_testing_isolation(root, errors)
    check_component_windows_gating(root, errors)
    check_component_core_reexports(root, errors)
    check_lockfiles_and_hygiene(root, errors)
    if check_docs:
        check_docs_hygiene(root, errors)
    if check_fmt:
        fmt = subprocess.run(
            ["cargo", "fmt", "--all", "--", "--check"],
            cwd=str(root),
            capture_output=True,
            text=True,
        )
        if fmt.returncode != 0:
            errors.append("cargo fmt --all -- --check failed")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description="Validate repository invariants.")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--check-docs", action="store_true", help="Also enforce doc link, AGENTS.md size, and duplicate openspec/.agents checks.")
    parser.add_argument("--check-fmt", action="store_true", help="Also run `cargo fmt --all -- --check`.")
    args = parser.parse_args()
    root = args.root.resolve()
    errors = run_checks(root, check_docs=args.check_docs, check_fmt=args.check_fmt)
    if errors:
        for err in errors:
            print(f"INVARIANT_FAIL: {err}", file=sys.stderr)
        return 1
    mode = "core+docs" if args.check_docs else "core"
    print(f"INVARIANT_OK ({mode})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
