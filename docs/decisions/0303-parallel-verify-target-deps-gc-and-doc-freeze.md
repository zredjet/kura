---
id: ADR-303
title: 並列 Rust テストランナー・target 予算管理・摩擦台帳修復・R9 文書凍結
status: active
date: 2027-01-02
supersedes: []
superseded_by: null
specs:
  - SPEC-DEV-003
  - SPEC-DEV-005
  - SPEC-DEV-008
  - SPEC-DATA-001
related_paths:
  - scripts/verify-rust.mjs
  - scripts/target-gc.mjs
  - scripts/friction-ledger.mjs
  - scripts/check-ratchet.mjs
  - docs/current/roadmap.md
  - docs/current/data-model-addendum.md
---

# ADR-303: 並列 Rust テストランナー・target 予算管理・摩擦台帳修復・R9 文書凍結

## 背景

Wave 2 完了時点（`23d3cf3`）で、以下の開発生産性ボトルネックが実測された：
- `cargo test --workspace` が 39 本のテストバイナリを完全直列実行し 164.20 秒を要していた（最長バイナリは `kura-core --lib` 41.78 秒）。
- `target/` が 192 GB（`incremental/` 136 GB、`deps/` 39 GB）へ肥大化し、`--days 7` の既定 GC では直近 7 日以内の世代が保護され回収 0 GB になっていた。また `deps/` は 6,425/6,426 件が歴史的 `.fingerprint/` と一致しており、単独削除ではなく `cargo-sweep` への委譲が最も安全であった。
- `scripts/friction-ledger.mjs` が `~/.gemini/antigravity/brain` 配下の非トランスクリプト JSON 55,000+ 件でファイル数予算（2,000 件）を枯渇させ `sessionsMatched=0` となっていた。
- `docs/roadmap.md`（100 edits/30d）等のレガシー巨大文書 5 本が未凍結のまま追記され続けていた。

## 決定

1. **2 レーン隔離並列 Rust テストランナー（`scripts/verify-rust.mjs`）**：
   - `cargo test --workspace --no-run --message-format=json` と事前 `--list` / `--ignored --list` により期待件数を確定し、並列レーンと排他レーン（全 4 本の `#[global_allocator]` バイナリ、`kura-devtools`、`svg_worker`、`kura-core --lib tools::tests::`、`kura-app --lib`）へ分離実行する。
   - 終了後に全バイナリの厳密パリティ（`passed == expectedRunnable && ignored == expectedIgnored && failed == 0 && filteredOut == 0`）を検証し、続けて `cargo test --workspace --doc` を必ず実行する。
   - 併せて `bench_edit/mem.rs` の固定一時ディレクトリ衝突を PID 固有化し、`kura-core` `test_conn()` および `kura-core-test-support::create_test_library` に移行済みテンプレート DB 複製ヘルパ（フレッシュ作成との等価性契約テスト付き）を導入する。
2. **`target/` 予算管理と `cargo-sweep` 委譲（ADR-301 の運用拡張）**：
   - `scripts/target-gc.mjs` に `--check-budget` / `--budget-gb`（非破壊の総容量・内訳レポート）および `--sweep-deps`（Cargo ロック検証付きで `cargo sweep --time <days>` へ安全委譲）を追加する。
3. **`scripts/friction-ledger.mjs` の 4 段パイプライン化と安全キャッシュ**：
   - 発見→ソース別事前フィルタ（Antigravity は `.system_generated/logs/transcript.jsonl` のみ保持し `steps/` 等を枝刈り）→グローバル `mtimeMs` 降順ソート→予算割当の順に分離し、Codex JSON 文字列 `arguments` に対応するとともに、ホスト生パス非保存・日別バケット型の増分キャッシュを導入する。
4. **R9（レガシー巨大文書 5 本の追記禁止ラチェット）と正本移管**：
   - `docs/{architecture,data-model,design,editing,roadmap}.md` の行数＋UTF-8 バイト数を `scripts/ratchet-baselines.json` の `legacyDocLimits` へ固定し、純増を禁止する。現行追記先は `docs/current/roadmap.md`（`SPEC-DEV-008`）および `docs/current/data-model-addendum.md`（`SPEC-DATA-001`）とし、`CLAUDE.md`・`.claude/rules/database.md` を整合更新する。
