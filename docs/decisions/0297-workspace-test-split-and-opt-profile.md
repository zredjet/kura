---
id: ADR-297
title: ワークスペースのテスト分離・テスト時最適化と Swift テスト編入
status: active
date: 2027-01-02
supersedes: []
superseded_by: null
specs:
  - SPEC-DEV-001
  - SPEC-DEV-002
  - SPEC-DEV-006
related_paths:
  - Cargo.toml
  - crates/kura-engine/
  - crates/kura-test-support/
  - crates/kura-engine-tests/
  - crates/kura-core/Cargo.toml
  - scripts/check-debug-stack.sh
  - scripts/check-engine-features.sh
  - .github/workflows/ci.yml
  - .claude/rules/engine.md
  - .claude/skills/verify/SKILL.md
---

# ADR-297: ワークスペースのテスト分離・テスト時最適化と Swift テスト編入

## 判断

1. **テスト支援と結合テストを `kura-engine` から 2 クレートへ分離する（`SPEC-DEV-001`）**：
   - `crates/kura-test-support/`：`testing.rs`・`testing/`（21 ファイル＋`bench/`）・`testfiles.rs`・`model/build.rs`（`model_build`）を移設。`kura-engine` には本番・`InputGen` が参照する `testgen.rs`・`font_gen.rs` と `#[cfg(test)] pub(crate) mod test_helpers;` のみを残す。
   - `crates/kura-engine-tests/`：結合テスト（直下 96 ファイル・サブディレクトリ含め計 119 ファイル、10 本の `[[test]]` バイナリ構成と `autotests = false` を維持）と、循環 dev 依存を避けるため差分化コーデックテスト（`codec_diff/`）および `kura-test-support` 依存のブラックボックス単体テスト（`engine_unit_compat/`）を移設。
   - **不動資産の維持**：`crates/kura-engine/goldens*`・`fixtures/`・`tests/vectors/` は `scripts/check-goldens-append-only.sh` の契約を守るため 1 バイトも動かさない。
   - **決定性・境界の継承**：`clippy.toml` を 3 クレート同一内容に保ち（`rules::clippy_toml_matches_engine`）、`suite` とゴールデン 5 バイナリに `#![forbid(unsafe_code)]` を付与し、`PartialValue::value()` と `Value::chunks()` は `pub(crate)` を維持する。
   - **feature 集合統一と `specta` 非漏洩**：`kura-test-support` は `kura-engine` を `default-features = false` で依存し（`[dev-dependencies]` のみ `kura-engine.workspace = true`）、`kura-engine-tests` と `kura-core` は `default = ["specta", "kura-engine/default"]` とすることで、`--workspace`・`-p kura-engine-tests`・`-p kura-core` 間の `kura-engine` 二重コンパイルと `kura-core --no-default-features` / `fuzz/` への `specta` 漏洩を同時に防ぐ。
2. **`kura-codec` の切り出しは今回見送る**：
   - 計画 `/tri-review`（3 者一致）により、純粋リーフ層が `kura-engine/src` の 10% 未満であり、`vorbis/block.rs` の `par_blocks`（`audio::source::read_mode` 伝搬）、`png_write`/`flac_read`/`aac` の内部型依存、`vorbis/mod.rs` の FMA ファイル数監視、`vorbis/oracle.rs`、および `scripts/third-party-licenses.mjs` の BSD-3-Clause 帰属と衝突することを確認したため、分割しない。
3. **共有 `target/debug/` 上の `[profile.test.package.kura-engine] opt-level = 2` を採用する（`SPEC-DEV-002`）**：
   - `dev` プロファイル（`pnpm tauri dev`・`cargo check`）は `opt-level = 0` のまま維持し、`test` プロファイルの `kura-engine` のみ `opt-level = 2` とする。
   - 2 MiB デバッグスタック前提の再帰深度テスト 5 件（SVG・`digest`・`doc`・`stateful`・`aseprite`）は `scripts/check-debug-stack.sh` により `opt-level = 0` で厳密件数（3 + 2 件）検証する。
   - `kura-core` の `solve_tests::the_boundary_decides_by_the_estimate` に潜んでいた `Viewport::audio_idle()`（`work: true`）由来の時間依存レースを `work: false` へ修正し、ゲート判定を決定的にした。
4. **Swift `KuraMacTests`（18 件）を `/verify`（macOS Track A）と CI `macos` ジョブへ編入する（`SPEC-DEV-006`）**。`.gitignore` に `/crates/kura-mac/swift/.build/` を追加する。

## 実測根拠（Apple Silicon・2027-01-02）

| 対象 | 変更前（`opt=0`） | `opt-level = 1` | **採用 `opt-level = 2`** | 倍率 |
|---|---:|---:|---:|---:|
| `kura-engine --lib`（実行） | 49.42s | 4.38s | **2.31s** | 21.4x |
| ゴールデン 5 バイナリ（実行） | 9.13s | 1.84s | **0.92s** | 9.9x |
| ヒープ計測 4 バイナリ（実行） | 113.16s | 25.32s | **20.08s** | 5.6x |
| `suite`（heavy + rest） | 211.10s | 36.92s | **27.71s** | 7.6x |
| `kura-devtools`（`bench_edit` 含む） | 98.79s | 34.82s | **28.53s** | 3.5x |
| ワークスペース純テスト合計 | 約 585s | 約 192s | **約 165s** | **約 3.5x** |
| `ops/audio/gain.rs` 1 行編集 → 単体実行 | — | 5.48s | **5.00s** | — |
| `scripts/check-debug-stack.sh`（`opt=0`） | — | — | **5/5 通過（0.45s 実行）** | — |
| `swift test`（`KuraMacTests`） | 未編入 | — | **18/18 通過（0.58s）** | — |

## 検討した代案

- 別プロファイル `[profile.verify]`（`target/verify/`）：`target/` が +30〜60 GB 膨張し `swift-rs` も二重ビルドになるため却下。
- `kura-codec` 独立クレート化：上記の結合度とライセンス帰属のコストに見合わず、`opt-level = 2` で `codec/` 全 79.4K 行も同時に最適化できるため見送り。
- `kura-test-support` に `[profile.dev]` `opt-level = 2` を付ける案：日常の `ops/` 編集サイクルを遅くするため不採用。
