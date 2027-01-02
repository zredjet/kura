#!/usr/bin/env bash
# 2 MiB デバッグスタック前提の再帰深度テスト群を opt-level = 0 で検証する（`SPEC-DEV-002`・ADR-297）。
# テスト全体は `[profile.test.package.kura-engine] opt-level = 2` で高速化しているが、
# `pnpm tauri dev` のエンジンは opt-level = 0 のままなので、スタック深度上限の余裕低下をここで防ぐ。
# テスト名が改名されて 0 件通過になっても気づけるよう、実行件数（3 件 + 2 件）を厳密に検査する。
set -euo pipefail

CFG="profile.test.package.kura-engine.opt-level=0"

run_and_assert() {
  local label="$1"
  local expected_passed="$2"
  shift 2
  local out
  out=$("$@" 2>&1) || {
    printf '%s\n' "$out" >&2
    exit 1
  }
  printf '%s\n' "$out"
  if ! printf '%s\n' "$out" | grep -Eq "test result: ok\. ${expected_passed} passed; 0 failed;"; then
    echo "ERROR: ${label} で期待件数（${expected_passed} passed）が実行されませんでした（テスト改名やフィルタ漏れの疑い）" >&2
    exit 1
  fi
}

run_and_assert "kura-engine --lib 深度テスト (opt-level=0)" 3 \
  cargo test -p kura-engine --lib --config "$CFG" -- --exact \
  codec::svg::tests::deep_nesting_is_refused_before_parsing \
  digest::tests::deep_values_are_refused \
  doc::tests::deep_documents_are_refused_on_both_sides

run_and_assert "kura-engine-tests --test suite 深度テスト (opt-level=0)" 2 \
  cargo test -p kura-engine-tests --test suite --config "$CFG" -- --exact \
  stateful::deep_chains_render_and_estimate \
  engine_unit_compat::codec_aseprite::deep_groups_are_refused

echo "デバッグスタック深度検証（opt-level=0）：5/5 通過"
