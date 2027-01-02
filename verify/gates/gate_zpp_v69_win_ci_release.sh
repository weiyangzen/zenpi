#!/usr/bin/env bash
# Gate: ZPP-034 — Windows Native Hardening, Rust 1.101 Clippy, Android Palette, CI & Release (v6.9)
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"

cd "$REPO_ROOT"

python3 - <<'PY'
import pathlib, re

# 1. Verify Windows native hardening in src/win32.rs & src/tools.rs
win32_src = pathlib.Path("src/win32.rs").read_text()
assert "unsafe impl Send for Win32JobObject" in win32_src, "Win32JobObject missing Send impl"
assert "pub fn discover_pwsh(" in win32_src, "discover_pwsh missing in src/win32.rs"
assert "run_supervised_windows_pipes_with_progress" in win32_src, "streaming win32 pipe helper missing"
assert "while stdout_pipe.is_some() || stderr_pipe.is_some()" in win32_src, "post-exit multi-chunk drain loop missing"

tools_src = pathlib.Path("src/tools.rs").read_text()
assert "run_supervised_windows_pipes_with_progress" in tools_src, "src/tools.rs not wired to win32 progress callback"

# 2. Verify Android Palette.kt mirrors src/slash/mod.rs COMMAND_SPECS 1:1
slash_src = pathlib.Path("src/slash/mod.rs").read_text()
specs_block = slash_src.split("pub const COMMAND_SPECS", 1)[1].split("\n];", 1)[0]
rust_names = re.findall(r'name: "([a-z-]+)"', specs_block)
palette_src = pathlib.Path("android/app/src/main/java/zenpi/ui/Palette.kt").read_text()
kt_list_block = palette_src.split("val names: List<String> = listOf(", 1)[1].split(")", 1)[0]
kt_names = re.findall(r'"([a-z-]+)"', kt_list_block)
assert rust_names == kt_names, f"Android DesktopCommands mismatch:\n  rust={rust_names}\n  kt={kt_names}"

palette_test = pathlib.Path("android/app/src/test/java/zenpi/PaletteTest.kt").read_text()
assert "src/slash/mod.rs" in palette_test, "PaletteTest.kt must resolve src/slash/mod.rs"

# 3. Verify CI & Release workflows fix Windows longpaths and retired macos-13
ci_yml = pathlib.Path(".github/workflows/ci.yml").read_text()
assert "git config --system core.longpaths true" in ci_yml, "ci.yml missing Windows core.longpaths"
rel_yml = pathlib.Path(".github/workflows/release.yml").read_text()
assert "git config --system core.longpaths true" in rel_yml, "release.yml missing Windows core.longpaths"
assert "macos-13" not in rel_yml, "release.yml still references retired macos-13 runner"

print(f"ZPP-034 static checks OK: {len(rust_names)} DesktopCommands mirrored, win32/CI/release hardened")
PY

cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --test win32_and_doctor --test usage_ledger_interop -- --test-threads=1

echo "PASS: gate_zpp_v69_win_ci_release.sh"
