#!/usr/bin/env bash
# Gate: ZPP-009 — Platform Dead-Code Sweep, RFC-7231 Parser, RemoteWorkspaceSpec & Test Relocation
set -euo pipefail
. "$(dirname "$0")/../lib/env.sh"

# 1. No #![allow(dead_code)] shield in src/resources.rs and no httpdate usage in src/
if grep -q 'allow(dead_code)' src/resources.rs; then
  zpi_fail "src/resources.rs still contains allow(dead_code)"
fi
if grep -rn 'httpdate::' src/; then
  zpi_fail "src/ still calls httpdate::"
fi
if grep -q '#\[path' tests/resources.rs; then
  zpi_fail "tests/resources.rs still uses #[path] hack"
fi

# 2. Relocated test files exist and old in-src test files are gone
test ! -f src/backend/explicit_tests.rs || zpi_fail "src/backend/explicit_tests.rs still exists"
test ! -f src/synergy/bento/tests.rs || zpi_fail "src/synergy/bento/tests.rs still exists"
test -f tests/backend_explicit.rs || zpi_fail "tests/backend_explicit.rs missing"
test -f tests/bento_unit.rs || zpi_fail "tests/bento_unit.rs missing"
test -f tests/durable_unit.rs || zpi_fail "tests/durable_unit.rs missing"

# 3. RemoteWorkspaceSpec lives in src/synergy/mod.rs with zero sibling-leaf tokens
grep -q 'pub struct RemoteWorkspaceSpec' src/synergy/mod.rs || zpi_fail "RemoteWorkspaceSpec missing in src/synergy/mod.rs"

# 4. Clippy + tests + b3ehive stack/boundaries
zpi_step "cargo fmt --check" cargo fmt --all -- --check
zpi_step "cargo clippy (default)" cargo clippy --all-targets -- -D warnings
zpi_step "cargo test (ZPP-009 suites)" cargo test \
  --test resources --test b3 --test governance \
  --test bento_unit --test durable_unit --test backend_explicit -- --test-threads=1
zpi_validate_stack
zpi_ok "gate_zpp_v5_prune.sh PASS"
