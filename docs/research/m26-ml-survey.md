# M26 段 1　機械学習の機能の調査と検証の要約（2026-12-18）

ADR-250 の根拠。調査は別のセッションで行い（リポジトリを変えない規約）、ここには結果の要約だけをコピーする。試したコードと見比べの画像はリポジトリに入れていない（手元のモデルの置き場所などを含むため）。方針は ADR-249 (3)。

## 前提と、試せなかったこと

- 測った環境：Apple M4 Max（16 コア、ANE 38 TOPS、GPU 40 コア）、macOS 26.7。**M1 相当の値は測っていない**（下の「M1 の見積もり」は ANE を 3.5 倍、GPU を 6 倍遅いとした目安）。
- **利用者の写真では試していない**（写真の App のライブラリは OS の権限で読めなかった）。代わりに、写真は画像処理のライブラリの見本の画像、イラストは公開の見本の透過のキャラクター画像を背景に重ねたもので試し、正解のアルファ（IoU・平均の誤差）や元の背景（修復の PSNR）と比べた。
- モデルは新しく取ってきていない。手元に既にあったもの（BiRefNet・ToonOut・Real-ESRGAN・アニメ向けの LaMa・SAM ViT-B）と OS の API だけを使った。

## 候補ごとの結果

| 候補 | 品質 | 時間（M4 Max） | 形 | ライセンス・大きさ | 推奨 |
|---|---|---|---|---|---|
| 被写体の選択・背景の削除（Vision の前景のマスク） | 写真はきれい。イラストは IoU 0.944〜0.990。髪の近くで背景を含むことがある | 24MP で 125〜180 ms（2 回目からは小さな画像で 15 ms）。M1 の見積もり 0.4〜0.6 s | OS の API（ANE か GPU） | 同梱なし | 入れる（1 番目） |
| 人物の選択（Vision の人物のマスク） | 写真の人物は髪まで細かい。イラストの人物はほぼ取れない | 0.1〜2.2 s | OS の API | 同梱なし | 前景のマスクに足す |
| 高品質の切り抜き（BiRefNet） | イラストで IoU 0.987〜0.996 | PyTorch・GPU で 1024² 0.45 s | モデルの同梱。Core ML へは `deform_conv2d` の書き換えが要る（Core ML での時間・メモリは未計測） | MIT。fp16 で 444 MB（lite は約 1/5。lite は未試験） | 4 番目 |
| クリックで選ぶ（SAM） | 意図した物が取れることが多い。小さい物は外すことがある | 符号化 0.28〜0.33 s、クリックごと 8〜70 ms | モデルの同梱 | Apache-2.0。**試したのは SAM ViT-B で、SAM 2.1 tiny（Apple の Core ML 版）は未確認** | 3 番目（M21 と合わせて） |
| 内容に応じた修復（LaMa） | 線が自然につながる。古典的な方法（Telea・FSR）はぼやけて使えない。範囲の PSNR は LaMa 15.5〜21.1 dB、古典 13〜18.7 dB | Core ML（fp16）で 512²：GPU 61 ms、ANE 147 ms。ANE の初回の準備に約 10 s（毎回別の場所にコンパイルしたため。決まった場所なら OS が保持する見込み） | モデルの同梱。FFT を含むが Core ML にそのまま変換できた | 元の big-lama は Apache-2.0（Core ML fp16 で約 99 MB、6 ビットの減色版は約 40 MB）。試したアニメ向けのバージョンは配布元の表記がなく不確か | 2 番目（M23 と合わせて） |
| 超解像（Real-ESRGAN） | イラストはきれい。写真は細部を作り足し、画像のような質感になる | 1500×1000 → 24MP で約 2〜6 s | モデルの同梱 | BSD-3-Clause はコード（重みの別の表記は見つからなかった）。Core ML fp16 で 9〜33 MB | 後回し |
| 超解像（OS の `VTSuperResolutionScaler`） | 未試験（OS が模型を別に取ってくる必要がある） | — | OS の API | — | 試すなら取得の承認が要る |
| ノイズ除去 | OS に静止画向けの API がない。機械学習のモデルは未試験。非局所平均は +1.5〜4 dB | 非局所平均 24MP で 2.3 s | モデルの同梱（NAFNet・SCUNet） | MIT・Apache-2.0（どちらも上流の表記は未確認） | 先に決定的な操作をエンジンに作る |
| 自動補正の提案（Core Image の `autoAdjustmentFilters`） | 値を返すだけで、機械学習ではなく経験則 | 0.1〜0.5 s | OS の API | — | 入れない（M19 の決定的な自動補正で足りる） |
| 傾きの提案（Vision の `VNDetectHorizonRequest`） | 既知の角度で回した写真で、誤差はおおむね ±1° | 15 ms | OS の API | — | M19 の回転に任意で |

