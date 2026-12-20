#!/usr/bin/env bash
# ZPP-008 Gate: Minimum-Diff, Zero-Regression Platform Delta from PRs #16/#17/#19.
# Verifies:
#   1. Anti-regression static guards:
#      - ZE-201 24h MAX_COMMAND_TIMEOUT_MS (86_400_000) preserved; no 120_000 cap,
#        no literal 86400000 in schema, and no DEFAULT_COMMAND_TIMEOUT_MS regression;
#      - BlueprintGate::compile uses MAX_COMMAND_TIMEOUT_MS;
#      - src/context.rs excludes REQUEST_METADATA_KEY in estimate_tokens;
#      - src/core.rs clears pending_request_metadata on entry of complete_with_tools;
#      - src/tool_output.rs sanitizes terminal controls;
#      - src/trajectory.rs hashes content_refs, annotations, and native_history;
#   2. cargo fmt --all -- --check;
#   3. cargo clippy --all-targets -- -D warnings;
#   4. cargo clippy --all-targets --all-features -- -D warnings;
#   5. Unit tests: trajectory, protocols, dag, context, tool_output;
#   6. Integration tests: stage1_tool_output, tools, headless_wal_compaction,
#      headless_protocol, pi_kernel_parity, slash, dag, dag_idle_cost, synergy_interop;
#   7. validate_blueprint_stack.py stack & boundaries (--strict-budget).
set -euo pipefail

# shellcheck source=../lib/env.sh
. "$(dirname "$0")/../lib/env.sh"

export RUSTUP_TOOLCHAIN="stable-aarch64-apple-darwin"
export LANG="en_US.UTF-8"

check_anti_regression_guards() {
  grep -Fq 'pub const MAX_COMMAND_TIMEOUT_MS: u64 = 86_400_000;' src/tools.rs || {
    echo "ZE-201 regression: MAX_COMMAND_TIMEOUT_MS != 86_400_000 in src/tools.rs" >&2
    return 1
  }
  grep -Fq '!(1..=MAX_COMMAND_TIMEOUT_MS).contains(&policy.max_command_timeout_ms)' src/tools.rs || {
    echo "PR #17 fix missing: BlueprintGate::compile must use MAX_COMMAND_TIMEOUT_MS" >&2
    return 1
  }
  if grep -nE '120_000|DEFAULT_COMMAND_TIMEOUT_MS|"maximum":\s*86400000' src/tools.rs; then
    echo "PR #17 regression: legacy timeout literal or default present in src/tools.rs" >&2
    return 1
  fi
  grep -Fq 'REQUEST_METADATA_KEY' src/context.rs || {
    echo "dd22b8b1 regression: src/context.rs must exclude REQUEST_METADATA_KEY" >&2
    return 1
  }
  grep -Fq 'self.pending_request_metadata = None;' src/core.rs || {
    echo "stale metadata guard missing: src/core.rs must clear pending_request_metadata" >&2
    return 1
  }
  grep -Fq 'c.is_control()' src/tool_output.rs || {
    echo "PR #16 regression: control-char sanitization missing in src/tool_output.rs" >&2
    return 1
  }
  for key in '"content_refs"' '"annotations"' '"native_history"'; do
    grep -Fq "$key" src/trajectory.rs || {
      echo "trajectory hardening missing wire_metadata key $key in src/trajectory.rs" >&2
      return 1
    }
  done
  echo "all ZPP-008 static anti-regression guards clean"
}
zpi_step "anti-regression static guards (PR #16/#17/#19 + dd22b8b1)" check_anti_regression_guards

zpi_step "cargo fmt --all -- --check" \
  cargo fmt --all -- --check

zpi_step "cargo clippy --all-targets -- -D warnings" \
  cargo clippy --all-targets -- -D warnings

zpi_step "cargo clippy --all-targets --all-features -- -D warnings" \
  cargo clippy --all-targets --all-features -- -D warnings

zpi_step "unit tests: trajectory" \
  cargo test --lib trajectory

zpi_step "unit tests: protocols" \
  cargo test --lib protocols

zpi_step "unit tests: dag" \
  cargo test --lib dag

zpi_step "unit tests: context" \
  cargo test --lib context

zpi_step "unit tests: tool_output" \
  cargo test --lib tool_output

zpi_step "integration tests: stage1_tool_output, tools, headless_wal_compaction, headless_protocol, pi_kernel_parity, slash, dag, dag_idle_cost, synergy_interop" \
  cargo test \
    --test stage1_tool_output \
    --test tools \
    --test headless_wal_compaction \
    --test headless_protocol \
    --test pi_kernel_parity \
    --test slash \
    --test dag \
    --test dag_idle_cost \
    --test synergy_interop

zpi_validate_stack

zpi_ok "gate_zpp_v4_pr_core PASSED"
