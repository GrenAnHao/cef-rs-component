#!/usr/bin/env python3
"""Self-tests for scripts/lint-invariants.py using isolated synthetic fixtures."""
from __future__ import annotations

import importlib.util
from pathlib import Path
import sys
import tempfile

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
LINT_PATH = REPO_ROOT / "scripts" / "lint-invariants.py"

spec = importlib.util.spec_from_file_location("lint_invariants", LINT_PATH)
assert spec and spec.loader
lint_mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lint_mod)


def make_minimal_passing_tree(base: Path) -> Path:
    (base / ".cargo").mkdir(parents=True)
    (base / ".github" / "workflows").mkdir(parents=True)
    (base / "scripts").mkdir(parents=True)
    (base / "crates" / "cef-rs-core" / "src").mkdir(parents=True)
    (base / "crates" / "cef-rs-core" / "scripts").mkdir(parents=True)
    (base / "crates" / "cef-rs-runtime" / "src").mkdir(parents=True)
    (base / "crates" / "cef-rs-ui" / "src").mkdir(parents=True)
    (base / "crates" / "cef-rs-helper" / "src").mkdir(parents=True)
    (base / "crates" / "cef-rs-component" / "src").mkdir(parents=True)

    (base / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["crates/cef-rs-core", "crates/cef-rs-runtime", "crates/cef-rs-helper", "crates/cef-rs-ui", "crates/cef-rs-component"]\n'
        'default-members = ["crates/cef-rs-core", "crates/cef-rs-runtime", "crates/cef-rs-helper", "crates/cef-rs-ui", "crates/cef-rs-component"]\n'
        '[workspace.dependencies]\ncef = { git = "https://github.com/tauri-apps/cef-rs", rev = "7b6bf84e76e919790bd61df077e29dc4132eb5e2" }\n',
        encoding="utf-8",
    )
    (base / ".cargo" / "config.toml").write_text('[env]\nCEF_PATH = { value = ".cef/156.0.31_windows_x86_64", relative = true }\n', encoding="utf-8")
    (base / "scripts" / "common.ps1").write_text('$PocRevision = "7b6bf84e76e919790bd61df077e29dc4132eb5e2"\n$PocCefVersion = "156.0.31"\n', encoding="utf-8")
    (base / "scripts" / "cargo-run.ps1").write_text("# root runner\n", encoding="utf-8")
    (base / ".github" / "workflows" / "ci.yml").write_text("CEF_VERSION: 156.0.31\nCEF_RS_REV: 7b6bf84e76e919790bd61df077e29dc4132eb5e2\n", encoding="utf-8")
    (base / ".gitignore").write_text("/target/\n__pycache__/\n", encoding="utf-8")
    for lf in lint_mod.EXPECTED_LOCKFILES:
        (base / lf).write_text("# lock\n", encoding="utf-8")
    for c in ("core", "runtime", "helper", "ui", "component"):
        (base / "crates" / f"cef-rs-{c}" / "Cargo.toml").write_text(
            f'[package]\nname = "cef-rs-{c}"\nversion = "0.1.0"\npublish = false\n',
            encoding="utf-8",
        )
    (base / "crates" / "cef-rs-core" / "scripts" / "cargo-run.ps1").write_text('& (Join-Path $PSScriptRoot "../../../scripts/cargo-run.ps1") @args\nexit $LASTEXITCODE\n', encoding="utf-8")
    (base / "crates" / "cef-rs-runtime" / "src" / "subprocess.rs").write_text("fn ok() -> [i32; 3] { [156, 0, 31] }\n", encoding="utf-8")
    (base / "crates" / "cef-rs-runtime" / "src" / "build_stamp.rs").write_text(
        'pub const CEF_VERSION: &str = "156.0.31";\n'
        'pub const BINDING_REVISION: &str = "7b6bf84e76e919790bd61df077e29dc4132eb5e2";\n',
        encoding="utf-8",
    )
    (base / "crates" / "cef-rs-runtime" / "src" / "lib.rs").write_text('#[cfg(feature = "test-support")]\nmod testing;\n', encoding="utf-8")
    (base / "crates" / "cef-rs-core" / "src" / "lib.rs").write_text("pub mod contracts;\n", encoding="utf-8")
    (base / "crates" / "cef-rs-component" / "src" / "lib.rs").write_text(
        'pub use cef_rs_core::{contracts};\n'
        'pub use cef_rs_runtime::{deployment, policy, subprocess};\n'
        '#[cfg(all(target_os = "windows", target_arch = "x86_64"))]\n'
        'pub use cef_rs_runtime::runtime::Runtime;\n',
        encoding="utf-8",
    )
    (base / "README.md").write_text("# Repo\n", encoding="utf-8")
    (base / "AGENTS.md").write_text("# Rules\n", encoding="utf-8")
    return base


