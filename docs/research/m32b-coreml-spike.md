# M32b 実機 Core ML ベンチマーク・スパイク報告（2026-12-31）

ADR-288 の根拠。M32b-1 着手前に実機 Apple Silicon 上で 3 モデル群（LaMa 修復・SAM 2.1 クリック選択・BiRefNet 高品質切り抜き）のパーミッシブライセンス候補を取得・コンパイル・`MLModelDescription` 検査・実推論ベンチマーク・`env -i` 互換検証まで実施した記録。

## 1. 計測環境

- OS：macOS 26.7（Build `25G229`）
- チップ：Apple M4 Max（CPU 16 コア、RAM 128 GiB）
- Swift：Apple Swift 6.4.4（Xcode 27.3 / `xcrun coremlcompiler`）
- 備考：標準ターミナルサンドボックス内では Core ML の Metal／ANE IPC が `IOSurfaceSharedEventAddEventListener failed: 10000003` で失敗し 15.7 倍遅い CPU フォールバック（`LaMa512` 1,029.5 ms vs 65.7 ms）が起きるため、ベンチマークは非サンドボックス実機実行で計測した。

## 2. モデル選定と却下候補

ライセンス未記載の `Dadm-n/lama-dilated-coreml` および配布元表記不明のアニメ向け LaMa は採用対象外とし、明示的なパーミッシブライセンス（`Apache-2.0` / `MIT`）とピン留めコミット SHA を備える候補のみを実機検証した。

| モデル ID | 採用候補（ピン留めコミット） | ライセンス | ダウンロード容量 | `.mlmodelc` 容量 | 固定 `MLComputeUnits` | 判定 |
|---|---|---|---:|---:|---|---|
| `coreml.lama/1` | `heypatkay/solume-big-lama-coreml` @ `c4358e4356b4c576a7fbfaabf27b5ffd5d9d7758`（`lama/LaMa512.mlpackage`） | Apache-2.0 | 103.4 MB | 約 99 MiB（103.8 MB） | **`.cpuAndGPU`** | **採用**（ウォームロード 127.8 ms・推論 53.8 ms・ピーク RSS 244.0 MB・修復 L1 0.0026） |
| `coreml.sam2/1` | `apple/coreml-sam2.1-tiny` @ `39ae0a8a83e5e6cd196e804bf7cccc5f8171f306`（ImageEncoder / PromptEncoder / MaskDecoder の 3 パッケージ） | Apache-2.0 | 79.6 MB | 約 76 MiB（79.6 MB） | ImageEncoder: **`.cpuAndNeuralEngine`**<br>Prompt / MaskDecoder: **`.cpuOnly`**（または `.cpuAndGPU`） | **採用**（Apple 公式。ImageEncoder 120 ms / 74.6 MB RSS、新鮮子プロセス 1 クリック E2E **119〜147 ms**） |
| `coreml.birefnet/1` | `Thuul/birefnet-lite-coreml` @ `4b516d95f0034632196f7068caad47a8f8bc8e6a`（precompiled `birefnet-lite.mlmodelc`） | MIT（データセット注記あり） | 99.0 MB | 約 94.5 MiB（99.0 MB） | **`.cpuAndGPU`** | **採用**（ウォームロード 86.1 ms・推論 73.3 ms・ピーク RSS 239.5 MB・precompiled のため初回コンパイル不要） |

採用 3 モデルのダウンロード元合計は **282.1 MB（269.0 MiB）**、コンパイル後の合計ディスク占有量は **約 270 MiB（282.4 MB、実機コンパイル後 273〜282 MB 目安）**。

### 却下した候補と理由

- **`LaMa1024.mlpackage`**（`heypatkay/solume-big-lama-coreml`）：fp16 オーバーフローにより `.cpuAndGPU` で **NaN 出力（クラッシュ）**、`.all` で毎回 `ANECCompile()` 失敗（初回 245.5 秒・ウォーム 7.1 秒・暗色破損 L1 = 0.4677）、`.cpuAndNeuralEngine` でも暗色破損（L1 = 0.4648）、`.cpuOnly` も 4.5 秒かつ品質 15 倍劣化。**絶対に採用しない。**
- **`LaMa512.mlpackage` の `.cpuAndNeuralEngine` 指定**：ANE 上でマゼンタ色の破損修復（L1 = 0.2100）が発生するため禁止し、**`.cpuAndGPU` 固定**とする。
- **`metaclass/birefnet-lite-coreml`**（`fp16compute-fp32io/r1`）：`.all` で `Error in building plan.` により推論失敗、`.cpuAndNeuralEngine` で `ANECCompile()` 失敗＋**5,668 MB RSS**、`.cpuAndGPU` も 97.1 ms と `Thuul`（73.3 ms）より遅くサイズ面でも不利なため却下。
- **無ライセンス・ライセンス不記載候補**（`dreMaz/AnimeMangaInpainting`、`Dadm-n/lama-dilated-coreml`）：配布ライセンスが不備のため除外。
- **参考代替**（`mlboydaisuke/LaMa-CoreML` @ `418f3060...`、fp32 800×800 BGRA、Apache-2.0）：`.cpuAndGPU` で 143 ms・459 MB RSS・外部差分厳密 0.0 で健全だが、重み 216.6 MB と約 2 倍重いため第一候補は `LaMa512` とする。