## 分かったこと

1. **OS の計算は、同じ Mac・同じ OS でも装置で値が変わる。** Vision の前景のマスクは ANE と GPU で 0.73% の画素が違い（最大 241/255）、Core ML の LaMa は 8 ビットの画素の 65〜70%（最大 4/255）、Real-ESRGAN は 88%（最大 27/255）が違った。同じ装置の繰り返しは同じ値。ADR-249 (3) の「1 回だけ計算して固定の素材にする」は必要。
2. **固定の素材は小さい。** マスクは 24MP でも Gray8 の PNG で 0.1〜0.5 MB、修復は範囲の外接矩形だけで数十 KB〜数 MB。超解像だけが全体の画像（24MP で 19 MB）。
3. **機械学習の計算のメモリは Rust の確保器の外**（Core ML・Vision が持つ）で、Core ML の推論は途中で止められない。NFR-17 の予算と中止のためには、見積もりで数えるか、SVG のワーカー（ADR-164）と同じく別のプロセスで走らせる形が要る。

## 固定の素材として持つ形（案。M26 段 2 の計画で決める）

- 素材：マスク（Gray8 の PNG）と画像（RGB8・RGBA8 の PNG。修復は範囲の矩形と置く位置）。読みは固定のデコーダなので決定的。
- 台帳：アンカー（editing.md §9.4）と同じく `blobs` に載せ、作った記録（生成側とバージョン、OS のバージョン、装置、計算に使った入力の値のダイジェスト、引数、時刻）を持つ。文書は `InputRole::Fixed { hash }` で指し、記録は文書に入れない。
- 作り直し：勝手には計算し直さない。入力の値が記録と違ったら、今の素材のまま描いて［作り直す］を出す。作り直すと新しい素材・新しいバージョンになる。
- 一括・レシピ：レシピには生成側と引数を書き、適用するときに 1 件ずつ計算して素材を置く案（今は Fixed を使うレシピを拒否している。M20 と一緒に決める）。

## 出典（ライセンス・大きさの裏取り）

- [big-lama の README（apache-2.0）](https://huggingface.co/smartywu/big-lama/blob/main/README.md)・[advimman/lama](https://github.com/advimman/lama)・[MI-GAN](https://github.com/Picsart-AI-Research/MI-GAN)・[LaMa の Core ML バージョン](https://huggingface.co/mlboydaisuke/LaMa-CoreML)・[LaMa の 6 ビット減色の Core ML バージョン](https://huggingface.co/Dadm-n/lama-dilated-coreml)
- [Apple の coreml-sam2.1-tiny](https://huggingface.co/apple/coreml-sam2.1-tiny)・[coreml-sam2.1-large](https://huggingface.co/apple/coreml-sam2.1-large)・[Apple の coreml-depth-anything-v2-small](https://huggingface.co/apple/coreml-depth-anything-v2-small)
- [BiRefNet](https://github.com/ZhengPeng7/BiRefNet)・[BiRefNet Lite の Core ML バージョン](https://huggingface.co/metaclass/birefnet-lite-coreml)
- [Real-ESRGAN の論文](https://arxiv.org/pdf/2107.10833)・[SCUNet](https://github.com/cszn/SCUNet)・[NAFNet-DeNoise（Qualcomm AI Hub）](https://aihub.qualcomm.com/iot/models/nafnet_denoise)