def assert_fails_with(base: Path, needle: str, check_docs: bool = False) -> None:
    errs = lint_mod.run_checks(base, check_docs=check_docs)
    assert any(needle in e for e in errs), f"Expected error containing {needle!r}, got {errs}"


def main() -> int:
    # 1. Positive test on the real workspace (core + docs checks)
    real_errs = lint_mod.run_checks(REPO_ROOT, check_docs=True)
    assert not real_errs, f"Real workspace failed core+docs invariants: {real_errs}"

    # 2. Positive test on synthetic fixture
    with tempfile.TemporaryDirectory() as tmp:
        root = make_minimal_passing_tree(Path(tmp) / "repo")
        errs = lint_mod.run_checks(root, check_docs=True)
        assert not errs, f"Baseline synthetic repo failed: {errs}"

        # 3. Negative tests (each invariant must reject violations)
        with tempfile.TemporaryDirectory() as t2:
            r = make_minimal_passing_tree(Path(t2) / "r")
            (r / "crates" / "cef-rs-core" / "Cargo.toml").write_text('[package]\nname="cef-rs-core"\n[dependencies]\nserde="1"\n', encoding="utf-8")
            assert_fails_with(r, "zero external/workspace dependencies")

        with tempfile.TemporaryDirectory() as t3:
            r = make_minimal_passing_tree(Path(t3) / "r")
            (r / "crates" / "cef-rs-ui" / "Cargo.toml").write_text('[package]\nname="cef-rs-ui"\n[dependencies]\ngpui="0.3"\n', encoding="utf-8")
            assert_fails_with(r, "must not depend on UI crates")

        with tempfile.TemporaryDirectory() as t4:
            r = make_minimal_passing_tree(Path(t4) / "r")
            (r / "crates" / "cef-rs-core" / "src" / "bad.rs").write_text('fn boom() { std::process::exit(1); }\n', encoding="utf-8")
            assert_fails_with(r, "std::process::exit")

        with tempfile.TemporaryDirectory() as t5:
            r = make_minimal_passing_tree(Path(t5) / "r")
            (r / "crates" / "cef-rs-runtime" / "src" / "subprocess.rs").write_text("fn ok() -> [i32; 3] { [146, 0, 9] }\n", encoding="utf-8")
            assert_fails_with(r, "[156, 0, 31]")

        with tempfile.TemporaryDirectory() as t6:
            r = make_minimal_passing_tree(Path(t6) / "r")
            (r / "crates" / "cef-rs-component" / "src" / "lib.rs").write_text("pub use cef_rs_runtime::runtime::Runtime;\n", encoding="utf-8")
            assert_fails_with(r, "windows")

        with tempfile.TemporaryDirectory() as t8:
            r = make_minimal_passing_tree(Path(t8) / "r")
            (r / "openspec" / ".agents").mkdir(parents=True)
            assert_fails_with(r, "openspec/.agents", check_docs=True)

        with tempfile.TemporaryDirectory() as t9:
            r = make_minimal_passing_tree(Path(t9) / "r")
            (r / "README.md").write_text("[broken](docs/missing.md)\n", encoding="utf-8")
            assert_fails_with(r, "Broken relative markdown link", check_docs=True)

        with tempfile.TemporaryDirectory() as t10:
            r = make_minimal_passing_tree(Path(t10) / "r")
            (r / "AGENTS.md").write_text("x" * 450, encoding="utf-8")
            assert_fails_with(r, "exceeds 400-byte cap", check_docs=True)

        with tempfile.TemporaryDirectory() as t11:
            r = make_minimal_passing_tree(Path(t11) / "r")
            (r / "crates" / "cef-rs-component" / "src" / "lib.rs").write_text(
                '#[cfg(all(target_os = "windows", target_arch = "x86_64"))]\n'
                'pub use cef_rs_runtime::{deployment, policy, subprocess, runtime::Runtime};\n',
                encoding="utf-8",
            )
            assert_fails_with(r, "must NOT gate cross-platform")

        with tempfile.TemporaryDirectory() as t12:
            r = make_minimal_passing_tree(Path(t12) / "r")
            (r / "crates" / "cef-rs-ui" / "Cargo.toml").write_text('[package]\nname="cef-rs-ui"\n[dependencies]\nrune="0.0.1"\n', encoding="utf-8")
            assert_fails_with(r, "must not depend on UI crates")

        with tempfile.TemporaryDirectory() as t13:
            r = make_minimal_passing_tree(Path(t13) / "r")
            (r / "crates" / "cef-rs-component" / "src" / "bad.rs").write_text('fn boom() { fast_exit(0); }\n', encoding="utf-8")
            assert_fails_with(r, "fast_exit(")

        with tempfile.TemporaryDirectory() as t14:
            r = make_minimal_passing_tree(Path(t14) / "r")
            (r / "crates" / "cef-rs-ui" / "src" / "bad.rs").write_text("static mut BAD: u32 = 0;\n", encoding="utf-8")
            assert_fails_with(r, "static mut")

        with tempfile.TemporaryDirectory() as t15:
            r = make_minimal_passing_tree(Path(t15) / "r")
            (r / "crates" / "cef-rs-core" / "src" / "bad.rs").write_text("static GLOBAL: u32 = 1;\n", encoding="utf-8")
            assert_fails_with(r, "global static")

        with tempfile.TemporaryDirectory() as t16:
            r = make_minimal_passing_tree(Path(t16) / "r")
            (r / "crates" / "cef-rs-core" / "Cargo.toml").write_text('[package]\nname="cef-rs-core"\npublish = true\n', encoding="utf-8")
            assert_fails_with(r, "publish = false")

        with tempfile.TemporaryDirectory() as t17:
            r = make_minimal_passing_tree(Path(t17) / "r")
            (r / "crates" / "cef-rs-runtime" / "src" / "build_stamp.rs").write_text('pub const CEF_VERSION: &str = "146.0.0";\n', encoding="utf-8")
            assert_fails_with(r, "build_stamp.rs")

        with tempfile.TemporaryDirectory() as t18:
            r = make_minimal_passing_tree(Path(t18) / "r")
            (r / "crates" / "cef-rs-ui" / "Cargo.toml").write_text('[package]\nname="cef-rs-ui"\npublish = false\n[dependencies]\nwinit="0.30"\n', encoding="utf-8")
            assert_fails_with(r, "must not depend on UI crates")

        with tempfile.TemporaryDirectory() as t19:
            r = make_minimal_passing_tree(Path(t19) / "r")
            (r / "AGENTS.md").write_text("E:\\cargo-target\\gpui-cef-poc\\cargo\n", encoding="utf-8")
            assert_fails_with(r, "gpui-cef-poc", check_docs=True)

        with tempfile.TemporaryDirectory() as t20:
            r = make_minimal_passing_tree(Path(t20) / "r")
            (r / "scripts" / "common.ps1").write_text(
                '$PocRevision = "7b6bf84e76e919790bd61df077e29dc4132eb5e2"\n$PocCefVersion = "156.0.31"\n# gpui-cef-poc\n',
                encoding="utf-8",
            )
            assert_fails_with(r, "gpui-cef-poc")

        with tempfile.TemporaryDirectory() as t21:
            r = make_minimal_passing_tree(Path(t21) / "r")
            (r / "crates" / "cef-rs-core" / "src" / "lib.rs").write_text(
                "pub mod contracts;\npub mod response_filter;\n",
                encoding="utf-8",
            )
            assert_fails_with(r, "response_filter")

    passed = 19
    print(f"SELFTEST_LINT_INVARIANTS_OK ({passed}/{passed} cases passed)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