> **BiRefNet ライセンス・データセット開示注記**：`Thuul/birefnet-lite-coreml` および上流 `ZhengPeng7/BiRefNet_lite` はモデル重み自体を MIT ライセンス（商用利用可）と明記しているが、学習用データセットの一部に研究・非商用限定のものが含まれる点も上流 README に開示されている。Kura では設定画面の「AIモデル」タブ上にこの注記を常時表示する。

## 3. 実測テンソル仕様（`MLModelDescription`）

- **`LaMa512.mlmodelc`**：入力 `image: Float32[1, 3, 512, 512]`（RGB `[0, 1]`）、`mask: Float32[1, 1, 512, 512]`（`1` = 修復対象）／出力 `result: Float16[1, 3, 512, 512]`。
- **`SAM2_1TinyImageEncoderFLOAT16.mlmodelc`**：入力 `image: BGRA 1024×1024`／出力 `feats_s0: Float16[1, 32, 256, 256]`（4 MiB）、`feats_s1: Float16[1, 64, 128, 128]`（2 MiB）、`image_embedding: Float16[1, 256, 64, 64]`（2 MiB）。合計ちょうど **8,388,608 B（8.00 MiB）**。
- **`SAM2_1TinyPromptEncoderFLOAT16.mlmodelc`**：入力 `points: Float16[1, 1..16, 2]`、`labels: Float16[1, 1..16]`／出力 **複数形** `dense_embeddings`・`sparse_embeddings`。
- **`SAM2_1TinyMaskDecoderFLOAT16.mlmodelc`**：入力 **単数形** `dense_embedding`・`sparse_embedding`（列挙 `[1, 2..15, 256]`）・`feats_s0`・`feats_s1`・`image_embedding`／出力 `low_res_masks: Float16[1, 3, 256, 256]`、`scores: Float16[1, 3]`。
- **`birefnet-lite.mlmodelc`（Thuul）**：入力 `image: Float32[1, 3, 1024, 1024]`（ImageNet 正規化）／出力 `logits: Float32[1, 1, 1024, 1024]`（sigmoid 適用）。

## 4. SAM 2.1 二段階 `staging/` キャッシュと計算装置ピン留め

- ImageEncoder の 3 テンソル（ちょうど **8.00 MiB**）を `staging/` 配下へ生 `Float16` 書き出しする時間は **3.09 ms**、新鮮な別プロセスからの再読込時間は **0.78〜0.99 ms**。
- `MaskDecoder` に `.all` を指定すると毎回 **約 1,080 ms** の固定リロード遅延が発生するため、`.cpuOnly`（新鮮子プロセス 1 クリック E2E **119.2〜146.8 ms**・RSS 166 MB）または `.cpuAndGPU`（E2E **175.6 ms**・同一バッチ内追加クリック **7.5 ms**・RSS 114 MB）にピン留めする。
- これにより **常駐 ML ワーカーデーモンを一切導入せず**、既存の使い捨てサブプロセス `--kura-ml-worker`（終了時に 100% OS メモリ返却）のまま対話クリック選択を実現できる。

## 5. `env_clear()`（`env -i PATH=/usr/bin:/bin LC_ALL=C`）互換検証

`tools::run_binary_kill` が行う環境変数消去（`env -i PATH=/usr/bin:/bin LC_ALL=C`）の下で全採用モデルと各計算装置を実機検証した。

- `LaMa512`（`.cpuAndGPU`）：通常 127.8 ms / 53.8 ms → `env -i` **123.8 ms / 53.8 ms**（劣化ゼロ）
- `SAM 2.1 ImageEncoder`（`.cpuAndNeuralEngine`）：通常 30.2 ms / 128.4 ms → `env -i` **44.4 ms / 120.3 ms**（劣化ゼロ）
- `SAM 2.1 Decoder`（`.cpuOnly` / `.cpuAndGPU`）：通常 E2E 146.8 ms / 175.6 ms → `env -i` **119.2 ms / 174.7 ms**（劣化ゼロ）
- `Thuul BiRefNet`（`.cpuAndGPU` / `.cpuAndNeuralEngine`）：通常 86.1 ms / 73.3 ms → `env -i` **83.0 ms / 73.7 ms**（ANE 再コンパイルなし・劣化ゼロ）

したがって `tools::run_binary_kill` の `env_clear()` はそのまま維持する（注：まっさらなマシンでの初回コールドコンパイル時の ANE キャッシュ挙動は M32b-2..4 の実機結合試験でも確認する）。また M32b-2..4 の Swift 推論ヘルパでは全出力テンソルに対して `isFinite` 検証を必須とし、NaN／Inf 出力を型付きエラーで即遮断する。
