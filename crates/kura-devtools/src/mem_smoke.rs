//! メモリの見積もりの煙のテスト（docs/editing.md §12・NFR-17。段 10）。固定の小さな入力で、読む・描く・書くの通しを
//! 子プロセスで回し、`/usr/bin/time -l` の peak memory footprint から基準（同じ子で、ファイルに触れる前に終えるもの）を引いた量が、
//! エンジンの見積もり（`Engine::estimate`）× 1.25 ＋ 4 MiB 以下であることを確かめる。読む段だけの量も、読む段の見積もりと
//! 照らす。コーデック・操作の作業領域の倍率が実装の変更で黙って足りなくなるのを、macOS の CI で捕まえる（倍率そのものの
//! 実測と大きな入力は bench edit）。
//!
//! M13 段 1 のケース `audio-60min-step`（60 分の合成の源の音声に 1 手。E41 の実測）は重いので、別のテスト
//! `audio_60min_step_stays_within_n`（`#[ignore]`。`--release` で回す）にした。判定は N（源の LRU の上限 ＋ 64 MiB）と、範囲の
//! 描画の見積もり（＋ キャッシュが数える源の LRU）× 1.25 ＋ 4 MiB。
//!
//! M13 段 2 のケース `audio-60min-analyze`（60 分・48 kHz ステレオの 16 ビットの WAV を流して解析する。値を持たない）も重いので、
//! 別のテスト `audio_60min_analyze_stays_within_n`（`#[ignore]`。`--release` で回す）にした。判定は N（96 MiB）と、解析のジョブの
//! 見積もり（`kura_core::analysis::job::estimate_stream`）× 1.25 ＋ 4 MiB。
//!
//! M13 段 3 のケース `audio-60min-save`（60 分の合成の源の音声を FLAC・ogg q5・WAV に流して書く。値も書いたバイト列も持たない）も
//! 重いので、別のテスト `audio_60min_save_stays_within_n`（`#[ignore]`。`--release` で回す）にした。判定は N（源の LRU の上限 ＋
//! 128 MiB）と、保存の見積もり（`EstimateSpec::stream`）× 1.25 ＋ 4 MiB。
//!
//! M13 段 4C のケース `audio-editor-60min`（60 分・48 kHz ステレオの 16 ビットの WAV をアプリの取り込みのジョブでライブラリに
//! 入れ、kura-core のエディタで区間の表示で開いて gain・fade・trim の終わり・ループ点の手を当て、裏の仕事を済ませる）も重いので、
//! 別のテスト `audio_editor_60min_stays_within_n`（`#[ignore]`。`--release` で回す）にした。判定は N（保存の N ＋ 持ち続ける分の
//! 上限 70 MiB）と、エディタの見積もり（キャッシュ ＋ 確保の見積もりのピーク ＋ 持ち続ける分）× 1.25 ＋ 4 MiB。
//!
//! M17 段 9：小さいケースに最小位相のイコライザ（状態の表の道）の `wav-eq-minimum-flac` を足した。重いケースは、60 分の保存の
//! 文書の正規化の前に 8 段のイコライザ（最小位相・直線位相）を挟んだ `audio_60min_eq_save_stays_within_n`（判定は保存と同じ）と、
//! 60 分のエディタの通しのあとにイコライザを足して流し解き、アナライザのタイルとスペクトログラムの全体を頼み切る
//! `audio_editor_60min_eq_stays_within_n`（判定はエディタと同じで、N と持ち続ける分の上限にスペクトルの置き場 16 MiB を足す。
//! 持ち続ける分は 86 MiB 以下。ADR-241）。どれも `#[ignore]`。`--release` で回す。
//!
//! M18 段 3：小さいケースにリミッター（状態の表の道と、確かめて直す段の列）の `wav-limit-flac` を足した。
//! M18 段 4：動く EQ（係数の覚え。`audio.eq` v2）の `wav-eq-dynamic-flac` を足した。
//! M18 段 6：コンプ（パンチ・M/S・サイドチェーン）の `wav-compress-flac` を足した。重いケースは、60 分のエディタの通しのあとに
//! コンプを足して圧縮量の段を頼み切る `audio-editor-60min-dyn` と、10 秒の WAV 1,000 件にレシピ「コンプ → リミッター」を
//! かける一括の `batch_audio_1000_stays_within_the_budget`（ふだんは回さない）。
//!
//! 子プロセスは、このテストのバイナリ自身を `--exact mem_smoke::tests::child --ignored` で起こす（環境変数でケースと段を
//! 渡す）。`/usr/bin/time -l` がない・peak memory footprint を出さない環境（Linux）では確かめずに通す（CI の Linux の job は
//! kura-devtools を回さない）。

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::process::Command;

    use kura_engine::codec::CodecSet;
    use kura_engine::doc::{DecodeOptions, InputId, OutputId};
    use kura_engine::render::estimate::{EstimateSpec, MemoryEstimate, Sink, Source};
    use kura_engine::render::{Engine, InputValue};
    use kura_engine::testfiles::{AseCel, AseFrame, AseLayer, FileGen};
    use kura_engine::testgen::InputGen;
    use kura_engine::testing::single_node_graph;
    use kura_engine::value::PixelFormat;
    use kura_engine::{Digest, Graph, NoMonitor, Value};
    use serde_json::json;

    /// 子プロセスに渡す「ケース:段」（段は `base`・`decode`・`run`）。
    const CASE_ENV: &str = "KURA_MEM_SMOKE_CASE";
    /// 子プロセスに渡す入力のファイル。
    const FILE_ENV: &str = "KURA_MEM_SMOKE_FILE";
    /// 描くプールのスレッドの数（見積もりの並列の数と同じ）。
    const TASKS: usize = 3;
    const MIB: u64 = 1 << 20;
    /// 余裕：見積もりの 1.25 倍 ＋ 4 MiB（アロケータの断片・テストの枠組み・スレッドのスタック・タイル 1 枚ぶんの一時の領域）。
    fn bound(estimate: u64) -> u64 {
        estimate * 5 / 4 + 4 * MIB
    }

    /// ケース：入力のファイル（とその形式）、文書、書き出しの形式と設定。
    struct Case {
        name: &'static str,
        input: Input,
        format_in: &'static str,
        graph: fn() -> Graph,
        format_out: &'static str,
        opts: fn() -> serde_json::Value,
    }

    /// 入力のファイルの作り方。
    enum Input {
        /// 値を `format_in`・設定で書いたもの。
        Encoded {
            value: fn() -> Value,
            write_opts: fn() -> serde_json::Value,
        },
        /// そのままのバイト列（エンジンが書けない形式。aseprite）。
        Bytes(fn() -> Vec<u8>),
    }

    impl Input {
        fn bytes(&self, format: &str) -> Vec<u8> {
            match self {
                Self::Encoded { value, write_opts } => {
                    CodecSet::pinned()
                        .encode_bytes(&value(), format, &write_opts(), &NoMonitor)
                        .unwrap()
                        .0
                }
                Self::Bytes(make) => make(),
            }
        }
    }

    /// 層の多いアニメの aseprite（256² の RGBA・8 層・4 フレーム。フレーム 1 からは、層 0〜3 がフレーム 0 のセルへのリンクで、
    /// 層 4〜7 は新しいセル）。セルはどれもキャンバスいっぱいの圧縮した画像。
    fn layered_aseprite() -> Vec<u8> {
        let cel = |layer: u16, kind: u16| AseCel {
            layer,
            x: 0,
            y: 0,
            opacity: 255,
            z: 0,
            kind,
            w: 256,
            h: 256,
            link: 0,
            flip: false,
        };
        FileGen::Aseprite {
            w: 256,
            h: 256,
            depth: 32,
            flags: 1,
            transparent: 0,
            palette_len: 2,
            layers: (0..8)
                .map(|_| AseLayer {
                    flags: 1,
                    kind: 0,
                    level: 0,
                    blend: 0,
                    opacity: 200,
                })
                .collect(),
            frames: (0..4)
                .map(|f| AseFrame {
                    duration: 100,
                    cels: (0..8)
                        .map(|l| cel(l, if f > 0 && l < 4 { 1 } else { 2 }))
                        .collect(),
                })
                .collect(),
            tileset: None,
            tags: vec![],
            slices: vec![],
            seed: 4,
            opaque_palette: false,
        }
        .bytes()
        .unwrap()
    }

    fn cases() -> Vec<Case> {
        vec![
            // プログレッシブの JPEG の読み（値の 3 倍）・回転・平滑な縮小・PNG の書き（fast は 4 倍）
            Case {
                name: "jpeg-rotate-resize-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 1536,
                            h: 1024,
                            seed: 1,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90, "progressive": true }),
                },
                format_in: "jpeg",
                graph: || {
                    let mut g =
                        single_node_graph("image.rotate90", 1, json!({ "turn": "cw" })).unwrap();
                    g.push_linear(
                        "image.resize",
                        1,
                        json!({ "width": { "px": 512 }, "height": "auto", "filter": "lanczos3" }),
                        0,
                    )
                    .unwrap();
                    g
                },
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            // PNG の読み・Indexed8 への減色（作業領域が値の数十倍）・PNG の書き
            Case {
                name: "png-indexed8-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Noise {
                            w: 256,
                            h: 256,
                            fmt: PixelFormat::Rgb8,
                            seed: 2,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({}),
                },
                format_in: "png",
                graph: || {
                    single_node_graph(
                        "image.convert",
                        1,
                        json!({ "format": "indexed8", "colors": 256, "dither": "errorDiffusion", "matte": [255, 255, 255] }),
                    )
                    .unwrap()
                },
                format_out: "png",
                opts: || json!({}),
            },
            // WAV の読み・音量・Ogg Vorbis の書き（値の 1.8 倍）
            Case {
                name: "wav-gain-ogg",
                input: Input::Encoded {
                    value: || {
                        InputGen::AudioNoise {
                            rate: 44_100,
                            channels: 2,
                            frames: 44_100 * 4,
                            seed: 3,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({}),
                },
                format_in: "wav",
                graph: || single_node_graph("audio.gain", 1, json!({ "db": -3.0 })).unwrap(),
                format_out: "ogg",
                opts: || json!({ "quality": 5 }),
            },
            // WAV の読み・直線位相のイコライザ（M/S の組・65,537 タップ：FFT の作業列・H・設計の一時の領域。M17 段 7）・WAV の書き
            Case {
                name: "wav-eq-linear-wav",
                input: Input::Encoded {
                    value: || {
                        InputGen::AudioNoise {
                            rate: 48_000,
                            channels: 2,
                            frames: 48_000 * 4,
                            seed: 4,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({}),
                },
                format_in: "wav",
                graph: || {
                    single_node_graph(
                        "audio.eq",
                        1,
                        json!({ "bands": [{ "type": "bell", "freq": 30.0, "gainDb": 4.0, "q": 2.0, "channel": "mid" }],
                            "phase": "linear", "gainDb": 0.0 }),
                    )
                    .unwrap()
                },
                format_out: "wav",
                opts: || json!({}),
            },
            // WAV の読み・最小位相のイコライザ（8 段。M/S・左右の帯を含む。状態の表の道：流し解きの表と区切りの状態。M17 段 9）・
            // FLAC の書き
            Case {
                name: "wav-eq-minimum-flac",
                input: Input::Encoded {
                    value: || {
                        InputGen::AudioNoise {
                            rate: 48_000,
                            channels: 2,
                            frames: 48_000 * 4,
                            seed: 5,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({}),
                },
                format_in: "wav",
                graph: || {
                    single_node_graph(
                        "audio.eq",
                        1,
                        json!({ "bands": [
                            { "type": "lowCut", "freq": 40.0, "slope": 24 },
                            { "type": "lowShelf", "freq": 150.0, "gainDb": 4.0, "q": 0.707 },
                            { "type": "bell", "freq": 600.0, "gainDb": -6.0, "q": 2.0, "channel": "mid" },
                            { "type": "highShelf", "freq": 2_500.0, "gainDb": 3.0, "q": 0.707, "channel": "side" },
                            { "type": "bell", "freq": 1_200.0, "gainDb": 2.5, "q": 1.0, "channel": "left" },
                            { "type": "bell", "freq": 5_000.0, "gainDb": -3.0, "q": 0.7 },
                            { "type": "bell", "freq": 9_000.0, "gainDb": 2.0, "q": 1.2, "channel": "right" },
                            { "type": "highCut", "freq": 16_000.0, "slope": 12 }
                        ], "phase": "minimum", "gainDb": -1.0 }),
                    )
                    .unwrap()
                },
                format_out: "flac",
                opts: || json!({}),
            },
            // WAV の読み・リミッター（先読み 20 ms・リンク。状態の表の道と確かめて直す段の列。M18 段 3）・FLAC の書き
            Case {
                name: "wav-limit-flac",
                input: Input::Encoded {
                    value: || {
                        InputGen::AudioNoise {
                            rate: 48_000,
                            channels: 2,
                            frames: 48_000 * 4,
                            seed: 6,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({}),
                },
                format_in: "wav",
                graph: || {
                    single_node_graph(
                        "audio.limit",
                        1,
                        json!({ "ceilingDb": -1.0, "inputGainDb": 12.0, "lookaheadMs": 20.0,
                            "releaseMs": 100.0, "link": 100.0 }),
                    )
                    .unwrap()
                },
                format_out: "flac",
                opts: || json!({}),
            },
            // WAV の読み・動く EQ（M/S と L/R の動くバンド 8 つ。幅 ±30 dB で係数の覚えがいちばん多い形。状態の表の道。
            // M18 段 4）・FLAC の書き
            Case {
                name: "wav-eq-dynamic-flac",
                input: Input::Encoded {
                    value: || {
                        InputGen::AudioNoise {
                            rate: 48_000,
                            channels: 2,
                            frames: 48_000 * 4,
                            seed: 7,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({}),
                },
                format_in: "wav",
                graph: || {
                    let moving = |kind: &str, freq: f64, channel: &str, range: f64| {
                        json!({ "type": kind, "freq": freq, "gainDb": 0.0, "q": 1.0, "channel": channel,
                            "dynamic": { "thresholdDb": -40.0, "rangeDb": range, "attackMs": 1.0,
                                "releaseMs": 80.0, "ratio": 8.0 } })
                    };
                    single_node_graph(
                        "audio.eq",
                        2,
                        json!({ "bands": [
                            moving("lowShelf", 120.0, "all", -30.0),
                            moving("bell", 400.0, "mid", 30.0),
                            moving("bell", 900.0, "side", -30.0),
                            moving("bell", 2_000.0, "left", 30.0),
                            moving("bell", 3_500.0, "right", -30.0),
                            moving("bell", 5_000.0, "all", 30.0),
                            moving("bell", 7_000.0, "mid", -30.0),
                            moving("highShelf", 10_000.0, "all", -30.0),
                        ], "phase": "minimum", "gainDb": 0.0 }),
                    )
                    .unwrap()
                },
                format_out: "flac",
                opts: || json!({}),
            },
            // WAV の読み・コンプ（パンチ・実効値・比 ∞・M/S・サイドチェーンのフィルタ 2 つ・mix 80%。状態の表の道。M18 段 6）・
            // FLAC の書き
            Case {
                name: "wav-compress-flac",
                input: Input::Encoded {
                    value: || {
                        InputGen::AudioNoise {
                            rate: 48_000,
                            channels: 2,
                            frames: 48_000 * 4,
                            seed: 8,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({}),
                },
                format_in: "wav",
                graph: || {
                    single_node_graph(
                        "audio.compress",
                        1,
                        json!({ "style": "punch", "detection": "rms", "thresholdDb": -30.0, "ratio": "inf",
                            "kneeDb": 6.0, "rangeDb": 24.0, "attackMs": 1.0, "releaseMs": 120.0, "holdMs": 10.0,
                            "link": 100.0, "midSide": true, "mix": 80.0, "gainDb": 3.0,
                            "sidechain": [
                                { "type": "lowCut", "freq": 120.0, "slope": 12 },
                                { "type": "bell", "freq": 3_000.0, "gainDb": 6.0, "q": 1.0 }
                            ] }),
                    )
                    .unwrap()
                },
                format_out: "flac",
                opts: || json!({}),
            },
            // 層の多いアニメの aseprite の読み（ファイル全体 ＋ リンクが指すセル ＋ キャンバス）・反転・APNG の書き
            Case {
                name: "aseprite-flip-apng",
                input: Input::Bytes(layered_aseprite),
                format_in: "aseprite",
                graph: || {
                    single_node_graph("image.flip", 1, json!({ "axis": "horizontal" })).unwrap()
                },
                format_out: "png",
                opts: || json!({}),
            },
            // 1px の市松の 8 連結の塗りつぶし（区間の待ち行列が画素の数に比例する形。集合 2 枚 ＋ 待ち行列の上限）
            Case {
                name: "png-fill-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Checker {
                            w: 2048,
                            h: 2048,
                            fmt: PixelFormat::Gray8,
                            cell: 1,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({}),
                },
                format_in: "png",
                graph: || {
                    single_node_graph(
                        "paint.actions",
                        1,
                        json!({ "actions": [{ "type": "fill", "at": { "x": 1024, "y": 1024 },
                            "color": { "rgba": [10, 10, 10, 255] }, "tolerance": 0,
                            "connectivity": "eight", "contiguous": true, "frame": 0 }] }),
                    )
                    .unwrap()
                },
                format_out: "png",
                opts: || json!({}),
            },
            // M19 段 3：大半径ぼかし（縦帯の流しリング。r > 64）＋アンシャープマスクの作業領域
            Case {
                name: "jpeg-blur-unsharp-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 1536,
                            h: 1024,
                            seed: 9,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    let mut g =
                        single_node_graph("filter.gaussian_blur", 1, json!({ "radius": 100.0 }))
                            .unwrap();
                    g.push_linear(
                        "filter.unsharp_mask",
                        1,
                        json!({ "amount": 120.0, "radius": 100.0, "threshold": 0 }),
                        0,
                    )
                    .unwrap();
                    g
                },
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            // M19 段 4：任意の角度の回転（Lanczos3・広げる。出力タイルごとの線形窓バッファ）
            Case {
                name: "jpeg-rotate-lanczos3-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 1536,
                            h: 1024,
                            seed: 12,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    single_node_graph(
                        "image.rotate",
                        1,
                        json!({ "angle": 17.5, "canvas": "expand", "filter": "lanczos3" }),
                    )
                    .unwrap()
                },
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            // M20 段 4：幅優先順に並んだ多レイヤー疎合成（DFS 正規化＋疎な image.blank 0 B 見積もりの常時スモーク）
            Case {
                name: "jpeg-multilayer-bfs-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 1024,
                            h: 768,
                            seed: 20,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || multilayer_graph(1024, 768, 5, true, false, 0.25),
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            // M23 段 7：柔らかい筆・角度グラデーション（ブルーノイズディザ＋512 KiB LUT 閾値確認）・ぼかし筆の常時スモーク
            Case {
                name: "jpeg-soft-brush-gradient-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 512,
                            h: 384,
                            seed: 23,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || m23_soft_and_gradient_graph(512, 384),
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            // M23 段 7：動的深さ V-cycle Poisson 修復ブラシの作業領域（bbox_area * 64）常時スモーク
            Case {
                name: "jpeg-heal-poisson-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 512,
                            h: 384,
                            seed: 24,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || m23_heal_graph(512, 384, 96, 120, 90, 200, 150, None),
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            // M24 段 7：変形 4 操作（遠近の補正→自由変形 expand→ワープ 8×8→ゆがみ多ストローク）の常時スモーク
            Case {
                name: "jpeg-transform-warp-liquify-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 512,
                            h: 384,
                            seed: 25,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || m24_transform_small_ci_graph(512, 384),
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            // M25 段 7：図形（大判グラデ＋outside ストローク＋16 頂点ベジェ破線）＋4 種同時レイヤー効果の常時スモーク
            Case {
                name: "jpeg-text-shape-effects-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 512,
                            h: 384,
                            seed: 26,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || m25_text_shapes_small_ci_graph(512, 384),
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            // M26 段 5：非破壊背景削除（image.blank 透明下地＋マスク＋筆修正＋整え＋被写体カーブ）の常時スモーク
            Case {
                name: "jpeg-ml-subject-mask-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 512,
                            h: 384,
                            seed: 27,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || m26_ml_subject_small_ci_graph(512, 384),
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
        ]
    }

    /// M20 段 4 用の多レイヤー疎合成文書を作る（背景 1＋疎レイヤー `sparse_layers`［各層 ~6〜8% 非ゼロタイル、
    /// 中間層 1 つは小オーバーレイ＋ぼかし、最上層は疎マスク付き］＋調整レイヤー `sparse_layers - 1`）。
    /// `sparse_layers == 5` が §20.8 の 10 レイヤー基準構成、`10` が 20 レイヤー構成。
    fn multilayer_graph(
        w: u32,
        h: u32,
        sparse_layers: usize,
        breadth_first: bool,
        rgba_spine: bool,
        top_ev: f64,
    ) -> Graph {
        use kura_engine::doc::{Node, NodeId, PortRef};
        use kura_engine::geom::IPoint;
        use kura_engine::paint::{
            Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool,
        };

        let mut g = Graph::new_single();
        fn push_node(
            g: &mut Graph,
            op: &str,
            params: serde_json::Value,
            inputs: Vec<PortRef>,
            seed: u64,
        ) -> NodeId {
            let id = NodeId(g.next_id);
            g.next_id += 1;
            g.nodes.push(Node {
                id,
                op: op.into(),
                v: 1,
                params,
                inputs,
                seed,
                enabled: true,
                meta: None,
            });
            id
        }
        let stroke = |pts: &[(i64, i64)], size: u8, rgba: [u8; 4]| PaintAction::Stroke {
            tool: Tool::Pen,
            color: Some(PaintColor::Rgba(rgba)),
            blend: Blend::Replace,
            brush: Brush {
                shape: BrushShape::Square,
                size,
            },
            pixel_perfect: false,
            frame: 0,
            points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
        };

        let mut spine = PortRef::Input { id: InputId(0) };
        if rgba_spine {
            let conv = push_node(
                &mut g,
                "image.convert",
                json!({ "format": "rgba8", "colors": 256, "dither": "none", "matte": [255, 255, 255] }),
                vec![spine],
                1,
            );
            spine = PortRef::Node { id: conv };
        }

        // 各疎レイヤーの (top_node, mask_node, offset) を作る
        let mut branches: Vec<(NodeId, Option<NodeId>, (i64, i64))> =
            Vec::with_capacity(sparse_layers);
        let build_branch = |g: &mut Graph, i: usize| -> (NodeId, Option<NodeId>, (i64, i64)) {
            let seed_base = (i as u64 + 1) * 100;
            if i == 2 {
                // 固定素材オーバーレイ相当（面積 ~4% の小画像＋ぼかし）
                let ow = (w / 5).max(16);
                let oh = (h / 5).max(16);
                let blk = push_node(
                    g,
                    "image.blank",
                    json!({ "width": ow, "height": oh, "format": "rgba8", "color": [220, 180, 90, 200] }),
                    vec![],
                    seed_base + 1,
                );
                let blurred = push_node(
                    g,
                    "filter.gaussian_blur",
                    json!({ "radius": 12.0 }),
                    vec![PortRef::Node { id: blk }],
                    seed_base + 2,
                );
                return (blurred, None, (i64::from(w / 3), i64::from(h / 3)));
            }
            // 疎な画素レイヤー（全ゼロ image.blank → ~6〜8% タイルを塗る筆跡）
            let blk = push_node(
                g,
                "image.blank",
                json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
                vec![],
                seed_base + 1,
            );
            let y0 = ((i as i64 * 7 + 1) * i64::from(h) / ((sparse_layers as i64) * 8 + 2))
                .clamp(16, i64::from(h).saturating_sub(64));
            let x1 = (i64::from(w) * 3 / 4).max(32);
            let painted = push_node(
                g,
                "paint.actions",
                json!({ "actions": [
                    stroke(&[(32, y0), (x1, y0 + 24)], 24, [235, 90, 50, 230]),
                    stroke(&[(x1 / 2, y0), (x1 / 2 + 240, y0 + 360)], 24, [60, 170, 235, 220]),
                ] }),
                vec![PortRef::Node { id: blk }],
                seed_base + 2,
            );
            let top = if i + 1 == sparse_layers {
                push_node(
                    g,
                    "adjust.exposure",
                    json!({ "ev": top_ev }),
                    vec![PortRef::Node { id: painted }],
                    seed_base + 3,
                )
            } else {
                painted
            };
            let mask = if i + 1 == sparse_layers {
                let mblk = push_node(
                    g,
                    "image.blank",
                    json!({ "width": w, "height": h, "format": "gray8", "color": [0, 0, 0, 255] }),
                    vec![],
                    seed_base + 4,
                );
                let mp = push_node(
                    g,
                    "paint.actions",
                    json!({ "actions": [stroke(&[(32, y0), (x1, y0 + 40)], 32, [220, 220, 220, 255])] }),
                    vec![PortRef::Node { id: mblk }],
                    seed_base + 5,
                );
                Some(mp)
            } else {
                None
            };
            (top, mask, (0, 0))
        };

        let push_adj = |g: &mut Graph, spine: PortRef, i: usize| -> PortRef {
            let seed = (i as u64 + 1) * 100 + 50;
            let adj = match i % 4 {
                0 => push_node(
                    g,
                    "adjust.exposure",
                    json!({ "ev": 0.2 }),
                    vec![spine],
                    seed,
                ),
                1 => push_node(
                    g,
                    "adjust.tone",
                    json!({ "contrast": 10.0, "highlights": -10.0, "shadows": 12.0 }),
                    vec![spine],
                    seed,
                ),
                2 => push_node(
                    g,
                    "adjust.hsl",
                    json!({ "mode": "adjust", "saturation": 8.0 }),
                    vec![spine],
                    seed,
                ),
                _ => push_node(
                    g,
                    "adjust.vibrance",
                    json!({ "vibrance": 12.0 }),
                    vec![spine],
                    seed,
                ),
            };
            PortRef::Node { id: adj }
        };

        if breadth_first {
            // 幅優先順：全枝を先に積んでから合流＋調整を並べる（DFS 正規化の検証）
            for i in 0..sparse_layers {
                branches.push(build_branch(&mut g, i));
            }
            for (i, (top, mask, (ox, oy))) in branches.into_iter().enumerate() {
                let mut ins = vec![spine, PortRef::Node { id: top }];
                if let Some(m) = mask {
                    ins.push(PortRef::Node { id: m });
                }
                let blend = push_node(
                    &mut g,
                    "layer.blend",
                    json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": ox, "y": oy } }),
                    ins,
                    (i as u64 + 1) * 100 + 40,
                );
                spine = PortRef::Node { id: blend };
                if i + 1 < sparse_layers {
                    spine = push_adj(&mut g, spine, i);
                }
            }
        } else {
            for i in 0..sparse_layers {
                let (top, mask, (ox, oy)) = build_branch(&mut g, i);
                let mut ins = vec![spine, PortRef::Node { id: top }];
                if let Some(m) = mask {
                    ins.push(PortRef::Node { id: m });
                }
                let blend = push_node(
                    &mut g,
                    "layer.blend",
                    json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": ox, "y": oy } }),
                    ins,
                    (i as u64 + 1) * 100 + 40,
                );
                spine = PortRef::Node { id: blend };
                if i + 1 < sparse_layers {
                    spine = push_adj(&mut g, spine, i);
                }
            }
        }
        g.outputs[0].from = spine;
        g
    }

    /// 重い画像のケース（M20 段 4：24MP 10 レイヤー・20 レイヤー多レイヤー疎合成。`--release --ignored` で回す）。
    fn heavy_multilayer_cases() -> Vec<Case> {
        vec![
            Case {
                name: "jpeg-24mp-10layer-sparse-jpeg",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 21,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || multilayer_graph(6000, 4000, 5, false, false, 0.25),
                format_out: "jpeg",
                opts: || json!({ "quality": 90 }),
            },
            Case {
                name: "jpeg-24mp-10layer-rgba-bfs-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 22,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || multilayer_graph(6000, 4000, 5, true, true, 0.25),
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            Case {
                name: "jpeg-24mp-20layer-sparse-jpeg",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 23,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || multilayer_graph(6000, 4000, 10, true, false, 0.25),
                format_out: "jpeg",
                opts: || json!({ "quality": 90 }),
            },
        ]
    }

    /// 重い画像のケース（M19 段 3：24MP の最大半径 σ=250 ぼかし。`--release --ignored` で回す）。
    fn heavy_image_cases() -> Vec<Case> {
        vec![
            Case {
                name: "jpeg-24mp-blur250-jpeg",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 10,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    single_node_graph("filter.gaussian_blur", 1, json!({ "radius": 250.0 }))
                        .unwrap()
                },
                format_out: "jpeg",
                opts: || json!({ "quality": 90 }),
            },
            Case {
                name: "jpeg-24mp-rgba-blur250-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 11,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    let mut g = single_node_graph(
                        "image.convert",
                        1,
                        json!({ "format": "rgba8", "colors": 256, "dither": "none", "matte": [255, 255, 255] }),
                    )
                    .unwrap();
                    g.push_linear("filter.gaussian_blur", 1, json!({ "radius": 250.0 }), 0)
                        .unwrap();
                    g
                },
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
            Case {
                name: "jpeg-24mp-m19-chain-auto-jpeg",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 15,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    let mut g = Graph::new_single();
                    for (op, params) in [
                        (
                            "adjust.auto_levels",
                            json!({ "clip": 0.5, "perChannel": false }),
                        ),
                        ("adjust.exposure", json!({ "ev": 0.35 })),
                        (
                            "adjust.tone",
                            json!({ "contrast": 12.0, "highlights": -15.0, "shadows": 20.0 }),
                        ),
                        (
                            "adjust.curves",
                            json!({ "master": [[0.0, 0.0], [0.25, 0.21], [0.75, 0.80], [1.0, 1.0]] }),
                        ),
                        (
                            "adjust.hsl",
                            json!({ "mode": "adjust", "saturation": 10.0 }),
                        ),
                        ("adjust.vibrance", json!({ "vibrance": 15.0 })),
                        (
                            "filter.vignette",
                            json!({ "amount": -20.0, "midpoint": 50.0, "roundness": 0.0, "feather": 50.0 }),
                        ),
                    ] {
                        g.push_linear(op, 1, params, 0).unwrap();
                    }
                    g
                },
                format_out: "jpeg",
                opts: || json!({ "quality": 90 }),
            },
        ]
    }

    /// 重い画像のケース（M19 段 4：24MP の任意角度 Lanczos3 回転。`--release --ignored` で回す）。
    fn heavy_rotate_cases() -> Vec<Case> {
        vec![
            Case {
                name: "jpeg-24mp-rotate-crop-jpeg",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 13,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    single_node_graph(
                        "image.rotate",
                        1,
                        json!({ "angle": 15.0, "canvas": "crop", "filter": "lanczos3" }),
                    )
                    .unwrap()
                },
                format_out: "jpeg",
                opts: || json!({ "quality": 90 }),
            },
            Case {
                name: "jpeg-24mp-rotate-expand-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 14,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    single_node_graph(
                        "image.rotate",
                        1,
                        json!({ "angle": 15.0, "canvas": "expand", "filter": "lanczos3" }),
                    )
                    .unwrap()
                },
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
        ]
    }

    /// 子プロセス：環境変数のケースを、段（`base` はファイルに触れる前・`decode` は形と値を読んだところ・`run` は書くまで）
    /// まで回す。親のテストから起こすだけなので無視にしてある。
    #[test]
    #[ignore = "peak_stays_within_the_estimate が子プロセスとして起こす"]
    fn child() {
        let (Some(spec), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
        else {
            return;
        };
        let (name, stage) = spec.split_once(':').unwrap();
        let case = cases()
            .into_iter()
            .chain(heavy_image_cases())
            .chain(heavy_rotate_cases())
            .chain(heavy_multilayer_cases())
            .chain(heavy_mask_cases())
            .find(|c| c.name == name)
            .unwrap();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(TASKS)
            .build()
            .unwrap();
        let engine = Engine::new().unwrap();
        let codecs = CodecSet::pinned();
        let graph = (case.graph)();
        let opts = (case.opts)();
        let path = Path::new(&file);
        pool.install(|| {
            // 基準はファイルに触れる前まで（形を読むのに全体を読む形式（aseprite）の分も、読む段に入れる）
            if stage == "base" {
                return;
            }
            let decode = DecodeOptions::default();
            let (shape, _) = codecs
                .shape_path(path, case.format_in, &decode, engine.limits())
                .unwrap();
            let plan = engine
                .compile(&graph, &BTreeMap::from([(InputId(0), shape)]))
                .unwrap();
            let (value, _) = codecs
                .decode_path(path, case.format_in, &decode, engine.limits(), &NoMonitor)
                .unwrap();
            if stage == "decode" {
                return;
            }
            let inputs = BTreeMap::from([(
                InputId(0),
                InputValue {
                    value,
                    source: Digest::default(),
                },
            )]);
            let rendered = engine.render(&plan, &inputs, &NoMonitor).unwrap();
            let (bytes, _) = codecs
                .encode_bytes(
                    &rendered.outputs[0].value,
                    case.format_out,
                    &opts,
                    &NoMonitor,
                )
                .unwrap();
            assert!(!bytes.is_empty());
        });
    }

    /// 子プロセスを `/usr/bin/time -l` で起こす形。アプリと同じ libmalloc の設定（Info.plist の `LSEnvironment`。ADR-183）にする。
    fn time_l() -> Command {
        let mut cmd = Command::new("/usr/bin/time");
        cmd.arg("-l").env(kura_mac::SPACE_EFFICIENT_ENV, "1");
        cmd
    }

    /// 子プロセスのピーク（バイト）。`/usr/bin/time -l` が使えなければ（ない・peak memory footprint を出さない）None。
    fn peak(case: &Case, file: &Path, stage: &str) -> Option<u64> {
        let exe = std::env::current_exe().unwrap();
        let out = time_l()
            .arg(exe)
            .args([
                "--exact",
                "mem_smoke::tests::child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, format!("{}:{stage}", case.name))
            .env(FILE_ENV, file)
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(out.status.success(), "{}（{stage}）: {stderr}", case.name);
        Some(footprint)
    }

    /// 親が求める見積もり（子と同じ文書・入力の形・読み方（ファイルの長さを含む）・書き方・並列の数。`render` は出力の
    /// ダイジェストを取る）。
    fn estimate(case: &Case, file: &Path) -> MemoryEstimate {
        let engine = Engine::new().unwrap();
        let codecs = CodecSet::pinned();
        let (shape, _) = codecs
            .shape_path(
                file,
                case.format_in,
                &DecodeOptions::default(),
                engine.limits(),
            )
            .unwrap();
        let plan = engine
            .compile(&(case.graph)(), &BTreeMap::from([(InputId(0), shape)]))
            .unwrap();
        let opts = (case.opts)();
        let len = std::fs::metadata(file).unwrap().len();
        let spec = EstimateSpec::new(TASKS as u64)
            .digests(true)
            .input(
                InputId(0),
                Source::Decode {
                    codecs: &codecs,
                    format: case.format_in,
                },
            )
            .input_len(InputId(0), len)
            .output(
                OutputId(0),
                Sink::Encode {
                    codecs: &codecs,
                    format: case.format_out,
                    opts: &opts,
                },
            );
        engine.estimate(&plan, &spec, None).unwrap()
    }

    fn mib(bytes: u64) -> f64 {
        bytes as f64 / MIB as f64
    }

    /// NFR-17：子プロセスで読む段だけ・読む描く書くの通しを回したピークから基準を引いた量が、それぞれ読む段の見積もり・
    /// 見積もりのピーク（段をまたいで残る分を含む）× 1.25 ＋ 4 MiB 以下。
    #[test]
    fn peak_stays_within_the_estimate() {
        run_peak_cases(&cases());
    }

    /// M19 段 3（docs/editing.md §19.4）：24MP の写真に最大半径 σ=250 のガウスぼかし（Rgb8 と Rgba8）を当てる通しの
    /// ピークが見積もり × 1.25 ＋ 4 MiB 以下であることを確かめる。重いので `--release --ignored` で回す：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_blur250_stays_within_the_estimate -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_blur250_stays_within_the_estimate() {
        run_peak_cases(&heavy_image_cases());
    }

    /// M19 段 4（docs/editing.md §19.5）：24MP の写真に任意角度の Lanczos3 回転（`crop` / `expand`）を当てる通しの
    /// ピークが見積もり × 1.25 ＋ 4 MiB 以下であることを確かめる。重いので `--release --ignored` で回す：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_rotate_stays_within_the_estimate -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_rotate_stays_within_the_estimate() {
        run_peak_cases(&heavy_rotate_cases());
    }

    /// M20 段 4（docs/editing.md §20.4・§20.8）：24MP 10 レイヤー（疎＋調整、RGBA8 幅優先含む）・20 レイヤーの
    /// 通しのピークが見積もり × 1.25 ＋ 4 MiB 以下であることを確かめる。重いので `--release --ignored` で回す：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_multilayer_stays_within_the_estimate -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_multilayer_stays_within_the_estimate() {
        run_peak_cases(&heavy_multilayer_cases());
    }

    /// M21（docs/editing.md §21.2・§21.7）：24MP 写真へのマスク構成 3 ケース
    /// 1. `jpeg-24mp-mask-refine-jpeg`：`mask.shape(ellipse)` → `mask.paint` → `mask.refine(morph=25, feather=20)` → `layer.blend`
    /// 2. `jpeg-24mp-mask-wand-fill-jpeg`：`mask.wand(contiguous=true)` → `mask.refine(morph=10, feather=12)` → マスク付き `adjust.curves`（`layer.blend`）＋`mask.color_range` → `mask.fill`
    /// 3. `jpeg-24mp-mask-erase-png`：`mask.wand(contiguous=false)` ＋ `mask.shape(path)` → `mask.combine(add)` → `mask.erase`（自動 RGBA8 昇格・PNG 出力）
    fn heavy_mask_cases() -> Vec<Case> {
        use kura_engine::doc::{Node, NodeId, PortRef};
        use kura_engine::geom::IPoint;
        use kura_engine::paint::{FixedPointList, PointList};
        vec![
            Case {
                name: "jpeg-24mp-mask-refine-jpeg",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 21,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    let mut g = Graph::new_single();
                    let mut add = |op: &str, params: serde_json::Value, inputs: Vec<PortRef>| {
                        let id = NodeId(g.next_id);
                        g.next_id += 1;
                        g.nodes.push(Node {
                            id,
                            op: op.into(),
                            v: 1,
                            params,
                            inputs,
                            seed: 0,
                            enabled: true,
                            meta: None,
                        });
                        id
                    };
                    let adj = add(
                        "adjust.exposure",
                        json!({ "ev": 0.65 }),
                        vec![PortRef::Input { id: InputId(0) }],
                    );
                    let shp = add(
                        "mask.shape",
                        json!({
                            "kind": "ellipse",
                            "rect": { "x": 1500 * 256, "y": 1000 * 256, "w": 1800 * 256, "h": 1400 * 256 },
                            "antialias": true,
                            "format": "gray8"
                        }),
                        vec![PortRef::Input { id: InputId(0) }],
                    );
                    let pnt = add(
                        "mask.paint",
                        json!({
                            "actions": [{
                                "mode": "add",
                                "value": 255,
                                "brush": { "shape": "circle", "size": 81 },
                                "points": PointList(vec![IPoint { x: 1600, y: 1200 }, IPoint { x: 2400, y: 1800 }]),
                            }]
                        }),
                        vec![PortRef::Node { id: shp }],
                    );
                    let rfn = add(
                        "mask.refine",
                        json!({ "morph": 25, "feather": 20.0, "invert": false }),
                        vec![PortRef::Node { id: pnt }],
                    );
                    let blend = add(
                        "layer.blend",
                        json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": 0, "y": 0 } }),
                        vec![
                            PortRef::Input { id: InputId(0) },
                            PortRef::Node { id: adj },
                            PortRef::Node { id: rfn },
                        ],
                    );
                    g.outputs[0].from = PortRef::Node { id: blend };
                    g
                },
                format_out: "jpeg",
                opts: || json!({ "quality": 90 }),
            },
            Case {
                name: "jpeg-24mp-mask-wand-fill-jpeg",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 7,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    let mut g = Graph::new_single();
                    let mut add = |op: &str, params: serde_json::Value, inputs: Vec<PortRef>| {
                        let id = NodeId(g.next_id);
                        g.next_id += 1;
                        g.nodes.push(Node {
                            id,
                            op: op.into(),
                            v: 1,
                            params,
                            inputs,
                            seed: 0,
                            enabled: true,
                            meta: None,
                        });
                        id
                    };
                    let curves = add(
                        "adjust.curves",
                        json!({ "master": [[0.0, 0.0], [0.25, 0.21], [0.75, 0.82], [1.0, 1.0]] }),
                        vec![PortRef::Input { id: InputId(0) }],
                    );
                    let wand = add(
                        "mask.wand",
                        json!({
                            "at": { "x": 3000, "y": 2000 },
                            "tolerance": 45,
                            "connectivity": "four",
                            "contiguous": true,
                            "format": "gray8"
                        }),
                        vec![PortRef::Input { id: InputId(0) }],
                    );
                    let rfn = add(
                        "mask.refine",
                        json!({ "morph": 10, "feather": 12.0, "invert": false }),
                        vec![PortRef::Node { id: wand }],
                    );
                    let blend = add(
                        "layer.blend",
                        json!({ "mode": "normal", "opacity": 0.9, "offset": { "x": 0, "y": 0 } }),
                        vec![
                            PortRef::Input { id: InputId(0) },
                            PortRef::Node { id: curves },
                            PortRef::Node { id: rfn },
                        ],
                    );
                    let cr = add(
                        "mask.color_range",
                        json!({ "color": [110, 140, 180], "tolerance": 36, "softness": 16, "format": "gray8" }),
                        vec![PortRef::Node { id: blend }],
                    );
                    let fill = add(
                        "mask.fill",
                        json!({ "color": [230, 150, 70, 200], "opacity": 0.65, "blend": "over" }),
                        vec![PortRef::Node { id: blend }, PortRef::Node { id: cr }],
                    );
                    g.outputs[0].from = PortRef::Node { id: fill };
                    g
                },
                format_out: "jpeg",
                opts: || json!({ "quality": 90 }),
            },
            Case {
                name: "jpeg-24mp-mask-erase-png",
                input: Input::Encoded {
                    value: || {
                        InputGen::Photo {
                            w: 6000,
                            h: 4000,
                            seed: 22,
                        }
                        .generate()
                        .unwrap()
                    },
                    write_opts: || json!({ "quality": 90 }),
                },
                format_in: "jpeg",
                graph: || {
                    let mut g = Graph::new_single();
                    let mut add = |op: &str, params: serde_json::Value, inputs: Vec<PortRef>| {
                        let id = NodeId(g.next_id);
                        g.next_id += 1;
                        g.nodes.push(Node {
                            id,
                            op: op.into(),
                            v: 1,
                            params,
                            inputs,
                            seed: 0,
                            enabled: true,
                            meta: None,
                        });
                        id
                    };
                    let wand = add(
                        "mask.wand",
                        json!({
                            "at": { "x": 3000, "y": 2000 },
                            "tolerance": 32,
                            "connectivity": "four",
                            "contiguous": false,
                            "format": "gray8"
                        }),
                        vec![PortRef::Input { id: InputId(0) }],
                    );
                    let poly = FixedPointList(vec![
                        IPoint {
                            x: 800 * 256,
                            y: 600 * 256,
                        },
                        IPoint {
                            x: 4200 * 256,
                            y: 900 * 256,
                        },
                        IPoint {
                            x: 3800 * 256,
                            y: 3200 * 256,
                        },
                        IPoint {
                            x: 1100 * 256,
                            y: 2900 * 256,
                        },
                    ]);
                    let shp = add(
                        "mask.shape",
                        json!({
                            "kind": "path",
                            "path": [poly],
                            "fillRule": "nonzero",
                            "antialias": true,
                            "format": "gray8"
                        }),
                        vec![PortRef::Input { id: InputId(0) }],
                    );
                    let comb = add(
                        "mask.combine",
                        json!({ "mode": "add" }),
                        vec![PortRef::Node { id: wand }, PortRef::Node { id: shp }],
                    );
                    let erase = add(
                        "mask.erase",
                        json!({ "opacity": 0.85 }),
                        vec![
                            PortRef::Input { id: InputId(0) },
                            PortRef::Node { id: comb },
                        ],
                    );
                    g.outputs[0].from = PortRef::Node { id: erase };
                    g
                },
                format_out: "png",
                opts: || json!({ "compression": "fast" }),
            },
        ]
    }

    /// M21（docs/editing.md §21.2・§21.7）：24MP 写真へのマスク構成 3 ケース（`mask.refine`・`mask.wand`＋`mask.fill`・
    /// `mask.combine`＋`mask.erase`）の通しピークが見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以下であり、
    /// 狭予算 128 MiB では落ちずに `EngineError::Limit` で安全拒否されることを確かめる。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_mask_stage1_stays_within_the_estimate() {
        const GIB: u64 = 1 << 30;
        let cases = heavy_mask_cases();
        // 各ケースが見積もり 4 GiB 以内かつ狭予算 128 MiB で Limit 拒否されることを検証
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new().unwrap();
        let codecs = CodecSet::pinned();
        let narrow = std::sync::Arc::new(kura_engine::budget::MemoryBudget::new(128 * MIB));
        for case in &cases {
            let file = dir.path().join(format!("{}.{}", case.name, case.format_in));
            std::fs::write(&file, case.input.bytes(case.format_in)).unwrap();
            let est = estimate(case, &file);
            assert!(
                est.peak <= 4 * GIB,
                "{}: 見積もり {:.1} MiB が 4 GiB を超えています",
                case.name,
                mib(est.peak)
            );
            let (shape, _) = codecs
                .shape_path(
                    &file,
                    case.format_in,
                    &DecodeOptions::default(),
                    engine.limits(),
                )
                .unwrap();
            let plan = engine
                .compile(&(case.graph)(), &BTreeMap::from([(InputId(0), shape)]))
                .unwrap();
            let opts = (case.opts)();
            let len = std::fs::metadata(&file).unwrap().len();
            let spec = EstimateSpec::new(TASKS as u64)
                .digests(true)
                .input(
                    InputId(0),
                    Source::Decode {
                        codecs: &codecs,
                        format: case.format_in,
                    },
                )
                .input_len(InputId(0), len)
                .output(
                    OutputId(0),
                    Sink::Encode {
                        codecs: &codecs,
                        format: case.format_out,
                        opts: &opts,
                    },
                );
            let denied = engine.admit(
                &plan,
                &spec,
                &narrow,
                kura_engine::budget::Class::Bulk,
                &NoMonitor,
            );
            assert!(
                matches!(denied, Err(kura_engine::EngineError::Limit(_))),
                "{}: 狭予算 128 MiB で Limit 拒否されませんでした: {denied:?}",
                case.name
            );
        }
        run_peak_cases(&cases);
    }

    /// M20 段 8：作業色空間 Display P3（広色域 Adobe RGB 主入力＋sRGB `InputRole::Fixed` 固定素材 2 枚）＋
    /// 10 レイヤー疎／固定／ダイヤモンド調整＋`color.convert(srgb)` 文書を組み立てる。
    fn multilayer_color_fixed_graph(
        w: u32,
        h: u32,
        fixed1_hash: Digest,
        fixed2_hash: Digest,
        top_ev: f64,
        end_convert_srgb: bool,
    ) -> Graph {
        use kura_engine::doc::{
            Expand, FormatChoice, InputRole, InputSlot, Node, NodeId, OutputSpec, PortRef, RULES,
            SCHEMA, WorkingColorSpace,
        };
        use kura_engine::geom::IPoint;
        use kura_engine::paint::{
            Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool,
        };
        let mut g = Graph {
            schema: SCHEMA,
            rules: RULES,
            inputs: vec![
                InputSlot {
                    id: InputId(0),
                    role: InputRole::Primary,
                    decode: DecodeOptions::default(),
                },
                InputSlot {
                    id: InputId(1),
                    role: InputRole::Fixed { hash: fixed1_hash },
                    decode: DecodeOptions::default(),
                },
                InputSlot {
                    id: InputId(2),
                    role: InputRole::Fixed { hash: fixed2_hash },
                    decode: DecodeOptions::default(),
                },
            ],
            nodes: Vec::new(),
            outputs: vec![OutputSpec {
                id: OutputId(0),
                from: PortRef::Input { id: InputId(0) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            }],
            next_id: 1,
            working_color_space: Some(WorkingColorSpace::DisplayP3),
        };
        let push_node = |g: &mut Graph,
                         op: &str,
                         params: serde_json::Value,
                         inputs: Vec<PortRef>,
                         seed: u64|
         -> NodeId {
            let id = NodeId(g.next_id);
            g.next_id += 1;
            g.nodes.push(Node {
                id,
                op: op.into(),
                v: 1,
                params,
                inputs,
                seed,
                enabled: true,
                meta: None,
            });
            id
        };
        let stroke = |pts: &[(i64, i64)], size: u8, rgba: [u8; 4]| PaintAction::Stroke {
            tool: Tool::Pen,
            color: Some(PaintColor::Rgba(rgba)),
            brush: Brush {
                size,
                shape: BrushShape::Circle,
            },
            blend: Blend::Over,
            pixel_perfect: false,
            frame: 0,
            points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
        };

        let mut spine = PortRef::Input { id: InputId(0) };
        let wi = i64::from(w);
        let hi = i64::from(h);
        for i in 0..5usize {
            let sb = (i as u64 + 1) * 100;
            let y0 = ((i as i64 * 7 + 1) * hi / 42).clamp(16, hi - 64);
            let x0 = wi / 20;
            let x1 = wi * 4 / 5;
            let (top_ref, mask_ref, (ox, oy)) = match i {
                1 => (PortRef::Input { id: InputId(1) }, None, (wi / 6, hi / 6)),
                3 => {
                    let c1 = push_node(
                        &mut g,
                        "color.convert",
                        json!({ "target": "adobeRgb" }),
                        vec![PortRef::Input { id: InputId(2) }],
                        sb + 1,
                    );
                    let c2 = push_node(
                        &mut g,
                        "color.convert",
                        json!({ "target": "displayP3" }),
                        vec![PortRef::Node { id: c1 }],
                        sb + 2,
                    );
                    let bl = push_node(
                        &mut g,
                        "filter.gaussian_blur",
                        json!({ "radius": 8.0 }),
                        vec![PortRef::Node { id: c2 }],
                        sb + 3,
                    );
                    (PortRef::Node { id: bl }, None, (wi / 2, hi / 3))
                }
                _ => {
                    let blk = push_node(
                        &mut g,
                        "image.blank",
                        json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
                        vec![],
                        sb + 1,
                    );
                    let painted = push_node(
                        &mut g,
                        "paint.actions",
                        json!({ "actions": [
                            stroke(&[(x0, y0), (x1, y0 + hi / 100)], 24, [235, 90, 50, 230]),
                            stroke(&[(wi / 2, y0), (wi / 2 + wi / 30, y0 + hi / 5)], 24, [60, 170, 235, 220]),
                        ] }),
                        vec![PortRef::Node { id: blk }],
                        sb + 2,
                    );
                    let top = if i == 4 {
                        push_node(
                            &mut g,
                            "adjust.exposure",
                            json!({ "ev": top_ev }),
                            vec![PortRef::Node { id: painted }],
                            sb + 3,
                        )
                    } else {
                        painted
                    };
                    let mask = if i == 4 {
                        let mblk = push_node(
                            &mut g,
                            "image.blank",
                            json!({ "width": w, "height": h, "format": "gray8", "color": [0, 0, 0, 255] }),
                            vec![],
                            sb + 4,
                        );
                        let mp = push_node(
                            &mut g,
                            "paint.actions",
                            json!({ "actions": [stroke(&[(x0, y0), (x1, y0 + hi / 100)], 32, [220, 220, 220, 255])] }),
                            vec![PortRef::Node { id: mblk }],
                            sb + 5,
                        );
                        Some(PortRef::Node { id: mp })
                    } else {
                        None
                    };
                    (PortRef::Node { id: top }, mask, (0, 0))
                }
            };
            let mut ins = vec![spine, top_ref];
            if let Some(m) = mask_ref {
                ins.push(m);
            }
            let blend = push_node(
                &mut g,
                "layer.blend",
                json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": ox, "y": oy } }),
                ins,
                sb + 40,
            );
            spine = PortRef::Node { id: blend };
            if i < 4 {
                spine = match i {
                    0 => PortRef::Node {
                        id: push_node(
                            &mut g,
                            "adjust.exposure",
                            json!({ "ev": 0.15 }),
                            vec![spine],
                            sb + 50,
                        ),
                    },
                    1 => {
                        let toned = push_node(
                            &mut g,
                            "adjust.tone",
                            json!({ "contrast": 10.0, "highlights": -10.0, "shadows": 12.0 }),
                            vec![spine],
                            sb + 50,
                        );
                        let mblk = push_node(
                            &mut g,
                            "image.blank",
                            json!({ "width": w, "height": h, "format": "gray8", "color": [0, 0, 0, 255] }),
                            vec![],
                            sb + 51,
                        );
                        let mp = push_node(
                            &mut g,
                            "paint.actions",
                            json!({ "actions": [stroke(&[(x0, y0), (x1, y0 + hi / 100)], 32, [200, 200, 200, 255])] }),
                            vec![PortRef::Node { id: mblk }],
                            sb + 52,
                        );
                        PortRef::Node {
                            id: push_node(
                                &mut g,
                                "layer.blend",
                                json!({ "mode": "normal", "opacity": 0.90, "offset": { "x": 0, "y": 0 } }),
                                vec![spine, PortRef::Node { id: toned }, PortRef::Node { id: mp }],
                                sb + 53,
                            ),
                        }
                    }
                    2 => PortRef::Node {
                        id: push_node(
                            &mut g,
                            "adjust.hsl",
                            json!({ "mode": "adjust", "saturation": 8.0 }),
                            vec![spine],
                            sb + 50,
                        ),
                    },
                    _ => PortRef::Node {
                        id: push_node(
                            &mut g,
                            "adjust.vibrance",
                            json!({ "vibrance": 12.0 }),
                            vec![spine],
                            sb + 50,
                        ),
                    },
                };
            }
        }
        if end_convert_srgb {
            let conv = push_node(
                &mut g,
                "color.convert",
                json!({ "target": "srgb" }),
                vec![spine],
                9_901,
            );
            spine = PortRef::Node { id: conv };
        }
        g.outputs[0].from = spine;
        g
    }

    const COLOR_FIXED_CASE: &str = "jpeg-24mp-10layer-p3-fixed-jpeg";

    /// 子プロセス（M20 段 8：24MP 色管理 Display P3＋複数固定素材の読む・描く・書く通し）。
    #[test]
    #[ignore = "photo_24mp_multilayer_color_fixed_stays_within_the_estimate が子プロセスとして起こす"]
    fn multilayer_color_fixed_child() {
        let (Some(spec), Some(dir_os)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
        else {
            return;
        };
        let Some((name, stage)) = spec.split_once(':') else {
            return;
        };
        if name != COLOR_FIXED_CASE {
            return;
        }
        let dir = Path::new(&dir_os);
        let p0 = dir.join("primary.jpg");
        let p1 = dir.join("fixed1.png");
        let p2 = dir.join("fixed2.png");
        let h1 = Digest(*blake3::hash(&std::fs::read(&p1).unwrap()).as_bytes());
        let h2 = Digest(*blake3::hash(&std::fs::read(&p2).unwrap()).as_bytes());
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(TASKS)
            .build()
            .unwrap();
        let engine = Engine::new().unwrap();
        let codecs = CodecSet::pinned();
        let graph = multilayer_color_fixed_graph(6000, 4000, h1, h2, 0.25, true);
        pool.install(|| {
            if stage == "base" {
                return;
            }
            let decode = DecodeOptions::default();
            let files: [(InputId, &Path, &str); 3] = [
                (InputId(0), &p0, "jpeg"),
                (InputId(1), &p1, "png"),
                (InputId(2), &p2, "png"),
            ];
            let mut shapes = BTreeMap::new();
            let mut inputs = BTreeMap::new();
            for &(id, path, fmt) in &files {
                let (shape, _) = codecs
                    .shape_path(path, fmt, &decode, engine.limits())
                    .unwrap();
                shapes.insert(id, shape);
            }
            let plan = engine.compile(&graph, &shapes).unwrap();
            for &(id, path, fmt) in &files {
                let (value, _) = codecs
                    .decode_path(path, fmt, &decode, engine.limits(), &NoMonitor)
                    .unwrap();
                inputs.insert(
                    id,
                    InputValue {
                        value,
                        source: Digest::default(),
                    },
                );
            }
            if stage == "decode" {
                return;
            }
            let rendered = engine.render(&plan, &inputs, &NoMonitor).unwrap();
            let (bytes, _) = codecs
                .encode_bytes(
                    &rendered.outputs[0].value,
                    "jpeg",
                    &json!({ "quality": 90 }),
                    &NoMonitor,
                )
                .unwrap();
            assert!(!bytes.is_empty());
        });
    }

    /// M20 段 8（docs/editing.md §20.8〜§20.9・NFR-17）：24MP 10 レイヤー＋`WorkingColorSpace::DisplayP3`
    /// （広色域 Adobe RGB 主入力＋sRGB `InputRole::Fixed` 固定素材 2 枚＋`color.convert(srgb)`）の保存通しが
    /// 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 内に収まり、狭予算（128 MiB）では `Limit` で安全拒否されることを確かめる。
    /// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_multilayer_color_fixed_stays_within_the_estimate -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_multilayer_color_fixed_stays_within_the_estimate() {
        use std::sync::Arc;

        use kura_engine::EngineError;
        use kura_engine::budget::MemoryBudget;
        use kura_engine::imaging::color::{ColorSpace, standard_icc};
        use kura_engine::value::{Image, ImageMeta};

        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let codecs = CodecSet::pinned();

        // 1. 広色域 Adobe RGB 24MP JPEG + sRGB 固定素材 PNG × 2 を用意
        let Value::Image(photo_img) = InputGen::Photo {
            w: 6000,
            h: 4000,
            seed: 28,
        }
        .generate()
        .unwrap() else {
            panic!("写真値が画像ではありません");
        };
        let primary_val = Value::Image(Arc::new(Image {
            px: photo_img.px.clone(),
            meta: ImageMeta {
                icc: Some(standard_icc(ColorSpace::AdobeRgb)),
                ..ImageMeta::default()
            },
        }));
        let p0 = dir.path().join("primary.jpg");
        std::fs::write(
            &p0,
            codecs
                .encode_bytes(&primary_val, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
                .unwrap()
                .0,
        )
        .unwrap();

        let write_fixed = |name: &str, seed: u64| -> (std::path::PathBuf, Digest) {
            let Value::Image(im) = InputGen::Noise {
                w: 1500,
                h: 1000,
                fmt: PixelFormat::Rgba8,
                seed,
            }
            .generate()
            .unwrap() else {
                panic!("固定素材が画像ではありません");
            };
            let tagged = Value::Image(Arc::new(Image {
                px: im.px.clone(),
                meta: ImageMeta {
                    icc: Some(standard_icc(ColorSpace::Srgb)),
                    ..ImageMeta::default()
                },
            }));
            let bytes = codecs
                .encode_bytes(
                    &tagged,
                    "png",
                    &json!({ "compression": "fast" }),
                    &NoMonitor,
                )
                .unwrap()
                .0;
            let p = dir.path().join(name);
            std::fs::write(&p, &bytes).unwrap();
            (p, Digest(*blake3::hash(&bytes).as_bytes()))
        };
        let (p1, h1) = write_fixed("fixed1.png", 201);
        let (p2, h2) = write_fixed("fixed2.png", 202);

        // 2. 見積もりと狭予算 Limit 確認
        let engine = Engine::new().unwrap();
        let decode = DecodeOptions::default();
        let graph = multilayer_color_fixed_graph(6000, 4000, h1, h2, 0.25, true);
        let files: [(InputId, &Path, &str); 3] = [
            (InputId(0), &p0, "jpeg"),
            (InputId(1), &p1, "png"),
            (InputId(2), &p2, "png"),
        ];
        let mut shapes = BTreeMap::new();
        let mut spec = EstimateSpec::new(TASKS as u64).digests(true);
        for &(id, path, fmt) in &files {
            let (shape, _) = codecs
                .shape_path(path, fmt, &decode, engine.limits())
                .unwrap();
            shapes.insert(id, shape);
            let len = std::fs::metadata(path).unwrap().len();
            spec = spec
                .input(
                    id,
                    Source::Decode {
                        codecs: &codecs,
                        format: fmt,
                    },
                )
                .input_len(id, len);
        }
        let opts = json!({ "quality": 90 });
        let spec = spec.output(
            OutputId(0),
            Sink::Encode {
                codecs: &codecs,
                format: "jpeg",
                opts: &opts,
            },
        );
        let plan = engine.compile(&graph, &shapes).unwrap();
        let est = engine.estimate(&plan, &spec, None).unwrap();
        assert!(
            est.peak <= 4 * GIB,
            "見積もり {:.1} MiB が 4 GiB を超えています",
            mib(est.peak)
        );
        // 狭予算（128 MiB）では Limit で安全拒否されること
        let narrow = Arc::new(MemoryBudget::new(128 * MIB));
        let denied = engine.admit(
            &plan,
            &spec,
            &narrow,
            kura_engine::budget::Class::Bulk,
            &NoMonitor,
        );
        assert!(
            matches!(denied, Err(EngineError::Limit(_))),
            "狭予算 128 MiB で Limit 拒否されませんでした: {denied:?}"
        );

        // 3. 子プロセス実測
        let run_stage = |stage: &str| -> Option<u64> {
            let exe = std::env::current_exe().unwrap();
            let out = time_l()
                .arg(exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::multilayer_color_fixed_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, format!("{COLOR_FIXED_CASE}:{stage}"))
                .env(FILE_ENV, dir.path())
                .output()
                .ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr);
            let fp = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(
                out.status.success(),
                "{COLOR_FIXED_CASE}（{stage}）: {stderr}"
            );
            Some(fp)
        };
        let (Some(base), Some(decode_fp), Some(run_fp)) =
            (run_stage("base"), run_stage("decode"), run_stage("run"))
        else {
            eprintln!("/usr/bin/time -l が使えないので見送ります");
            return;
        };
        let (decoded, used) = (decode_fp.saturating_sub(base), run_fp.saturating_sub(base));
        eprintln!(
            "{COLOR_FIXED_CASE}: 読む {:.1} MiB（見積もり {:.1}）・通し {:.1} MiB（見積もり {:.1}：描く {:.1}・書く {:.1}・持ち越し {:.1}＋{:.1}）・基準 {:.1} MiB・狭予算 128 MiB Limit 拒否 OK",
            mib(decoded),
            mib(est.decode),
            mib(used),
            mib(est.peak),
            mib(est.render),
            mib(est.encode),
            mib(est.carried_decode),
            mib(est.carried_render),
            mib(base),
        );
        assert!(
            decoded <= bound(est.decode),
            "{COLOR_FIXED_CASE}: 読む段の実測 {decoded} > 見積もり {} × 1.25 + 4 MiB",
            est.decode
        );
        assert!(
            used <= bound(est.peak),
            "{COLOR_FIXED_CASE}: 通しの実測 {used} > 見積もり {} × 1.25 + 4 MiB",
            est.peak
        );
        assert!(
            used <= 4 * GIB,
            "{COLOR_FIXED_CASE}: 通しの実測 {:.1} MiB > 予算 4 GiB",
            mib(used)
        );
    }

    /// M20 段 4（docs/editing.md §20.4・§20.9）：現行の `budget::default_reserved`（`min(1 GiB, 予算 / 2)`）で
    /// 24MP 10 レイヤー・20 レイヤー（段 2 プレビュードラッグ・段 0 100% ズーム部分ドラッグ・段 0 全体）および
    /// 24MP フルサイズ固定素材 3 枚重ねが追い出しスラッシングや `Limit` なく収まることを実測する。
    /// `cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_multilayer_editor_reserved_check -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_multilayer_editor_reserved_check() {
        use kura_engine::budget::{MemoryBudget, default_reserved};
        use kura_engine::geom::IRect;
        use kura_engine::render::cache::{FingerprintedInput, NodeCache};
        use kura_engine::render::estimate::CacheLease;
        use kura_engine::render::region::Area;
        use kura_engine::render::view::ViewRequest;

        const GIB: u64 = 1 << 30;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(TASKS)
            .build()
            .unwrap();
        let engine = Engine::new().unwrap();
        let photo = InputGen::Photo {
            w: 6000,
            h: 4000,
            seed: 24,
        }
        .generate()
        .unwrap();
        let shapes = BTreeMap::from([(InputId(0), photo.shape())]);
        let inputs = BTreeMap::from([(
            InputId(0),
            FingerprintedInput::new(photo.clone(), Digest([24; 32])).unwrap(),
        )]);

        for (label, total_budget) in [("8GB-Mac(2GiB)", 2 * GIB), ("16GB-Mac(4GiB)", 4 * GIB)] {
            let reserved = default_reserved(total_budget);
            assert_eq!(reserved, GIB);
            for (name, sparse_layers, rgba_spine, extra_24mp_fixed) in [
                ("10layer-rgba", 5usize, true, 0usize),
                ("20layer-rgba", 10usize, true, 0usize),
                ("10layer-rgba+3x24MP-fixed", 5usize, true, 3usize),
            ] {
                let budget = MemoryBudget::new(total_budget);
                budget.set_reserved(reserved).unwrap();
                // エディタ実運用（kura-core/src/edit/editor/mod.rs:2239）と同じ：
                // 入力（主入力＋固定素材）を register_external し、CacheLease::open(&budget, &mut cache, reserved) で開く
                let mut cache = NodeCache::new(0);
                let mut ext = cache.register_external(&photo);
                let mut extra_vals = Vec::with_capacity(extra_24mp_fixed);
                for k in 0..extra_24mp_fixed {
                    let fixed = InputGen::Noise {
                        w: 6000,
                        h: 4000,
                        fmt: PixelFormat::Rgba8,
                        seed: 100 + k as u64,
                    }
                    .generate()
                    .unwrap();
                    ext += cache.register_external(&fixed);
                    extra_vals.push(fixed);
                }
                let mut lease = CacheLease::open(&budget, &mut cache, reserved).unwrap();

                let g0 = multilayer_graph(6000, 4000, sparse_layers, true, rgba_spine, 0.2);
                // 最上層の枝（最終 blend の入力 1）の adjust.exposure を focus にする
                let focus_node = match g0.outputs[0].from {
                    kura_engine::doc::PortRef::Node { id } => {
                        let last_blend = g0.nodes.iter().find(|n| n.id == id).unwrap();
                        match last_blend.inputs[1] {
                            kura_engine::doc::PortRef::Node { id: top_id } => top_id,
                            _ => unreachable!(),
                        }
                    }
                    _ => unreachable!(),
                };
                let p0 = engine.compile(&g0, &shapes).unwrap();
                let lp0 = engine.plan_level(&p0, 2).unwrap();
                assert_eq!(lp0.fallback, None);

                // (1) 段 2 プレビュー初回 + 4 回の最上段ドラッグ
                let spec_lv2 = EstimateSpec::new(TASKS as u64).all_inputs(&lp0.plan, Source::Held);
                let est_lv2 = engine
                    .admit_cached(&lp0.plan, &spec_lv2, &inputs, &mut cache, &mut lease)
                    .unwrap();
                let req_lv2 = ViewRequest::whole(OutputId(0), Some(focus_node));
                let first_lv2 = pool
                    .install(|| {
                        engine
                            .render_view(&lp0.plan, &inputs, &mut cache, &req_lv2, None, &NoMonitor)
                    })
                    .unwrap();
                lease.settle(&mut cache).unwrap();
                let mut prev_lv2 = first_lv2.view;
                let mut drag_ms = Vec::new();
                for step in 1..=4 {
                    let gk = multilayer_graph(
                        6000,
                        4000,
                        sparse_layers,
                        true,
                        rgba_spine,
                        0.2 + 0.1 * step as f64,
                    );
                    let pk = engine.compile(&gk, &shapes).unwrap();
                    let lpk = engine.plan_level(&pk, 2).unwrap();
                    let spec = EstimateSpec::new(TASKS as u64).all_inputs(&lpk.plan, Source::Held);
                    engine
                        .admit_cached(&lpk.plan, &spec, &inputs, &mut cache, &mut lease)
                        .unwrap();
                    let t0 = std::time::Instant::now();
                    let vk = pool
                        .install(|| {
                            engine.render_view(
                                &lpk.plan,
                                &inputs,
                                &mut cache,
                                &req_lv2,
                                Some(&prev_lv2),
                                &NoMonitor,
                            )
                        })
                        .unwrap();
                    drag_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                    lease.settle(&mut cache).unwrap();
                    assert_eq!(
                        vk.stats.misses, 2,
                        "{label} {name} lv2 step={step}: 最上段 2 ノードのみ（下層 0 再計算）"
                    );
                    prev_lv2 = vk.view;
                }
                let lv2_cache_mib = mib(cache.bytes());
                let lv2_pin_mib = mib(cache.pinned_bytes());
                let lv2_evicted = cache.stats().evicted;

                // (2) 段 0（100% ズーム 1500×1000 ビューポート）初回 + 2 回ドラッグ
                let spec_lv0_vp = EstimateSpec::new(TASKS as u64)
                    .all_inputs(&p0, Source::Held)
                    .area(
                        OutputId(0),
                        Area::rect(0, IRect::new(2000, 1500, 1500, 1000)),
                    );
                let est_lv0_vp = engine
                    .admit_cached(&p0, &spec_lv0_vp, &inputs, &mut cache, &mut lease)
                    .unwrap();
                let req_lv0_vp = ViewRequest {
                    output: OutputId(0),
                    area: Area::rect(0, IRect::new(2000, 1500, 1500, 1000)),
                    focus: Some(focus_node),
                };
                let first_lv0 = pool
                    .install(|| {
                        engine.render_view(&p0, &inputs, &mut cache, &req_lv0_vp, None, &NoMonitor)
                    })
                    .unwrap();
                lease.settle(&mut cache).unwrap();
                let mut prev_lv0 = first_lv0.view;
                let mut lv0_vp_ms = Vec::new();
                for step in 1..=2 {
                    let gk = multilayer_graph(
                        6000,
                        4000,
                        sparse_layers,
                        true,
                        rgba_spine,
                        0.6 + 0.1 * step as f64,
                    );
                    let pk = engine.compile(&gk, &shapes).unwrap();
                    let spec = EstimateSpec::new(TASKS as u64)
                        .all_inputs(&pk, Source::Held)
                        .area(
                            OutputId(0),
                            Area::rect(0, IRect::new(2000, 1500, 1500, 1000)),
                        );
                    engine
                        .admit_cached(&pk, &spec, &inputs, &mut cache, &mut lease)
                        .unwrap();
                    let t0 = std::time::Instant::now();
                    let vk = pool
                        .install(|| {
                            engine.render_view(
                                &pk,
                                &inputs,
                                &mut cache,
                                &req_lv0_vp,
                                Some(&prev_lv0),
                                &NoMonitor,
                            )
                        })
                        .unwrap();
                    lv0_vp_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                    lease.settle(&mut cache).unwrap();
                    prev_lv0 = vk.view;
                }
                let lv0_cache_mib = mib(cache.bytes());
                let lv0_pin_mib = mib(cache.pinned_bytes());

                // (3) 段 0 全体（admit_cached 通ることの確認）
                let spec_lv0_all = EstimateSpec::new(TASKS as u64).all_inputs(&p0, Source::Held);
                let est_lv0_all = engine
                    .admit_cached(&p0, &spec_lv0_all, &inputs, &mut cache, &mut lease)
                    .unwrap();
                lease.settle(&mut cache).unwrap();

                eprintln!(
                    "reserved-check {label} {name}: ext={:.1}MiB cap={:.0}MiB | lv2 est={:.1}MiB cache={:.1}MiB pin={:.1}MiB evict={lv2_evicted} drag_ms={drag_ms:.2?} | lv0_vp est={:.1}MiB cache={:.1}MiB pin={:.1}MiB drag_ms={lv0_vp_ms:.2?} | lv0_all est={:.1}MiB (budget={:.0}MiB reserved={:.0}MiB)",
                    mib(ext),
                    mib(cache.capacity()),
                    mib(est_lv2.peak),
                    lv2_cache_mib,
                    lv2_pin_mib,
                    mib(est_lv0_vp.peak),
                    lv0_cache_mib,
                    lv0_pin_mib,
                    mib(est_lv0_all.peak),
                    mib(total_budget),
                    mib(reserved),
                );
                assert!(
                    cache.pinned_bytes() <= cache.capacity() / 2 + 1,
                    "段 0 ピンがキャッシュ上限の 50% を超えない"
                );
                drop(extra_vals);
            }

            // (M20 段 8) 作業色空間 Display P3（広色域 Adobe RGB 主入力＋sRGB 固定素材 2 枚）のエディタ取り置き確認
            {
                use std::sync::Arc;

                use kura_engine::imaging::color::{ColorSpace, standard_icc};
                use kura_engine::value::{Image, ImageMeta};

                let Value::Image(p_img) = &photo else {
                    unreachable!();
                };
                let photo_adobe = Value::Image(Arc::new(Image {
                    px: p_img.px.clone(),
                    meta: ImageMeta {
                        icc: Some(standard_icc(ColorSpace::AdobeRgb)),
                        ..ImageMeta::default()
                    },
                }));
                let make_fixed = |seed| {
                    let Value::Image(im) = InputGen::Noise {
                        w: 1500,
                        h: 1000,
                        fmt: PixelFormat::Rgba8,
                        seed,
                    }
                    .generate()
                    .unwrap() else {
                        unreachable!();
                    };
                    Value::Image(Arc::new(Image {
                        px: im.px.clone(),
                        meta: ImageMeta {
                            icc: Some(standard_icc(ColorSpace::Srgb)),
                            ..ImageMeta::default()
                        },
                    }))
                };
                let f1 = make_fixed(301);
                let f2 = make_fixed(302);
                let h1 = Digest([0xD1; 32]);
                let h2 = Digest([0xD2; 32]);
                let p3_shapes = BTreeMap::from([
                    (InputId(0), photo_adobe.shape()),
                    (InputId(1), f1.shape()),
                    (InputId(2), f2.shape()),
                ]);
                let p3_inputs = BTreeMap::from([
                    (
                        InputId(0),
                        FingerprintedInput::new(photo_adobe.clone(), Digest([0xD0; 32])).unwrap(),
                    ),
                    (InputId(1), FingerprintedInput::new(f1.clone(), h1).unwrap()),
                    (InputId(2), FingerprintedInput::new(f2.clone(), h2).unwrap()),
                ]);

                let budget = MemoryBudget::new(total_budget);
                budget.set_reserved(reserved).unwrap();
                let mut cache = NodeCache::new(0);
                let ext = cache.register_external(&photo_adobe)
                    + cache.register_external(&f1)
                    + cache.register_external(&f2);
                let mut lease = CacheLease::open(&budget, &mut cache, reserved).unwrap();

                let g0 = multilayer_color_fixed_graph(6000, 4000, h1, h2, 0.2, false);
                let focus_node = match g0.outputs[0].from {
                    kura_engine::doc::PortRef::Node { id } => {
                        let last_blend = g0.nodes.iter().find(|n| n.id == id).unwrap();
                        match last_blend.inputs[1] {
                            kura_engine::doc::PortRef::Node { id: top_id } => top_id,
                            _ => unreachable!(),
                        }
                    }
                    _ => unreachable!(),
                };
                let p0 = engine.compile(&g0, &p3_shapes).unwrap();
                let lp0 = engine.plan_level(&p0, 2).unwrap();
                assert_eq!(lp0.fallback, None);
                let spec_lv2 = EstimateSpec::new(TASKS as u64).all_inputs(&lp0.plan, Source::Held);
                let est_lv2 = engine
                    .admit_cached(&lp0.plan, &spec_lv2, &p3_inputs, &mut cache, &mut lease)
                    .unwrap();
                let req_lv2 = ViewRequest::whole(OutputId(0), Some(focus_node));
                let first_lv2 = pool
                    .install(|| {
                        engine.render_view(
                            &lp0.plan, &p3_inputs, &mut cache, &req_lv2, None, &NoMonitor,
                        )
                    })
                    .unwrap();
                lease.settle(&mut cache).unwrap();
                let mut prev_lv2 = first_lv2.view;
                let mut drag_ms = Vec::new();
                for step in 1..=4 {
                    let gk = multilayer_color_fixed_graph(
                        6000,
                        4000,
                        h1,
                        h2,
                        0.2 + 0.1 * step as f64,
                        false,
                    );
                    let pk = engine.compile(&gk, &p3_shapes).unwrap();
                    let lpk = engine.plan_level(&pk, 2).unwrap();
                    let spec = EstimateSpec::new(TASKS as u64).all_inputs(&lpk.plan, Source::Held);
                    engine
                        .admit_cached(&lpk.plan, &spec, &p3_inputs, &mut cache, &mut lease)
                        .unwrap();
                    let t0 = std::time::Instant::now();
                    let vk = pool
                        .install(|| {
                            engine.render_view(
                                &lpk.plan,
                                &p3_inputs,
                                &mut cache,
                                &req_lv2,
                                Some(&prev_lv2),
                                &NoMonitor,
                            )
                        })
                        .unwrap();
                    drag_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                    lease.settle(&mut cache).unwrap();
                    assert_eq!(
                        vk.stats.misses, 2,
                        "{label} 10layer-p3+2xFixed-srgb lv2 step={step}: 最上段 2 ノードのみ（下層＋変換入力 0 再計算）"
                    );
                    prev_lv2 = vk.view;
                }
                let lv2_cache_mib = mib(cache.bytes());
                let lv2_pin_mib = mib(cache.pinned_bytes());
                let lv2_evicted = cache.stats().evicted;

                let spec_lv0_all = EstimateSpec::new(TASKS as u64).all_inputs(&p0, Source::Held);
                let est_lv0_all = engine
                    .admit_cached(&p0, &spec_lv0_all, &p3_inputs, &mut cache, &mut lease)
                    .unwrap();
                lease.settle(&mut cache).unwrap();

                eprintln!(
                    "reserved-check {label} 10layer-p3+2xFixed-srgb: ext={:.1}MiB cap={:.0}MiB | lv2 est={:.1}MiB cache={:.1}MiB pin={:.1}MiB evict={lv2_evicted} drag_ms={drag_ms:.2?} | lv0_all est={:.1}MiB (budget={:.0}MiB reserved={:.0}MiB)",
                    mib(ext),
                    mib(cache.capacity()),
                    mib(est_lv2.peak),
                    lv2_cache_mib,
                    lv2_pin_mib,
                    mib(est_lv0_all.peak),
                    mib(total_budget),
                    mib(reserved),
                );
                assert_eq!(
                    lv2_evicted, 0,
                    "{label} Display P3 段 2 で追い出しが起きています"
                );
            }
        }
    }

    fn run_peak_cases(list: &[Case]) {
        let dir = tempfile::tempdir().unwrap();
        for case in list {
            let file = dir.path().join(format!("{}.{}", case.name, case.format_in));
            std::fs::write(&file, case.input.bytes(case.format_in)).unwrap();
            let est = estimate(case, &file);
            let (Some(base), Some(decode), Some(run)) = (
                peak(case, &file, "base"),
                peak(case, &file, "decode"),
                peak(case, &file, "run"),
            ) else {
                eprintln!("/usr/bin/time -l が使えないので、メモリの煙のテストを見送ります");
                return;
            };
            let (decoded, used) = (decode.saturating_sub(base), run.saturating_sub(base));
            eprintln!(
                "{}: 読む {:.1} MiB（見積もり {:.1}）・通し {:.1} MiB（見積もり {:.1}：描く {:.1}・書く {:.1}・持ち越し \
                 {:.1}＋{:.1}）・基準 {:.1} MiB",
                case.name,
                mib(decoded),
                mib(est.decode),
                mib(used),
                mib(est.peak),
                mib(est.render),
                mib(est.encode),
                mib(est.carried_decode),
                mib(est.carried_render),
                mib(base),
            );
            assert!(
                decoded <= bound(est.decode),
                "{}: 読む段の実測 {decoded} バイト > 見積もり {} × 1.25 ＋ 4 MiB",
                case.name,
                est.decode
            );
            assert!(
                used <= bound(est.peak),
                "{}: 通しの実測 {used} バイト > 見積もり {} × 1.25 ＋ 4 MiB",
                case.name,
                est.peak
            );
        }
    }

    // ---- M13 段 1：60 分の音声の 1 手（合成の源） ----

    /// 子プロセスに渡す音声のケース。
    const AUDIO_CASE: &str = "audio-60min-step";
    /// 音声の長さ（秒）と源の LRU の上限。
    const AUDIO_SECONDS: u64 = 60 * 60;
    const AUDIO_RATE: u64 = 48_000;
    const AUDIO_LRU: u64 = 64 * MIB;

    /// trim → fade → normalize → gain → set_loop（kura-engine の tests/long_audio.rs と同じ形）。
    fn audio_document(frames: u64, db: f64) -> Graph {
        let r = AUDIO_RATE;
        let mut g = single_node_graph(
            "audio.trim",
            1,
            json!({ "start": r + 123, "end": frames - r }),
        )
        .unwrap();
        g.push_linear(
            "audio.fade",
            1,
            json!({ "fadeIn": 2 * r, "fadeOut": 3 * r, "curve": "equalPower" }),
            2,
        )
        .unwrap();
        g.push_linear(
            "audio.normalize",
            1,
            json!({ "target": -16.0, "peakLimit": -1.0 }),
            3,
        )
        .unwrap();
        g.push_linear("audio.gain", 1, json!({ "db": db }), 4)
            .unwrap();
        g.push_linear(
            "audio.set_loop",
            1,
            json!({ "loop": { "start": 10 * r, "end": 20 * r } }),
            5,
        )
        .unwrap();
        g
    }

    /// 音声の 1 手の通し：60 分・48 kHz ステレオの合成の源（LRU 64 MiB）を遅延の入力にして、見えている 10 秒 ＋ 試聴の 6 秒を
    /// 表示し（最初の表示で normalize の計測を流して解く）、ゲインの引数の 1 手を表示する。返すのは（最初の表示の見積もりの
    /// ピーク, 1 手の見積もりのピーク, 1 手で源が作ったチャンクの数）。
    fn audio_flow() -> (u64, u64, u64) {
        use kura_engine::render::cache::{Fingerprint, FingerprintedInput, NodeCache};
        use kura_engine::render::estimate::CacheProbe;
        use kura_engine::render::region::Area;
        use kura_engine::render::view::ViewRequest;
        use kura_engine::testing::source::SyntheticSource;
        use kura_engine::value::{Audio, AudioMeta};
        use std::sync::Arc;
        let frames = AUDIO_SECONDS * AUDIO_RATE;
        let engine = Engine::new().unwrap();
        let src = Arc::new(SyntheticSource::new(
            AUDIO_RATE as u32,
            2,
            frames,
            7,
            AUDIO_LRU,
        ));
        let value = Value::Audio(Arc::new(
            Audio::from_source(src.clone(), AudioMeta::default()).unwrap(),
        ));
        let shapes = BTreeMap::from([(InputId(0), value.shape())]);
        let inputs = BTreeMap::from([(
            InputId(0),
            FingerprintedInput {
                value,
                source: Digest([1; 32]),
                fingerprint: Fingerprint(Digest([2; 32])),
            },
        )]);
        let (at, audition) = (frames / 3, frames / 2);
        let area = Area::span(at, at + 10 * AUDIO_RATE)
            .union(&Area::span(audition, audition + 6 * AUDIO_RATE));
        let req = ViewRequest {
            output: OutputId(0),
            area: area.clone(),
            focus: None,
        };
        let mut cache = NodeCache::new(512 * MIB);
        cache.register_external(&inputs[&InputId(0)].value);
        let spec = |plan: &kura_engine::render::Plan| {
            EstimateSpec::new(TASKS as u64)
                .all_inputs(plan, Source::Held)
                .area(OutputId(0), area.clone())
        };
        let first_plan = engine
            .compile(&audio_document(frames, -2.0), &shapes)
            .unwrap();
        let first_est = engine
            .estimate(
                &first_plan,
                &spec(&first_plan),
                Some(CacheProbe {
                    cache: &cache,
                    inputs: &inputs,
                }),
            )
            .unwrap();
        let first = engine
            .render_view(&first_plan, &inputs, &mut cache, &req, None, &NoMonitor)
            .unwrap();
        let plan = engine
            .compile(&audio_document(frames, -5.0), &shapes)
            .unwrap();
        let step_est = engine
            .estimate(
                &plan,
                &spec(&plan),
                Some(CacheProbe {
                    cache: &cache,
                    inputs: &inputs,
                }),
            )
            .unwrap();
        let before = kura_engine::audio::source::AudioSource::stats(src.as_ref()).reads;
        let got = engine
            .render_view(
                &plan,
                &inputs,
                &mut cache,
                &req,
                Some(&first.view),
                &NoMonitor,
            )
            .unwrap();
        assert_eq!(got.area.presolved, 0);
        let reads = kura_engine::audio::source::AudioSource::stats(src.as_ref()).reads - before;
        (first_est.peak, step_est.peak, reads)
    }

    /// 子プロセス（音声の 1 手）：`base` は何も作らない、`run` は通しを回す。
    #[test]
    #[ignore = "audio_60min_step_stays_within_n が子プロセスとして起こす"]
    fn audio_child() {
        let Ok(spec) = std::env::var(CASE_ENV) else {
            return;
        };
        let Some((name, stage)) = spec.split_once(':') else {
            return;
        };
        if name != AUDIO_CASE || stage == "base" {
            return;
        }
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(TASKS)
            .build()
            .unwrap();
        pool.install(audio_flow);
    }

    // ---- M13 段 2：60 分の音声の解析（流して解く） ----

    /// 子プロセスに渡す解析のケース。
    const ANALYZE_CASE: &str = "audio-60min-analyze";
    /// 解析の N（流して解くので長さによらない数十 MB。窓 2 つ（16 MiB）・結果・ダイジェスト・読みの塊に余裕を見る）。
    const ANALYZE_N: u64 = 96 * MIB;

    /// 60 分・48 kHz ステレオの 16 ビットの WAV を `path` に書く（標本は位置から決める雑音と正弦。値は丸ごと作らない）。
    fn write_long_wav(path: &Path) {
        use std::io::Write;
        let frames = AUDIO_SECONDS * AUDIO_RATE;
        let data = frames * 2 * 2;
        let mut f =
            std::io::BufWriter::with_capacity(4 << 20, std::fs::File::create(path).unwrap());
        let mut head = Vec::new();
        head.extend_from_slice(b"RIFF");
        head.extend_from_slice(&((36 + data) as u32).to_le_bytes());
        head.extend_from_slice(b"WAVEfmt ");
        head.extend_from_slice(&16u32.to_le_bytes());
        head.extend_from_slice(&1u16.to_le_bytes());
        head.extend_from_slice(&2u16.to_le_bytes());
        head.extend_from_slice(&(AUDIO_RATE as u32).to_le_bytes());
        head.extend_from_slice(&((AUDIO_RATE * 4) as u32).to_le_bytes());
        head.extend_from_slice(&4u16.to_le_bytes());
        head.extend_from_slice(&16u16.to_le_bytes());
        head.extend_from_slice(b"data");
        head.extend_from_slice(&(data as u32).to_le_bytes());
        f.write_all(&head).unwrap();
        let mut x: u32 = 0x9e37_79b9;
        let mut buf = Vec::with_capacity(1 << 20);
        for i in 0..frames {
            for c in 0..2u32 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                // ゆっくり大きさの変わる雑音（ゲートを通るブロックと通らないブロックを混ぜる）
                let level = ((i / AUDIO_RATE) % 40) as i32 * 300 + c as i32 * 50;
                let s = ((x >> 16) as i32 - 32_768) * level / 12_000;
                buf.extend_from_slice(&(s.clamp(-32_768, 32_767) as i16).to_le_bytes());
            }
            if buf.len() >= 1 << 20 {
                f.write_all(&buf).unwrap();
                buf.clear();
            }
        }
        f.write_all(&buf).unwrap();
        f.flush().unwrap();
    }

    /// 子プロセスに渡す入力の形式（解析のケース）。
    const FORMAT_ENV: &str = "KURA_MEM_SMOKE_FORMAT";
    /// 埋め込みの画像を持つ音声の解析のケース（M13 段 2 の検証の直し）。
    const HELD_CASES: [&str; 2] = ["audio-flac-pictures-analyze", "audio-m4a-covr-analyze"];

    /// 解析のジョブと同じ段で形を読む（段の順に試し、読めた段を返す）。
    fn staged_shape(
        codecs: &CodecSet,
        engine: &Engine,
        path: &Path,
        format: &str,
    ) -> (kura_engine::Shape, kura_engine::codec::PickedStage) {
        codecs
            .shape_path_staged(
                path,
                format,
                &DecodeOptions::default(),
                engine.limits(),
                &NoMonitor,
                None,
                &mut |_| Ok(()),
            )
            .unwrap()
    }

    /// 解析のジョブの見積もり（実際に読む段の `stage_stream_work_bytes` で数えた `estimate_stream` と、その段で形を読む分の
    /// 大きい方。`Run::solve_stream` と同じ）。
    fn analyze_estimate(path: &Path, format: &str) -> u64 {
        let codecs = CodecSet::pinned();
        let engine = Engine::new().unwrap();
        let (shape, stage) = staged_shape(&codecs, &engine, path, format);
        let len = std::fs::metadata(path).unwrap().len();
        let reqs = kura_core::analysis::plan::stream_requests(&shape);
        kura_core::analysis::job::estimate_stream(
            codecs.stage_stream_work_bytes(&stage, format, &shape, len),
            engine.analyses(),
            &shape,
            &reqs,
            TASKS as u64,
        )
        .max(stage.shape_bytes)
    }

    /// 解析の通し：ファイルを解析のジョブと同じ段で流して読み、同じ要求（`stream_requests`）を扇に流して解く。返すのは結果の
    /// 数。
    fn analyze_flow(path: &Path, format: &str) -> usize {
        let engine = Engine::new().unwrap();
        let codecs = CodecSet::pinned();
        let opts = DecodeOptions::default();
        let (shape, stage) = staged_shape(&codecs, &engine, path, format);
        let reqs = kura_core::analysis::plan::stream_requests(&shape);
        let mut fan = engine.analyze_stream(&reqs, &shape);
        codecs
            .decode_stream_with_path(
                stage.id,
                path,
                format,
                &opts,
                engine.limits(),
                &mut fan,
                &NoMonitor,
            )
            .unwrap();
        let got = fan.finish(&NoMonitor);
        assert!(
            got.iter().all(Result::is_ok),
            "{:?}",
            got.iter().map(|r| r.as_ref().err()).collect::<Vec<_>>()
        );
        got.len()
    }

    /// 子プロセス（音声の解析）：`base` は何も作らない、`run` は通しを回す。
    #[test]
    #[ignore = "audio_60min_analyze_stays_within_n・held_pictures_analyze_within_estimate が子プロセスとして起こす"]
    fn analyze_child() {
        let Ok(spec) = std::env::var(CASE_ENV) else {
            return;
        };
        let Some((name, stage)) = spec.split_once(':') else {
            return;
        };
        if !(name == ANALYZE_CASE || HELD_CASES.contains(&name)) || stage == "base" {
            return;
        }
        let path = std::path::PathBuf::from(std::env::var(FILE_ENV).unwrap());
        let format = std::env::var(FORMAT_ENV).unwrap_or_else(|_| "wav".into());
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(TASKS)
            .build()
            .unwrap();
        let t = std::time::Instant::now();
        let n = pool.install(|| analyze_flow(&path, &format));
        eprintln!("{name}: 結果 {n} 個・{:.2} 秒", t.elapsed().as_secs_f64());
    }

    /// 解析の子プロセスを `base`・`run` で起こし、(ピークから基準を引いた量, 基準, `run` の標準エラー)。`/usr/bin/time -l` が
    /// 使えなければ None。
    fn analyze_peak(name: &str, path: &Path, format: &str) -> Option<(u64, u64, String)> {
        let exe = std::env::current_exe().unwrap();
        let run = |stage: &str| -> Option<(u64, String)> {
            let out = time_l()
                .arg(&exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::analyze_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, format!("{name}:{stage}"))
                .env(FILE_ENV, path)
                .env(FORMAT_ENV, format)
                .output()
                .ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let footprint = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(out.status.success(), "{stage}: {stderr}");
            Some((footprint, stderr))
        };
        let (base, _) = run("base")?;
        let (peak, log) = run("run")?;
        Some((peak.saturating_sub(base), base, log))
    }

    /// M13 段 2（D12）：60 分・48 kHz ステレオの 16 ビットの WAV を流して解析する子プロセスのピークから基準を引いた量が、
    /// N（96 MiB）以下で、解析のジョブの見積もり（`estimate_stream`）× 1.25 ＋ 4 MiB 以下。値（1.38 GB）を持たない。
    /// 重い（691 MB のファイルを書く）ので、ふだんは回さない：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::audio_60min_analyze -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_60min_analyze_stays_within_n() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.wav");
        let t = std::time::Instant::now();
        write_long_wav(&path);
        eprintln!(
            "{ANALYZE_CASE}: WAV を書いた（{:.1} 秒）",
            t.elapsed().as_secs_f64()
        );
        let est = analyze_estimate(&path, "wav");
        let Some((used, base, log)) = analyze_peak(ANALYZE_CASE, &path, "wav") else {
            eprintln!(
                "/usr/bin/time -l が使えないので、音声の解析のメモリの煙のテストを見送ります"
            );
            return;
        };
        let took = log
            .lines()
            .find(|l| l.starts_with(ANALYZE_CASE))
            .unwrap_or_default()
            .to_string();
        eprintln!(
            "{ANALYZE_CASE}: 通し {:.1} MiB（N {:.1}・見積もり {:.1}）・基準 {:.1} MiB・値なら {:.1} MiB・{took}",
            mib(used),
            mib(ANALYZE_N),
            mib(est),
            mib(base),
            mib(AUDIO_SECONDS * AUDIO_RATE * 2 * 4),
        );
        assert!(
            used <= ANALYZE_N,
            "{ANALYZE_CASE}: 実測 {used} バイト > N {ANALYZE_N}"
        );
        assert!(
            used <= bound(est),
            "{ANALYZE_CASE}: 実測 {used} バイト > 見積もり {est} × 1.25 ＋ 4 MiB"
        );
    }

    /// 2 秒・44.1 kHz ステレオの FLAC の STREAMINFO の後ろに、PICTURE（各 `size` バイトの画像）を `n` 個差し込む。
    fn flac_with_pictures(n: usize, size: usize) -> Vec<u8> {
        let v = InputGen::AudioNoise {
            rate: 44_100,
            channels: 2,
            frames: 88_200,
            seed: 7,
        }
        .generate()
        .unwrap();
        let bytes = CodecSet::pinned()
            .encode_bytes(&v, "flac", &json!({ "bits": 16 }), &NoMonitor)
            .unwrap()
            .0;
        let at = 4 + 4 + 34;
        let mut f = bytes[..at].to_vec();
        let was_last = f[4] & 0x80 != 0;
        f[4] &= 0x7f;
        for i in 0..n {
            let mut body = 3u32.to_be_bytes().to_vec();
            body.extend_from_slice(&9u32.to_be_bytes());
            body.extend_from_slice(b"image/png");
            body.extend_from_slice(&[0u8; 20]);
            body.extend_from_slice(&u32::try_from(size).unwrap().to_be_bytes());
            body.resize(body.len() + size, 0x11);
            f.push(6 | if was_last && i + 1 == n { 0x80 } else { 0 });
            f.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes()[1..]);
            f.extend_from_slice(&body);
        }
        f.extend_from_slice(&bytes[at..]);
        f
    }

    /// ffmpeg の AAC の m4a（フィクスチャ。moov が最後）の moov の後ろに、`size` バイトの covr を持つ udta/meta/ilst を足す。
    fn m4a_with_covr(size: usize) -> Vec<u8> {
        let b = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../kura-engine/fixtures/aac-lc-ffmpeg.m4a"),
        )
        .unwrap();
        let atom = |kind: &[u8; 4], body: &[u8]| {
            let mut o = u32::try_from(8 + body.len())
                .unwrap()
                .to_be_bytes()
                .to_vec();
            o.extend_from_slice(kind);
            o.extend_from_slice(body);
            o
        };
        let mut data = 14u32.to_be_bytes().to_vec();
        data.extend_from_slice(&[0; 4]);
        data.resize(data.len() + size, 0x55);
        let ilst = atom(b"ilst", &atom(b"covr", &atom(b"data", &data)));
        let mut hdlr = vec![0u8; 8];
        hdlr.extend_from_slice(b"mdirappl");
        hdlr.extend_from_slice(&[0u8; 9]);
        let mut meta = vec![0u8; 4];
        meta.extend_from_slice(&atom(b"hdlr", &hdlr));
        meta.extend_from_slice(&ilst);
        let udta = atom(b"udta", &atom(b"meta", &meta));
        let mut at = 0usize;
        let mut moov = None;
        while at + 8 <= b.len() {
            let s = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            if &b[at + 4..at + 8] == b"moov" {
                moov = Some((at, s));
            }
            at += s;
        }
        let (m, ms) = moov.unwrap();
        assert_eq!(m + ms, b.len(), "moov が最後でない");
        let mut f = b.clone();
        f[m..m + 4].copy_from_slice(&u32::try_from(ms + udta.len()).unwrap().to_be_bytes());
        f.extend_from_slice(&udta);
        f
    }

    /// M13 段 2 の検証の直し：大きな画像を埋め込んだ FLAC（15 MiB の PICTURE が 3 つ）と m4a（30 MiB の covr）を流して
    /// 解析する子プロセスのピークから基準を引いた量が、解析のジョブの見積もり × 1.25 ＋ 4 MiB 以下（読み手が持ち続ける画像を
    /// 数える。前の見積もりは中身によらない定数で、FLAC は 9.4 MiB に対して山 46.5 MiB だった）。M16 段 1 の自作の FLAC の
    /// 読み手は PICTURE を読み飛ばすので、FLAC の見積もりは画像を数えず、実測も画像の分を持たないことをこの上限で確かめる。
    /// m4a も M16 段 4 から自作の MP4 の読み口（AAC）で読み、covr を読み飛ばすので同じ（前の symphonia の読み口は covr を持った）。
    #[test]
    fn held_pictures_analyze_within_estimate() {
        let dir = tempfile::tempdir().unwrap();
        for (name, format, bytes) in [
            (HELD_CASES[0], "flac", flac_with_pictures(3, 15 << 20)),
            (HELD_CASES[1], "m4a", m4a_with_covr(30 << 20)),
        ] {
            let path = dir.path().join(format!("{name}.{format}"));
            std::fs::write(&path, &bytes).unwrap();
            let est = analyze_estimate(&path, format);
            // どちらの見積もりも画像を数えない（自作の読み手は画像を持たない）
            assert!(est < (bytes.len() as u64), "{name}: 見積もり {est}");
            let Some((used, base, _)) = analyze_peak(name, &path, format) else {
                eprintln!(
                    "/usr/bin/time -l が使えないので、{name} のメモリの煙のテストを見送ります"
                );
                return;
            };
            eprintln!(
                "{name}: 通し {:.1} MiB（見積もり {:.1}・ファイル {:.1}）・基準 {:.1} MiB",
                mib(used),
                mib(est),
                mib(bytes.len() as u64),
                mib(base)
            );
            assert!(
                used <= bound(est),
                "{name}: 実測 {used} バイト > 見積もり {est} × 1.25 ＋ 4 MiB"
            );
        }
    }
    /// 子プロセスのピーク（テスト `test` を、ケース `spec` で起こす）。`/usr/bin/time -l` が使えなければ None。
    fn peak_of(test: &str, spec: &str) -> Option<u64> {
        let exe = std::env::current_exe().unwrap();
        let out = time_l()
            .arg(exe)
            .args([
                "--exact",
                test,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(CASE_ENV, spec)
            .output()
            .ok()?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        let footprint = stderr
            .lines()
            .find(|l| l.contains("peak memory footprint"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())?;
        assert!(out.status.success(), "{spec}: {stderr}");
        Some(footprint)
    }

    /// M13 段 1（E41 の実測）：60 分の音声の 1 手の子プロセスのピーク（流し解きを含む最初の表示 ＋ 1 手）から基準を引いた量が、
    /// N（源の LRU の上限 ＋ 64 MiB）以下で、見積もり（範囲の描画の見積もりのピーク ＋ キャッシュが数える源の LRU）× 1.25 ＋
    /// 4 MiB 以下。重い（デバッグのビルドで数十秒を 2 回）ので、ふだんは回さない：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::audio_60min_step -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_60min_step_stays_within_n() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(TASKS)
            .build()
            .unwrap();
        let (first_est, step_est, reads) = pool.install(audio_flow);
        let test = "mem_smoke::tests::audio_child";
        let (Some(base), Some(run)) = (
            peak_of(test, &format!("{AUDIO_CASE}:base")),
            peak_of(test, &format!("{AUDIO_CASE}:run")),
        ) else {
            eprintln!("/usr/bin/time -l が使えないので、音声のメモリの煙のテストを見送ります");
            return;
        };
        let used = run.saturating_sub(base);
        let n = AUDIO_LRU + 64 * MIB;
        let est = first_est.max(step_est);
        eprintln!(
            "{AUDIO_CASE}: 通し {:.1} MiB（N {:.1}・見積もり 最初の表示 {:.1}／1 手 {:.1} ＋ 源の LRU {:.1}）・1 手で源が作った\
             チャンク {reads}・基準 {:.1} MiB",
            mib(used),
            mib(n),
            mib(first_est),
            mib(step_est),
            mib(AUDIO_LRU),
            mib(base),
        );
        assert!(used <= n, "{AUDIO_CASE}: 実測 {used} バイト > N {n}");
        assert!(
            used <= bound(est + AUDIO_LRU),
            "{AUDIO_CASE}: 実測 {used} バイト > 見積もり {} × 1.25 ＋ 4 MiB",
            est + AUDIO_LRU
        );
    }

    // ---- M13 段 3：60 分の音声の保存（流して書く） ----

    /// 子プロセスに渡す保存のケース。
    const SAVE_CASE: &str = "audio-60min-save";
    /// 保存の N（源の LRU の上限 ＋ 128 MiB。窓・エンコーダの流れの作業領域・ダイジェスト・流し解きの結果）。音声のチャンク
    /// （1 チャンネル 256 KiB）を libmalloc が抱える分は、アプリと同じ設定（`MallocSpaceEfficient`。[`time_l`]）で返るので数えない
    /// （M13 段 7。設定なしでは FLAC 163・ogg 196・WAV 158 MiB、ありでは 25.5・34.5・25.4 MiB。ADR-183）。
    const SAVE_N: u64 = AUDIO_LRU + 128 * MIB;

    /// 子プロセスに渡すイコライザの位相（`minimum`・`linear`。なければイコライザなし。M17 段 9）。
    const EQ_ENV: &str = "KURA_MEM_SMOKE_EQ";

    /// 保存の文書：イコライザなしは [`audio_document`]、ありは正規化の前に 8 段のイコライザ（`phase`）を挟んだもの（bench edit の
    /// NFR-22 と同じ文書）。
    fn save_graph(frames: u64, eq: Option<&str>) -> Graph {
        match eq {
            None => audio_document(frames, -2.0),
            Some(phase) => {
                crate::bench_edit::eq::save_document(AUDIO_RATE as u32, frames, Some(phase))
                    .unwrap()
            }
        }
    }

    /// 保存の見積もり（60 分の合成の源を遅延の入力に、trim → fade → （イコライザ）→ normalize → gain → set_loop を `format` に
    /// 流して書く）。
    fn save_estimate(format: &str, opts: &serde_json::Value, eq: Option<&str>) -> u64 {
        let frames = AUDIO_SECONDS * AUDIO_RATE;
        let engine = Engine::new().unwrap();
        let codecs = CodecSet::pinned();
        let shape = kura_engine::Shape::Audio {
            rate: AUDIO_RATE as u32,
            channels: 2,
            frames: kura_engine::Dim::Exact(frames),
        };
        let plan = engine
            .compile(
                &save_graph(frames, eq),
                &BTreeMap::from([(InputId(0), shape)]),
            )
            .unwrap();
        let spec = EstimateSpec::new(TASKS as u64)
            .stream(OutputId(0))
            .digests(true)
            .input(
                InputId(0),
                Source::Lazy {
                    resident: AUDIO_LRU,
                },
            )
            .output(
                OutputId(0),
                Sink::Encode {
                    codecs: &codecs,
                    format,
                    opts,
                },
            );
        engine.estimate(&plan, &spec, None).unwrap().peak
    }

    /// 保存の通し：60 分・48 kHz ステレオの合成の源（LRU 64 MiB）を遅延の入力にして、計画の出力を `format` に流して書く
    /// （書き先は一時のファイル）。返すのは書いたバイト数。
    fn save_flow(format: &str, opts: &serde_json::Value, eq: Option<&str>, out: &Path) -> u64 {
        use kura_engine::render::cache::{Fingerprint, FingerprintedInput, NodeCache};
        use kura_engine::testing::source::SyntheticSource;
        use kura_engine::value::{Audio, AudioMeta};
        use std::sync::Arc;
        let frames = AUDIO_SECONDS * AUDIO_RATE;
        let engine = Engine::new().unwrap();
        let codecs = CodecSet::pinned();
        let src = Arc::new(SyntheticSource::new(
            AUDIO_RATE as u32,
            2,
            frames,
            7,
            AUDIO_LRU,
        ));
        let value = Value::Audio(Arc::new(
            Audio::from_source(src, AudioMeta::default()).unwrap(),
        ));
        let shapes = BTreeMap::from([(InputId(0), value.shape())]);
        let inputs = BTreeMap::from([(
            InputId(0),
            FingerprintedInput {
                value,
                source: Digest([1; 32]),
                fingerprint: Fingerprint(Digest([2; 32])),
            },
        )]);
        let plan = engine.compile(&save_graph(frames, eq), &shapes).unwrap();
        let mut cache = NodeCache::new(0);
        let mut stream = engine
            .output_stream(&plan, &inputs, &mut cache, OutputId(0), &NoMonitor)
            .unwrap();
        let mut file = std::io::BufWriter::new(std::fs::File::create(out).unwrap());
        let se = codecs
            .encode_stream(&mut stream, format, opts, &mut file, &NoMonitor)
            .unwrap();
        use std::io::Write;
        file.flush().unwrap();
        se.bytes
    }

    fn save_opts(format: &str) -> serde_json::Value {
        match format {
            "ogg" => json!({ "quality": 5 }),
            _ => json!({}),
        }
    }

    /// 子プロセス（音声の保存）：`base` は何も作らない、`run` は通しを回す。
    #[test]
    #[ignore = "audio_60min_save_stays_within_n が子プロセスとして起こす"]
    fn save_child() {
        let Ok(spec) = std::env::var(CASE_ENV) else {
            return;
        };
        let Some((name, stage)) = spec.split_once(':') else {
            return;
        };
        if name != SAVE_CASE || stage == "base" {
            return;
        }
        let path = std::path::PathBuf::from(std::env::var(FILE_ENV).unwrap());
        let format = std::env::var(FORMAT_ENV).unwrap_or_else(|_| "flac".into());
        let eq = std::env::var(EQ_ENV).ok();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(TASKS)
            .build()
            .unwrap();
        let t = std::time::Instant::now();
        let n = pool.install(|| save_flow(&format, &save_opts(&format), eq.as_deref(), &path));
        eprintln!(
            "{name}・{format}・イコライザ {}: {n} バイト・{:.2} 秒",
            eq.as_deref().unwrap_or("なし"),
            t.elapsed().as_secs_f64()
        );
    }

    /// 保存の子プロセスを基準と通しの 2 回起こし、ピークの差を N と見積もりに照らして、外れたら `failed` に足す。
    /// `/usr/bin/time -l` が使えなければ false。
    fn check_save(dir: &Path, format: &str, eq: Option<&str>, failed: &mut Vec<String>) -> bool {
        let est = save_estimate(format, &save_opts(format), eq);
        let tag = eq.map_or_else(
            || format.to_string(),
            |p| format!("{format}・イコライザ {p}"),
        );
        let path = dir.join(format!("out.{format}"));
        let exe = std::env::current_exe().unwrap();
        let run = |stage: &str| -> Option<(u64, String)> {
            let mut cmd = time_l();
            cmd.arg(&exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::save_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, format!("{SAVE_CASE}:{stage}"))
                .env(FILE_ENV, &path)
                .env(FORMAT_ENV, format);
            match eq {
                Some(p) => cmd.env(EQ_ENV, p),
                // 親の環境に残っていても、イコライザなしのケースの子に漏らさない
                None => cmd.env_remove(EQ_ENV),
            };
            let out = cmd.output().ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let footprint = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(out.status.success(), "{stage}: {stderr}");
            Some((footprint, stderr))
        };
        let (Some((base, _)), Some((peak, log))) = (run("base"), run("run")) else {
            eprintln!("/usr/bin/time -l が使えないので、保存のメモリの煙のテストを見送ります");
            return false;
        };
        let used = peak.saturating_sub(base);
        let line = log
            .lines()
            .find(|l| l.contains(SAVE_CASE))
            .unwrap_or("")
            .to_string();
        eprintln!(
            "{SAVE_CASE}・{tag}: 通し {:.1} MiB（N {:.1}・見積もり {:.1}）・基準 {:.1} MiB・{line}",
            mib(used),
            mib(SAVE_N),
            mib(est),
            mib(base),
        );
        if used > SAVE_N {
            failed.push(format!("{tag}: 実測 {used} バイト > N {SAVE_N}"));
        }
        if used > bound(est) {
            failed.push(format!(
                "{tag}: 実測 {used} バイト > 見積もり {est} × 1.25 ＋ 4 MiB"
            ));
        }
        true
    }

    /// M13 段 3（E7）：60 分・48 kHz ステレオの合成の源を FLAC・ogg q5 に流して書く子プロセスのピークから基準を引いた量が、
    /// N（源の LRU ＋ 128 MiB）以下で、保存の見積もり（`EstimateSpec::stream`）× 1.25 ＋ 4 MiB 以下。値（1.38 GB）も書いた
    /// バイト列も持たない。重いので、ふだんは回さない：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::audio_60min_save -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_60min_save_stays_within_n() {
        let dir = tempfile::tempdir().unwrap();
        let mut failed: Vec<String> = Vec::new();
        for format in ["flac", "ogg", "wav"] {
            if !check_save(dir.path(), format, None, &mut failed) {
                return;
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// M17 段 9（NFR-22 の通しのメモリ）：60 分・48 kHz ステレオの合成の源を、正規化の前に 8 段のイコライザ（最小位相・直線位相）を
    /// 挟んで FLAC に流して書く子プロセスのピークから基準を引いた量が、N（源の LRU ＋ 128 MiB）以下で、保存の見積もり × 1.25 ＋
    /// 4 MiB 以下。最小位相は状態の表（区切りの状態）を、直線位相は FFT の作業列と H を持つ。重いので、ふだんは回さない：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::audio_60min_eq_save -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_60min_eq_save_stays_within_n() {
        let dir = tempfile::tempdir().unwrap();
        let mut failed: Vec<String> = Vec::new();
        for phase in ["minimum", "linear"] {
            if !check_save(dir.path(), "flac", Some(phase), &mut failed) {
                return;
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    // ---- M13 段 4C（F15）：60 分の音声のエディタの 1 手（kura-core のエディタの道） ----

    /// 子プロセスに渡すエディタのケース。
    const EDITOR_CASE: &str = "audio-editor-60min";
    /// 同じ通しのあとに、8 段の最小位相のイコライザを足して流し解き、アナライザのタイル（48 チャンク）とスペクトログラムの全体を
    /// 頼み切るケース（M17 段 9）。
    const EDITOR_EQ_CASE: &str = "audio-editor-60min-eq";
    /// 同じ通しのあとに、コンプ（クリーン）を足して流し解き、圧縮量の段を曲の全体を見る表示で頼み切る（重ねとメーター。
    /// M18 段 6）ケース。
    const EDITOR_DYN_CASE: &str = "audio-editor-60min-dyn";
    /// 子プロセスに渡すアイテムの ID（`FILE_ENV` はライブラリの場所）。
    const ITEM_ENV: &str = "KURA_MEM_SMOKE_ITEM";
    /// 子プロセスが結果の JSON の行の頭に付ける印。
    const RESULT_MARK: &str = "KURA_MEM_SMOKE_RESULT ";
    /// エディタの N：保存の N（源の LRU の上限 ＋ 128 MiB：窓・作業領域・流し解きの結果。裏の仕事は保存と
    /// 同じく出力を窓ごとに流す）に、エディタが持ち続ける分の上限 70 MiB（design-stage46.md §1.7：区間の表示 24 MiB × 2 ＋
    /// 波形の段 3 つ）を足したもの。
    const EDITOR_N: u64 = SAVE_N + 70 * MIB;
    /// 持ち続ける分（`CacheLease::extra`）の上限（A18 と同じ）。
    const EDITOR_EXTRA: u64 = 70 * MIB;
    /// 圧縮量の段を出しているときに extra に足す分：ダイナミクスの置き場（`DynStore` の LRU 8 MiB。M18 段 6）。
    const DYN_STORE: u64 = kura_core::edit::editor::audio::dynamics::DYN_STORE_BYTES;
    /// スペクトル・スペクトログラムを出しているときに extra に足す分：アナライザとスペクトログラムが分け合う置き場
    /// （`SpecStore` の LRU。M17 段 9 の利用者の決定で、上限は 70 ＋ 16 ＝ 86 MiB、N も同じだけ足す。ADR-241）。
    const SPEC_STORE: u64 = kura_core::edit::editor::audio::spec::SPEC_STORE_BYTES;
    /// 子が種類ごとに当てる手の数。
    const EDITOR_STEPS: usize = 8;

    /// 子プロセス（音声のエディタ）：`base` はライブラリを開いて実行の場とコーデックの組を作るだけ。`run` は 60 分の WAV を
    /// 区間（48 チャンク）の表示で開き、文書（trim → fade → gain → set_loop）を作って裏の仕事（波形の段・ラウドネス）を
    /// 済ませ、フェードインの終わり・trim の終わり・ループ点・gain の手を種類ごとに当て、gain のあとの裏の仕事を済ませて
    /// 閉じる。エディタの数（キャッシュ・持ち続ける分・確保の見積もりのピークの最大）を 1 行の JSON で標準出力に書く。
    /// [`EDITOR_EQ_CASE`] では、閉じる前にイコライザ・アナライザ・スペクトログラムを足す（[`EDITOR_EQ_CASE`] の説明）。
    /// [`EDITOR_DYN_CASE`] では、閉じる前にコンプを足して圧縮量の段を頼み切る（[`EDITOR_DYN_CASE`] の説明）。
    #[test]
    #[ignore = "audio_editor_60min_stays_within_n・audio_editor_60min_eq_stays_within_n・audio_editor_60min_dyn_stays_within_n が子プロセスとして起こす"]
    fn editor_child() {
        use crate::bench_edit::audio::{self, AudioEditor, Kind};
        let Ok(spec) = std::env::var(CASE_ENV) else {
            return;
        };
        let Some((name, stage)) = spec.split_once(':') else {
            return;
        };
        if name != EDITOR_CASE && name != EDITOR_EQ_CASE && name != EDITOR_DYN_CASE {
            return;
        }
        let with_eq = name == EDITOR_EQ_CASE;
        let with_dyn = name == EDITOR_DYN_CASE;
        let lib = std::path::PathBuf::from(std::env::var(FILE_ENV).unwrap());
        let item: i64 = std::env::var(ITEM_ENV).unwrap().parse().unwrap();
        let session = kura_core::library::LibrarySession::open(
            &lib,
            audio::quiet(),
            audio::services(TASKS, TASKS, None),
        )
        .unwrap();
        session.wait_ready();
        crate::bench_app::settle(&session).unwrap();
        let engine = session.engine().unwrap();
        let budget = engine.runtime().unwrap().budget().total();
        let _codecs = engine.codecs();
        if stage == "base" {
            session.close();
            println!("{RESULT_MARK}{}", json!({ "stage": "base" }));
            return;
        }
        let frames = AUDIO_SECONDS * AUDIO_RATE;
        // 見立てのための数：確保器の目印で、エディタを開いてからの生きている確保（解放した分を引いた総量）の山を段ごとに数える
        // （確保器が抱える解放済みの領域は入らない。判定には使わない）
        let meter = crate::ALLOC.meter();
        meter.start(u64::MAX);
        let mut heap = Vec::new();
        // 持ち続ける分（extra）も段ごとに：段の終わりの値と、そこまでの最大
        let mut extras: Vec<(String, u64, u64)> = Vec::new();
        let mut phase = |name: &str, ed: &crate::bench_edit::audio::AudioEditor<'_>| {
            heap.push((name.to_string(), meter.peak()));
            meter.reset_peak();
            let now = ed.counts().map_or(0, |c| c.extra);
            extras.push((name.to_string(), now, ed.held.max_extra));
        };
        let t = std::time::Instant::now();
        let mut ed = AudioEditor::open(&session, item, frames).unwrap();
        let open_ms = ed.open_ns as f64 / 1e6;
        let input = ed.opened.cache_bytes;
        phase("open", &ed);
        ed.setup().unwrap();
        phase("setup", &ed);
        let first = ed.settle(true).unwrap();
        phase("work-setup", &ed);
        for kind in Kind::ALL {
            for i in 0..EDITOR_STEPS {
                ed.step(kind, i).unwrap();
            }
            phase(kind.key(), &ed);
        }
        let after = ed.settle(true).unwrap();
        phase("work-gain", &ed);
        let mut eq = serde_json::Value::Null;
        if with_eq {
            use crate::bench_edit::eq::{drive_spectrum, eq_params};
            let t = std::time::Instant::now();
            let info = ed
                .add_eq(eq_params(AUDIO_RATE as u32, 3.0, "minimum"))
                .unwrap();
            assert!(
                info.solving.is_some(),
                "60 分のイコライザが裏の仕事になりません"
            );
            let (slices, _) = ed.solve().unwrap();
            let solve_ms = t.elapsed().as_secs_f64() * 1e3;
            phase("eq-solve", &ed);
            ed.settle(true).unwrap();
            phase("work-eq", &ed);
            let r = drive_spectrum(&mut ed, frames).unwrap();
            phase("spectrum", &ed);
            eq = json!({
                "solve_ms": solve_ms,
                "slices": slices.len(),
                "tiles_ms": r.tiles as f64 / 1e6,
                "spectro_ms": r.spectro as f64 / 1e6,
                "spectro_level": r.level,
            });
        }
        let mut dynamics = serde_json::Value::Null;
        if with_dyn {
            use crate::bench_edit::dynamics::{compress_params, drive_stage};
            let t = std::time::Instant::now();
            let info = ed
                .add_node("audio.compress", 1, compress_params("clean", -20.0))
                .unwrap();
            assert!(
                info.solving.is_some(),
                "60 分のコンプが裏の仕事になりません"
            );
            let (slices, _) = ed.solve().unwrap();
            let solve_ms = t.elapsed().as_secs_f64() * 1e3;
            phase("dyn-solve", &ed);
            ed.settle(true).unwrap();
            phase("work-dyn", &ed);
            let node = ed.added(0).unwrap();
            let r = drive_stage(&mut ed, node, frames).unwrap();
            phase("dyn-stage", &ed);
            dynamics = json!({
                "solve_ms": solve_ms,
                "slices": slices.len(),
                "meter_ms": r.meter as f64 / 1e6,
                "whole_ms": r.whole as f64 / 1e6,
                "stage_slices": r.slices.len(),
            });
        }
        let peak = ed.take_admitted_peak().unwrap();
        let held = ed.held;
        let (restored, _, work_files) = ed.close().unwrap();
        session.close();
        println!(
            "{RESULT_MARK}{}",
            json!({
                "stage": "run",
                "budget": budget,
                "open_ms": open_ms,
                "input_cache_bytes": input,
                "max_cache_bytes": held.max_cache,
                "max_extra_bytes": held.max_extra,
                "max_lease_bytes": held.max_lease,
                "admitted_peak_bytes": peak,
                "first_work_ms": first.loudness.1 as f64 / 1e6,
                "gain_work_ms": after.loudness.1 as f64 / 1e6,
                "restored": restored,
                "work_files": work_files,
                "seconds": t.elapsed().as_secs_f64(),
                "heap_peaks": heap,
                "extra_by_phase": extras,
                "eq": eq,
                "dynamics": dynamics,
            })
        );
    }

    /// M13 段 4C（F15）：60 分・48 kHz ステレオの 16 ビットの WAV をアプリの取り込みのジョブで新しいライブラリに入れ、子プロセスで
    /// kura-core のエディタを通して開いて手を当てる（`editor_child`）。ピークから基準（ライブラリ・実行の場・コーデックの組を作る
    /// だけの子）を引いた量が、N（[`EDITOR_N`]）以下で、エディタの見積もり（キャッシュが持つ量（入力の源の LRU の上限を含む）の
    /// 最大 ＋ 描く前に確保した見積もりのピークの最大 ＋ 持ち続ける分（`extra`）の最大）× 1.25 ＋ 4 MiB
    /// 以下。持ち続ける分は 70 MiB 以下、閉じたら予算と作業用のファイルが戻る。重い
    /// （691 MB のファイルを書いて取り込む）ので、ふだんは回さない：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::audio_editor_60min -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_editor_60min_stays_within_n() {
        editor_60min(EDITOR_CASE);
    }

    /// M17 段 9（NFR-17 の続き）：[`audio_editor_60min_stays_within_n`] の通しのあとに、8 段の最小位相のイコライザを足して
    /// 流し解き、アナライザのタイル（48 チャンク）とスペクトログラムの全体（幅 1,200 px・分ける）を頼み切る。判定は同じ
    /// （N・見積もり × 1.25 ＋ 4 MiB・閉じたら戻る）で、N と持ち続ける分の上限にはスペクトルの置き場の 16 MiB を足す
    /// （[`SPEC_STORE`]。持ち続ける分は 86 MiB 以下）。重いので、ふだんは回さない：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::audio_editor_60min_eq -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_editor_60min_eq_stays_within_n() {
        editor_60min(EDITOR_EQ_CASE);
    }

    /// M18 段 6（NFR-17 の続き）：[`audio_editor_60min_stays_within_n`] の通しのあとに、コンプ（クリーン）を足して流し解き、
    /// 圧縮量の段（重ねとメーター）を曲の全体を見る表示（幅 1,200 px）で頼み切る。判定は同じで、N と持ち続ける分の上限には
    /// ダイナミクスの置き場の 8 MiB を足す（[`DYN_STORE`]。持ち続ける分は 78 MiB 以下）。重いので、ふだんは回さない：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::audio_editor_60min_dyn -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn audio_editor_60min_dyn_stays_within_n() {
        editor_60min(EDITOR_DYN_CASE);
    }

    /// エディタの煙のテストの本体（ケース `case` の子を基準と通しの 2 回起こして照らす）。
    fn editor_60min(case: &str) {
        use crate::bench_edit::audio;
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let t = std::time::Instant::now();
        audio::write_wav(
            &src.join("long.wav"),
            AUDIO_RATE as u32,
            AUDIO_SECONDS * AUDIO_RATE,
        )
        .unwrap();
        let lib = dir.path().join("editor.kuralib");
        let item = audio::prepare_library(&lib, &src).unwrap();
        // ライブラリが写しを持つので、元の WAV は消す
        std::fs::remove_dir_all(&src).unwrap();
        eprintln!(
            "{case}: WAV を書いて取り込んだ（{:.1} 秒）",
            t.elapsed().as_secs_f64()
        );
        let exe = std::env::current_exe().unwrap();
        let run = |stage: &str| -> Option<(u64, serde_json::Value)> {
            let out = time_l()
                .arg(&exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::editor_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, format!("{case}:{stage}"))
                .env(FILE_ENV, &lib)
                .env(ITEM_ENV, item.to_string())
                .output()
                .ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let footprint = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(out.status.success(), "{stage}: {stderr}");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let got = stdout
                .lines()
                .find_map(|l| l.strip_prefix(RESULT_MARK))
                .and_then(|l| serde_json::from_str(l).ok())
                .unwrap_or_else(|| panic!("{stage}: 結果がありません: {stdout} {stderr}"));
            Some((footprint, got))
        };
        let (Some((base, _)), Some((peak, got))) = (run("base"), run("run")) else {
            eprintln!(
                "/usr/bin/time -l が使えないので、音声のエディタのメモリの煙のテストを見送ります"
            );
            return;
        };
        let used = peak.saturating_sub(base);
        let field = |k: &str| got[k].as_u64().unwrap();
        let (cache, extra, admitted) = (
            field("max_cache_bytes"),
            field("max_extra_bytes"),
            field("admitted_peak_bytes"),
        );
        let est = cache + extra + admitted;
        // スペクトル・スペクトログラムを出すケースは、置き場の分だけ上限を足す
        let store = match case {
            EDITOR_EQ_CASE => SPEC_STORE,
            EDITOR_DYN_CASE => DYN_STORE,
            _ => 0,
        };
        let (n, extra_cap) = (EDITOR_N + store, EDITOR_EXTRA + store);
        eprintln!(
            "{case}: 通し {:.1} MiB（N {:.1}・見積もり {:.1} ＝ キャッシュ {:.1}（入力の源の LRU {:.1} を含む）＋ 確保の見積もりの\
             ピーク {:.1} ＋ 持ち続ける分 {:.1}。見積もり × 1.25 ＋ 4 MiB を {:+.1} MiB）・基準 {:.1} MiB・開く {:.1} ms・\
             裏の仕事 {:.0} ms（文書を作ったあと）／{:.0} ms（gain のあと）・予算 {:.0} MiB・子 {:.1} 秒",
            mib(used),
            mib(n),
            mib(est),
            mib(cache),
            mib(field("input_cache_bytes")),
            mib(admitted),
            mib(extra),
            (used as f64 - bound(est) as f64) / MIB as f64,
            mib(base),
            got["open_ms"].as_f64().unwrap_or(0.0),
            got["first_work_ms"].as_f64().unwrap_or(0.0),
            got["gain_work_ms"].as_f64().unwrap_or(0.0),
            mib(field("budget")),
            got["seconds"].as_f64().unwrap_or(0.0),
        );
        // 見立て：生きている確保の山（段ごと）。通しとの差は、確保器が抱える解放済みの領域・スタックなど
        let heap: Vec<(String, u64)> = got["heap_peaks"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| Some((p[0].as_str()?.to_string(), p[1].as_u64()?)))
                    .collect()
            })
            .unwrap_or_default();
        if !got["eq"].is_null() {
            eprintln!("{case}: イコライザ・スペクトル {}", got["eq"]);
        }
        if !got["dynamics"].is_null() {
            eprintln!("{case}: コンプ・圧縮量の段 {}", got["dynamics"]);
        }
        // 見立て：持ち続ける分（段の終わり・そこまでの最大。MiB）
        if let Some(a) = got["extra_by_phase"].as_array() {
            eprintln!(
                "{case}: 持ち続ける分（段の終わり／そこまでの最大） {}",
                a.iter()
                    .filter_map(|p| Some(format!(
                        "{} {:.1}／{:.1}",
                        p[0].as_str()?,
                        mib(p[1].as_u64()?),
                        mib(p[2].as_u64()?)
                    )))
                    .collect::<Vec<_>>()
                    .join("・")
            );
        }
        let heap_max = heap.iter().map(|(_, b)| *b).max().unwrap_or(0);
        eprintln!(
            "{case}: 生きている確保の山 {:.1} MiB（{}）・通しとの差 {:.1} MiB",
            mib(heap_max),
            heap.iter()
                .map(|(n, b)| format!("{n} {:.1}", mib(*b)))
                .collect::<Vec<_>>()
                .join("・"),
            (used as f64 - heap_max as f64) / MIB as f64,
        );
        let mut failed: Vec<String> = Vec::new();
        if used > n {
            failed.push(format!("実測 {used} バイト > N {n}"));
        }
        if used > bound(est) {
            failed.push(format!(
                "実測 {used} バイト > 見積もり {est} × 1.25 ＋ 4 MiB"
            ));
        }
        if extra > extra_cap {
            failed.push(format!(
                "持ち続ける分 {extra} バイト > {:.0} MiB",
                mib(extra_cap)
            ));
        }
        if got["restored"] != true || got["work_files"] != 0 {
            failed.push(format!(
                "閉じたあと予算か作業用のファイルが戻りません: {got}"
            ));
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    // ---- M14 段 8：一括加工のジョブのメモリ（NFR-17。利用者の決定 3） ----

    /// 子プロセスに渡す一括のケース。
    const BATCH_CASE: &str = "batch";
    /// 子プロセスに渡す一括の向き（`overwrite`・`save-as`・`merge`）。
    const MODE_ENV: &str = "KURA_MEM_SMOKE_MODE";
    /// 子プロセスに渡す予算（バイト）。
    const BUDGET_ENV: &str = "KURA_MEM_SMOKE_BUDGET";
    /// 一括の煙のテストのアイテムの数。
    const BATCH_ITEMS: usize = 1000;

    /// 子プロセス（一括加工）：`base` はライブラリを開いて実行の場とコーデックの組を作るだけ。`run` は全部のアイテムに、上書き・
    /// 別名ならライブラリのレシピ（ID のいちばん小さいもの。画像は「トリム・4 倍」、音声は「コンプ → リミッター」）の一括を、
    /// `merge` ならスプライトシートの一括を積み、一括のジョブが終わるまで予算の一括の
    /// 使用量を 2 ms ごとに見て最大を覚える（終わったらすぐ終える。後のジョブは待たない）。1 行の JSON で標準出力に書く。
    #[test]
    #[ignore = "batch_1000_stays_within_the_budget・batch_audio_1000_stays_within_the_budget が子プロセスとして起こす"]
    fn batch_child() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

        use kura_core::edit::batch::{
            BatchMode, BatchRequest, DEFAULT_SAVE_AS_NAME, DEFAULT_SHEET_NAME, MergeRequest,
            RecipeSource, start_batch, start_merge,
        };
        use kura_engine::selection::SheetParams;

        use crate::bench_edit::audio;

        let Ok(spec) = std::env::var(CASE_ENV) else {
            return;
        };
        let Some((name, stage)) = spec.split_once(':') else {
            return;
        };
        if name != BATCH_CASE {
            return;
        }
        let lib = std::path::PathBuf::from(std::env::var(FILE_ENV).unwrap());
        let mode = std::env::var(MODE_ENV).unwrap();
        let budget: u64 = std::env::var(BUDGET_ENV).unwrap().parse().unwrap();
        let session = kura_core::library::LibrarySession::open(
            &lib,
            audio::quiet(),
            audio::services(TASKS, TASKS, Some(budget)),
        )
        .unwrap();
        session.wait_ready();
        crate::bench_app::settle(&session).unwrap();
        let engine = session.engine().unwrap();
        let rt = engine.runtime().unwrap().clone();
        let _codecs = engine.codecs();
        if stage == "base" {
            session.close();
            println!("{RESULT_MARK}{}", json!({ "stage": "base" }));
            return;
        }
        let db = session.library().db();
        let (items, recipe): (Vec<i64>, i64) = db
            .read(|c| {
                let mut stmt = c.prepare("SELECT id FROM items ORDER BY id")?;
                let items = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                let recipe = c.query_row("SELECT min(id) FROM edit_recipes", [], |r| r.get(0))?;
                Ok((items, recipe))
            })
            .unwrap();
        // 予算の一括の使用量の最大を見張る
        let stop = Arc::new(AtomicBool::new(false));
        let max_bulk = Arc::new(AtomicU64::new(0));
        let max_waiting = Arc::new(AtomicU64::new(0));
        let watcher = {
            let (stop, max_bulk, max_waiting, rt) = (
                stop.clone(),
                max_bulk.clone(),
                max_waiting.clone(),
                rt.clone(),
            );
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if let Ok(u) = rt.budget().usage() {
                        max_bulk.fetch_max(u.bulk, Ordering::Relaxed);
                        max_waiting.fetch_max(u.waiting as u64, Ordering::Relaxed);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            })
        };
        let t = std::time::Instant::now();
        let job = match mode.as_str() {
            "merge" => start_merge(
                session.jobs(),
                &MergeRequest {
                    items: items.clone(),
                    name: DEFAULT_SHEET_NAME.into(),
                    sheet: SheetParams::default(),
                },
            )
            .unwrap(),
            m => start_batch(
                db,
                session.jobs(),
                engine,
                &BatchRequest {
                    source: RecipeSource::Recipe(recipe),
                    items: items.clone(),
                    mode: if m == "save-as" {
                        BatchMode::SaveAs {
                            name: DEFAULT_SAVE_AS_NAME.into(),
                        }
                    } else {
                        BatchMode::Overwrite
                    },
                    include_drafts: false,
                },
            )
            .unwrap(),
        };
        let record = loop {
            let r = session.jobs().get(job).unwrap();
            if r.state.is_terminal() {
                break r;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let seconds = t.elapsed().as_secs_f64();
        stop.store(true, Ordering::Relaxed);
        watcher.join().unwrap();
        let codes: Vec<String> = db
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT DISTINCT coalesce(code, '') FROM batch_items WHERE job_id = ?1 AND state = 'failed'",
                )?;
                let rows = stmt.query_map([job], |r| r.get(0))?;
                Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .unwrap();
        let result: serde_json::Value = record
            .result_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or(serde_json::Value::Null);
        session.close();
        println!(
            "{RESULT_MARK}{}",
            json!({
                "stage": "run",
                "mode": mode,
                "budget": budget,
                "items": items.len(),
                "state": record.state.as_str(),
                "result": result,
                "failed_codes": codes,
                "max_bulk_bytes": max_bulk.load(Ordering::Relaxed),
                "max_waiting": max_waiting.load(Ordering::Relaxed),
                "seconds": seconds,
            })
        );
    }

    /// 一括のケースで見込む結果。
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Expect {
        /// 全部当てる（小さな予算でも待って当てる）。通しのメモリを予算 × 1.25 ＋ 4 MiB と比べる。
        AllSaved,
        /// 予算に入るものは当て、入らないものは落ちずに TooLarge で失敗する（予算に依らない一括の固定の分（DB・行・
        /// スレッド）があるので、通しのメモリは予算と比べない）。
        SomeTooLarge,
        /// 全部が落ちずに TooLarge で失敗する。
        AllTooLarge,
    }

    /// 一括のケース：向き・予算・見込む結果と、予算が足りずに待つはずか。予算で数えた使用量が予算を超えないのは予算の
    /// 仕組みが守る不変条件なので、それに加えて、一括が予算を通って確保したこと（当てるケース）と待ったことを確かめる。
    struct BatchCase {
        mode: &'static str,
        budget: u64,
        expect: Expect,
        waits: bool,
    }

    /// M14 段 8（NFR-17。利用者の決定 3）：ドット絵の PNG 1,000 件（bench batch・NFR-14 と同じ絵）をアプリの取り込みのジョブで
    /// 入れ、レシピ「トリム・4 倍」を足したライブラリを作り、ケースごとに写して子プロセスで一括を回す（`batch_child`）。
    /// 子が見た予算の一括の使用量が予算を超えない。小さな予算でも待って全部当て（上書き・別名 128 MiB。N → 1 の 1 枚の
    /// シート（1,000 コマ・8192² ほど）はアプリの予算の上限 4 GiB）、ピークから基準を引いた量が予算 × 1.25 ＋ 4 MiB 以下。
    /// 入らない予算では落ちずに TooLarge で失敗する（上書き 1 MiB は小さな絵だけ当て、N → 1 64 MiB は全部失敗）。重い（1,000 件を書いて取り込む）ので、ふだんは回さない：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::batch_1000 -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn batch_1000_stays_within_the_budget() {
        use crate::bench_app::batch::{RECIPE_NAME, insert_recipe, write_inputs};
        use crate::bench_edit::audio;

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let t = std::time::Instant::now();
        write_inputs(&src, BATCH_ITEMS).unwrap();
        let template = dir.path().join("template.kuralib");
        {
            let session = kura_core::library::LibrarySession::create(
                &template,
                audio::quiet(),
                audio::services(TASKS, TASKS, None),
            )
            .unwrap();
            session.wait_ready();
            let items = crate::bench_app::import_all(&session, &src).unwrap();
            assert_eq!(items.len(), BATCH_ITEMS);
            let graph = kura_engine::testing::bench::cases::bulk_doc().unwrap();
            insert_recipe(&session, RECIPE_NAME, &graph).unwrap();
            crate::bench_app::settle(&session).unwrap();
            session.close();
        }
        eprintln!(
            "batch: {BATCH_ITEMS} 件を書いて取り込んだ（{:.1} 秒）",
            t.elapsed().as_secs_f64()
        );
        let cases = [
            BatchCase {
                mode: "overwrite",
                budget: 128 * MIB,
                expect: Expect::AllSaved,
                waits: true,
            },
            BatchCase {
                mode: "save-as",
                budget: 128 * MIB,
                expect: Expect::AllSaved,
                waits: true,
            },
            BatchCase {
                mode: "merge",
                budget: 4096 * MIB,
                expect: Expect::AllSaved,
                waits: false,
            },
            BatchCase {
                mode: "overwrite",
                budget: MIB,
                expect: Expect::SomeTooLarge,
                waits: false,
            },
            BatchCase {
                mode: "merge",
                budget: 64 * MIB,
                expect: Expect::AllTooLarge,
                waits: false,
            },
        ];
        let failed = run_batch_cases("batch", dir.path(), &template, &cases);
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// M18 段 6（NFR-17 の一括のメモリ。利用者の決定 Q3）：10 秒・48 kHz ステレオの WAV 1,000 件（bench batch --audio と同じ
    /// 音）をアプリの取り込みのジョブで入れ、レシピ「コンプ → リミッター」を足したライブラリを作り、上書きと別名の一括を
    /// 子プロセスで回す（`batch_child`）。子が見た予算の一括の使用量が予算を超えず、128 MiB でも全部当て、ピークから基準を
    /// 引いた量が予算 × 1.25 ＋ 4 MiB 以下。重いので、ふだんは回さない：
    /// `cargo test --release -p kura-devtools mem_smoke::tests::batch_audio_1000 -- --ignored --nocapture`。
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn batch_audio_1000_stays_within_the_budget() {
        use crate::bench_app::batch::{
            AUDIO_RECIPE_NAME, AUDIO_SECS, dyn_recipe_doc, insert_recipe, write_audio_inputs,
        };
        use crate::bench_edit::audio;

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let t = std::time::Instant::now();
        write_audio_inputs(&src, BATCH_ITEMS, AUDIO_SECS).unwrap();
        let template = dir.path().join("template.kuralib");
        {
            let session = kura_core::library::LibrarySession::create(
                &template,
                audio::quiet(),
                audio::services(TASKS, TASKS, None),
            )
            .unwrap();
            session.wait_ready();
            let items = crate::bench_app::import_all(&session, &src).unwrap();
            assert_eq!(items.len(), BATCH_ITEMS);
            insert_recipe(&session, AUDIO_RECIPE_NAME, &dyn_recipe_doc().unwrap()).unwrap();
            crate::bench_app::settle(&session).unwrap();
            session.close();
        }
        eprintln!(
            "batch-audio: {BATCH_ITEMS} 件を書いて取り込んだ（{:.1} 秒）",
            t.elapsed().as_secs_f64()
        );
        let cases = [
            BatchCase {
                mode: "overwrite",
                budget: 128 * MIB,
                expect: Expect::AllSaved,
                waits: false,
            },
            BatchCase {
                mode: "save-as",
                budget: 128 * MIB,
                expect: Expect::AllSaved,
                waits: false,
            },
        ];
        let failed = run_batch_cases("batch-audio", dir.path(), &template, &cases);
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// ケースごとに `template` を `dir` へ写して子プロセスで一括を回し（`batch_child`）、外れたものを返す。`/usr/bin/time -l` が
    /// 使えなければ、そこで止めてそれまでの外れを返す。`tag` は記録の行の頭。
    fn run_batch_cases(tag: &str, dir: &Path, template: &Path, cases: &[BatchCase]) -> Vec<String> {
        let exe = std::env::current_exe().unwrap();
        let mut failed = Vec::new();
        for (k, case) in cases.iter().enumerate() {
            // ケースごとにライブラリを写す（APFS のクローン）
            let lib = dir.join(format!("case{k}.kuralib"));
            let ok = Command::new("cp")
                .arg("-cR")
                .arg(template)
                .arg(&lib)
                .status()
                .unwrap()
                .success();
            assert!(ok, "ライブラリを写せません");
            let run = |stage: &str| -> Option<(u64, serde_json::Value)> {
                let out = time_l()
                    .arg(&exe)
                    .args([
                        "--exact",
                        "mem_smoke::tests::batch_child",
                        "--ignored",
                        "--nocapture",
                        "--test-threads=1",
                        "-q",
                    ])
                    .env(CASE_ENV, format!("{BATCH_CASE}:{stage}"))
                    .env(FILE_ENV, &lib)
                    .env(MODE_ENV, case.mode)
                    .env(BUDGET_ENV, case.budget.to_string())
                    .output()
                    .ok()?;
                let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
                let footprint = stderr
                    .lines()
                    .find(|l| l.contains("peak memory footprint"))
                    .and_then(|l| l.split_whitespace().next())
                    .and_then(|n| n.parse().ok())?;
                assert!(out.status.success(), "{} {stage}: {stderr}", case.mode);
                let stdout = String::from_utf8_lossy(&out.stdout);
                let got = stdout
                    .lines()
                    .find_map(|l| l.strip_prefix(RESULT_MARK))
                    .and_then(|l| serde_json::from_str(l).ok())
                    .unwrap_or_else(|| panic!("{stage}: 結果がありません: {stdout} {stderr}"));
                Some((footprint, got))
            };
            let (Some((base, _)), Some((peak, got))) = (run("base"), run("run")) else {
                eprintln!("/usr/bin/time -l が使えないので、一括のメモリの煙のテストを見送ります");
                return failed;
            };
            let used = peak.saturating_sub(base);
            let max_bulk = got["max_bulk_bytes"].as_u64().unwrap_or(0);
            let counts = &got["result"]["counts"];
            let n = |k: &str| counts[k].as_u64().unwrap_or(0);
            // 当てた行：N → 1 は 1 本の単位で、行は saved（作った）か existing（同じ中身のシートがあった）。1 件ずつの一括は
            // saved だけ（写したライブラリは毎回まっさらなので、existing は出ないはず）
            let saved = if case.mode == "merge" {
                n("saved") + n("existing")
            } else {
                n("saved")
            };
            let max_waiting = got["max_waiting"].as_u64().unwrap_or(0);
            let label = format!("{}（予算 {:.0} MiB）", case.mode, mib(case.budget));
            eprintln!(
                "{tag} {label}: 通し {:.1} MiB（予算 × 1.25 ＋ 4 MiB を {:+.1} MiB）・予算の一括の使用量の最大 {:.1} MiB・\
                 待った要求の最大 {max_waiting}・基準 {:.1} MiB・{} {}・当てた {saved}・失敗 {}（{}）・{:.2} 秒",
                mib(used),
                (used as f64 - bound(case.budget) as f64) / MIB as f64,
                mib(max_bulk),
                mib(base),
                got["state"],
                got["items"],
                n("failed"),
                got["failed_codes"],
                got["seconds"].as_f64().unwrap_or(0.0),
            );
            if case.expect != Expect::SomeTooLarge && used > bound(case.budget) {
                failed.push(format!(
                    "{label}: 通し {:.1} MiB が予算 × 1.25 ＋ 4 MiB を超える",
                    mib(used)
                ));
            }
            if max_bulk > case.budget {
                failed.push(format!(
                    "{label}: 予算の一括の使用量 {:.1} MiB が予算を超える",
                    mib(max_bulk)
                ));
            }
            if case.expect == Expect::AllSaved && max_bulk == 0 {
                failed.push(format!("{label}: 一括が予算を通って確保していない"));
            }
            if case.waits && max_waiting == 0 {
                failed.push(format!("{label}: 予算が足りずに待った一括の要求を見ない"));
            }
            if got["state"] != "done" {
                failed.push(format!("{label}: 一括が終わらない（{}）", got["state"]));
            }
            let items = BATCH_ITEMS as u64;
            let codes = got["failed_codes"].as_array().cloned().unwrap_or_default();
            let too_large_only = codes == vec![json!("TooLarge")];
            match case.expect {
                Expect::AllSaved if saved != items => {
                    failed.push(format!("{label}: 当てた行が {saved} / {items}"));
                }
                Expect::SomeTooLarge
                    if saved + n("failed") != items
                        || saved == 0
                        || n("failed") == 0
                        || !too_large_only =>
                {
                    failed.push(format!(
                        "{label}: 入るものを当て、ほかが TooLarge で失敗しない（当てた {saved}・失敗 {}・{codes:?}）",
                        n("failed")
                    ));
                }
                Expect::AllTooLarge if n("failed") != items || !too_large_only => {
                    failed.push(format!(
                        "{label}: 落ちずに TooLarge で失敗しない（失敗 {}・{codes:?}）",
                        n("failed")
                    ));
                }
                _ => {}
            }
            let _ = std::fs::remove_dir_all(&lib);
        }
        failed
    }

    /// M22 段 4 用：背景＋`pairs` 組の（疎画素レイヤー［非通常合成モード含む］＋マスク付き調整レイヤー［E1 焼き込み］）
    /// ＝合計 `1 + 2 * pairs` 層のスキーマ 5 レイヤー文書を組み立てる。
    fn psd_multilayer_graph(w: u32, h: u32, pairs: usize) -> Graph {
        use kura_engine::doc::{LayerRole, Node, NodeId, NodeMeta, PortRef};
        use kura_engine::geom::IPoint;
        use kura_engine::paint::{
            Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool,
        };

        let mut g = Graph::new_single();
        let push_node = |g: &mut Graph,
                         op: &str,
                         v: u16,
                         params: serde_json::Value,
                         inputs: Vec<PortRef>,
                         seed: u64,
                         meta: Option<NodeMeta>|
         -> NodeId {
            let id = NodeId(g.next_id);
            g.next_id += 1;
            g.nodes.push(Node {
                id,
                op: op.to_string(),
                v,
                enabled: true,
                params,
                inputs,
                seed,
                meta,
            });
            id
        };

        let stroke = |pts: &[(i64, i64)], size: u8, rgba: [u8; 4]| PaintAction::Stroke {
            tool: Tool::Pen,
            color: Some(PaintColor::Rgba(rgba)),
            blend: Blend::Replace,
            brush: Brush {
                shape: BrushShape::Square,
                size,
            },
            pixel_perfect: false,
            frame: 0,
            points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
        };

        let modes = ["normal", "multiply", "screen", "overlay", "softLight"];
        let mut spine = PortRef::Input { id: InputId(0) };

        for i in 0..pairs {
            let seed_base = (i as u64 + 1) * 200;
            // 1. 疎な画素レイヤー（全面 Tile::Zero → 一部筆跡）
            let blk = push_node(
                &mut g,
                "image.blank",
                1,
                json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
                vec![],
                seed_base + 1,
                None,
            );
            let y0 = ((i as i64 * 7 + 1) * i64::from(h) / ((pairs as i64) * 8 + 2))
                .clamp(16, i64::from(h).saturating_sub(64));
            let x1 = (i64::from(w) * 3 / 4).max(32);
            let painted = push_node(
                &mut g,
                "paint.actions",
                1,
                json!({ "actions": [
                    stroke(&[(32, y0), (x1, y0 + 24)], 24, [235, 90, 50, 230]),
                    stroke(&[(x1 / 2, y0), (x1 / 2 + 240, y0 + 360)], 24, [60, 170, 235, 220]),
                ] }),
                vec![PortRef::Node { id: blk }],
                seed_base + 2,
                None,
            );
            let mode = modes[i % modes.len()];
            let px_blend = push_node(
                &mut g,
                "layer.blend",
                2,
                json!({ "mode": mode, "opacity": 0.85, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
                vec![spine, PortRef::Node { id: painted }],
                seed_base + 3,
                Some(NodeMeta {
                    name: Some(format!("画素レイヤー {}", i + 1)),
                    locked: false,
                    role: Some(LayerRole::Pixel),
                }),
            );
            spine = PortRef::Node { id: px_blend };

            // 2. マスク付き調整レイヤー（E1 焼き込み対象）
            let adj = match i % 4 {
                0 => push_node(
                    &mut g,
                    "adjust.exposure",
                    1,
                    json!({ "ev": 0.2 }),
                    vec![spine],
                    seed_base + 10,
                    None,
                ),
                1 => push_node(
                    &mut g,
                    "adjust.tone",
                    1,
                    json!({ "contrast": 10.0, "highlights": -10.0, "shadows": 12.0 }),
                    vec![spine],
                    seed_base + 10,
                    None,
                ),
                2 => push_node(
                    &mut g,
                    "adjust.hsl",
                    1,
                    json!({ "mode": "adjust", "saturation": 8.0 }),
                    vec![spine],
                    seed_base + 10,
                    None,
                ),
                _ => push_node(
                    &mut g,
                    "adjust.vibrance",
                    1,
                    json!({ "vibrance": 12.0 }),
                    vec![spine],
                    seed_base + 10,
                    None,
                ),
            };
            let mut adj_ins = vec![spine, PortRef::Node { id: adj }];
            if i % 2 == 1 {
                let shape_mask = push_node(
                    &mut g,
                    "mask.shape",
                    1,
                    json!({
                        "kind": "rect",
                        "rect": {
                            "x": i64::from(w / 6) * 256,
                            "y": i64::from(h / 6) * 256,
                            "w": i64::from(w / 2) * 256,
                            "h": i64::from(h / 2) * 256
                        },
                        "antialias": true,
                        "format": "gray8"
                    }),
                    vec![spine],
                    seed_base + 11,
                    None,
                );
                adj_ins.push(PortRef::Node { id: shape_mask });
            }
            let adj_blend = push_node(
                &mut g,
                "layer.blend",
                2,
                json!({ "mode": "normal", "opacity": 0.75, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
                adj_ins,
                seed_base + 12,
                Some(NodeMeta {
                    name: Some(format!("調整レイヤー {}", i + 1)),
                    locked: false,
                    role: Some(LayerRole::Adjustment),
                }),
            );
            spine = PortRef::Node { id: adj_blend };
        }
        g.outputs[0].from = spine;
        g
    }

    /// M22 段 4（E75・NFR-17）：小寸多レイヤー文書の `psd-kura-enc/1` 書き出し（通常予算成功＋狭予算安全拒否）常時スモーク。
    #[test]
    fn psd_export_small_smoke() {
        use kura_core::edit::export_psd::export_graph_to_psd_file;
        use kura_core::edit::{EngineRuntime, RuntimeConfig};
        use kura_engine::budget::Class;
        use kura_engine::codec::psd;

        let dir = tempfile::tempdir().unwrap();
        let val = InputGen::Photo {
            w: 512,
            h: 384,
            seed: 41,
        }
        .generate()
        .unwrap();
        let shape = val.shape();
        let graph = psd_multilayer_graph(512, 384, 3);
        let inputs = BTreeMap::from([(
            InputId(0),
            InputValue {
                value: val,
                source: Digest([41u8; 32]),
            },
        )]);
        let shapes = BTreeMap::from([(InputId(0), shape)]);

        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(128 * MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let out_psd = dir.path().join("small_7layers.psd");
        let res = export_graph_to_psd_file(
            &rt,
            &graph,
            OutputId(0),
            &inputs,
            &shapes,
            &out_psd,
            Class::Bulk,
            0,
            &NoMonitor,
        )
        .unwrap();
        assert_eq!((res.width, res.height, res.depth), (512, 384, 8));
        assert_eq!(res.layer_count, 7, "背景＋3組(画素+調整)=7層");
        let doc = psd::inspect_layers_path(&out_psd, &kura_engine::Limits::default())
            .unwrap()
            .expect("PSD として再読込できる");
        assert_eq!(doc.nodes.len(), 7);

        // 狭予算（1 MiB）ではパニックせず Limit で安全拒否し、一時ファイルも残さない
        let tight = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let tight_dir = dir.path().join("tight");
        std::fs::create_dir_all(&tight_dir).unwrap();
        let err = export_graph_to_psd_file(
            &tight,
            &graph,
            OutputId(0),
            &inputs,
            &shapes,
            &tight_dir.join("fail.psd"),
            Class::Bulk,
            0,
            &NoMonitor,
        )
        .unwrap_err();
        assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
        assert_eq!(std::fs::read_dir(&tight_dir).unwrap().count(), 0);
    }

    /// M22 段 4：24MP 多レイヤー PSD 書き出し用子プロセス（`psd_export_24mp_multilayer_stays_within_budget` が起動）。
    #[test]
    #[ignore = "psd_export_24mp_multilayer_stays_within_budget が子プロセスとして起こす"]
    fn psd_export_child() {
        use kura_core::edit::export_psd::export_graph_to_psd_file;
        use kura_core::edit::{EngineRuntime, RuntimeConfig};
        use kura_engine::budget::Class;
        use kura_engine::codec::psd;

        let (Some(stage), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
        else {
            return;
        };
        let budget_bytes: u64 = std::env::var(BUDGET_ENV)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4096 * MIB);
        if stage == "base" {
            return;
        }
        let path = Path::new(&file);
        let out_dir = path.parent().unwrap();
        let codecs = CodecSet::pinned();
        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(budget_bytes),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let limits = rt.bulk(|e| e.limits().clone());
        let (val, _) = codecs
            .decode_path(path, "jpeg", &DecodeOptions::default(), &limits, &NoMonitor)
            .unwrap();
        let shape = val.shape();
        let graph = psd_multilayer_graph(6000, 4000, 5);
        let inputs = BTreeMap::from([(
            InputId(0),
            InputValue {
                value: val,
                source: Digest([42u8; 32]),
            },
        )]);
        let shapes = BTreeMap::from([(InputId(0), shape)]);
        let t0 = std::time::Instant::now();
        let out_psd = out_dir.join(format!("out_{stage}.psd"));
        let res = export_graph_to_psd_file(
            &rt,
            &graph,
            OutputId(0),
            &inputs,
            &shapes,
            &out_psd,
            Class::Bulk,
            0,
            &NoMonitor,
        );
        let secs = t0.elapsed().as_secs_f64();
        match stage.as_str() {
            "run" => {
                let r = res.expect("4 GiB 予算内で 24MP 11 層 PSD を書き出せる");
                let doc = psd::inspect_layers_path(&out_psd, &limits)
                    .unwrap()
                    .expect("書き出した 24MP PSD を再解析できる");
                assert_eq!((doc.width, doc.height, doc.nodes.len()), (6000, 4000, 11));
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "size_bytes": r.size_bytes,
                        "layer_count": r.layer_count,
                        "seconds": secs,
                    })
                );
            }
            "tight" => {
                let err = res.unwrap_err();
                assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                assert!(!out_psd.exists());
                println!(
                    "{RESULT_MARK}{}",
                    json!({ "rejected": "Limit", "seconds": secs })
                );
            }
            other => panic!("unknown stage: {other}"),
        }
    }

    /// M22 段 4（E75・NFR-17）：24MP（6000×4000）11 層（背景 1＋疎画素 5＋調整 5）の
    /// `psd-kura-enc/1` 書き出し実測（4 GiB 予算内完了＋128 MiB 狭予算での安全拒否）。
    /// `cargo test --release -p kura-devtools mem_smoke::tests::psd_export_24mp_multilayer_stays_within_budget -- --ignored --nocapture`
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn psd_export_24mp_multilayer_stays_within_budget() {
        let dir = tempfile::tempdir().unwrap();
        let photo = InputGen::Photo {
            w: 6000,
            h: 4000,
            seed: 42,
        }
        .generate()
        .unwrap();
        let (jpeg, _) = CodecSet::pinned()
            .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
            .unwrap();
        let src_path = dir.path().join("photo_24mp.jpg");
        std::fs::write(&src_path, &jpeg).unwrap();
        drop(photo);
        drop(jpeg);

        let exe = std::env::current_exe().unwrap();
        let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
            let out = time_l()
                .arg(&exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::psd_export_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, stage)
                .env(FILE_ENV, &src_path)
                .env(BUDGET_ENV, budget.to_string())
                .output()
                .ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let footprint = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(out.status.success(), "{stage}: {stderr}");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let got = stdout
                .lines()
                .find_map(|l| l.strip_prefix(RESULT_MARK))
                .and_then(|l| serde_json::from_str(l).ok())
                .unwrap_or_else(|| json!({}));
            Some((footprint, got))
        };

        let Some((base, _)) = run("base", 4096 * MIB) else {
            eprintln!("/usr/bin/time -l が使えないため 24MP PSD 書き出し実測を見送ります");
            return;
        };
        let (peak, got) = run("run", 4096 * MIB).unwrap();
        let used = peak.saturating_sub(base);
        eprintln!(
            "24MP 11 層 PSD 書き出し（予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・出力 {:.1} MiB・{} 層・{:.2} 秒",
            mib(used),
            mib(base),
            mib(got["size_bytes"].as_u64().unwrap_or(0)),
            got["layer_count"].as_u64().unwrap_or(0),
            got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert!(
            used <= 4096 * MIB,
            "24MP 11 層 PSD 書き出しピーク {:.1} MiB が 4 GiB 予算を超過",
            mib(used)
        );

        let (tight_peak, tight_got) = run("tight", 128 * MIB).unwrap();
        let tight_used = tight_peak.saturating_sub(base);
        eprintln!(
            "24MP 11 層 PSD 狭予算（128 MiB）: 結果 {}・ピーク {:.1} MiB・{:.2} 秒",
            tight_got["rejected"],
            mib(tight_used),
            tight_got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert_eq!(tight_got["rejected"], "Limit");
    }

    /// M22 段 7 共通：PSD を `unfold_initial_layers` で展開し、1 パス `shapes_path_batch` → `EstimateSpec`
    /// （同一ファイル `input_file_group` 重複排除）→ `admit_bulk` → 1 パス `decode_path_batch` → `render` を通す。
    fn run_psd_unfold_and_render(
        rt: &kura_core::edit::EngineRuntime,
        codecs: &CodecSet,
        psd_path: &Path,
    ) -> Result<(kura_engine::render::Rendered, u64, u64, u64, usize, u64), kura_engine::EngineError>
    {
        use kura_core::edit::editor::layers::unfold_initial_layers;
        use kura_engine::render::estimate::{EstimateSpec, Source};

        let limits = rt.bulk(|e| e.limits().clone());
        let unfolded = unfold_initial_layers(psd_path, "psd", &limits)
            .map_err(|e| kura_engine::EngineError::Internal(format!("PSD 展開に失敗: {e}")))?
            .ok_or_else(|| {
                kura_engine::EngineError::Internal("レイヤー展開対象ではありません".into())
            })?;
        let graph = unfolded.graph;
        let opts: Vec<DecodeOptions> = graph.inputs.iter().map(|s| s.decode.clone()).collect();
        let (shapes_vec, dec_id) =
            codecs.shapes_path_batch(psd_path, "psd", &opts, &limits, &NoMonitor)?;
        assert_eq!(dec_id, "psd-kura-dec/1");
        let shapes: BTreeMap<InputId, kura_engine::Shape> = graph
            .inputs
            .iter()
            .zip(shapes_vec)
            .map(|(slot, shape)| (slot.id, shape))
            .collect();
        let plan = rt.bulk(|e| e.compile(&graph, &shapes))?;
        let file_len = std::fs::metadata(psd_path).map_or(0, |m| m.len());

        // 同一ファイル file_groups 重複排除あり／なしの見積もりを両方計算して重複排除効果を検証する
        let mut spec_dedup = EstimateSpec::new(TASKS as u64);
        let mut spec_nodedup = EstimateSpec::new(TASKS as u64);
        for slot in &graph.inputs {
            let src = Source::Decode {
                codecs,
                format: "psd",
            };
            spec_dedup = spec_dedup
                .input(slot.id, src)
                .input_len(slot.id, file_len)
                .input_file_group(slot.id, 0);
            // 重複排除なし（各スロット別ファイル扱い）との比較用
            spec_nodedup = spec_nodedup
                .input(slot.id, src)
                .input_len(slot.id, file_len)
                .input_file_group(slot.id, u64::from(slot.id.0));
        }
        let est_nodedup = rt.bulk(|e| e.estimate(&plan, &spec_nodedup, None))?;
        let admission = rt.admit_bulk(&plan, spec_dedup, &NoMonitor)?;
        let est_dedup = admission.estimate;
        let decoded = codecs.decode_path_batch(psd_path, "psd", &opts, &limits, &NoMonitor)?;
        let src_digest = Digest(*blake3::hash(psd_path.as_os_str().as_encoded_bytes()).as_bytes());
        let inputs: BTreeMap<InputId, InputValue> = graph
            .inputs
            .iter()
            .zip(decoded)
            .map(|(slot, (value, _))| {
                (
                    slot.id,
                    InputValue {
                        value,
                        source: src_digest,
                    },
                )
            })
            .collect();
        let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor))?;
        drop(admission.lease);
        Ok((
            rendered,
            est_dedup.peak,
            est_dedup.decode,
            est_nodedup.decode,
            graph.inputs.len(),
            file_len,
        ))
    }

    /// M22 段 7（E74・NFR-17）：小寸多レイヤー PSD の展開・1 パス `shapes_batch`/`decode_batch`・
    /// `EstimateSpec` `file_groups` 重複排除・描画一致・狭予算 `Limit` 安全拒否の常時スモーク。
    #[test]
    fn psd_read_small_smoke() {
        use kura_core::edit::export_psd::export_graph_to_psd_file;
        use kura_core::edit::{EngineRuntime, RuntimeConfig};
        use kura_engine::budget::Class;

        let dir = tempfile::tempdir().unwrap();
        let val = InputGen::Photo {
            w: 512,
            h: 384,
            seed: 43,
        }
        .generate()
        .unwrap();
        let shape = val.shape();
        let graph = psd_multilayer_graph(512, 384, 3);
        let inputs = BTreeMap::from([(
            InputId(0),
            InputValue {
                value: val,
                source: Digest([43u8; 32]),
            },
        )]);
        let shapes = BTreeMap::from([(InputId(0), shape)]);
        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(256 * MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let orig_plan = rt.bulk(|e| e.compile(&graph, &shapes)).unwrap();
        let orig_out = rt
            .bulk(|e| e.render(&orig_plan, &inputs, &NoMonitor))
            .unwrap();

        let psd_path = dir.path().join("small_read_7layers.psd");
        export_graph_to_psd_file(
            &rt,
            &graph,
            OutputId(0),
            &inputs,
            &shapes,
            &psd_path,
            Class::Bulk,
            0,
            &NoMonitor,
        )
        .unwrap();

        let codecs = CodecSet::pinned();
        let (rendered, est_peak, est_dec, est_nodedup_dec, slots, file_len) =
            run_psd_unfold_and_render(&rt, &codecs, &psd_path).unwrap();
        assert!(slots >= 7, "少なくとも 7 スロットあるはず: {slots}");
        assert!(file_len > 0);
        assert!(
            est_dec < est_nodedup_dec,
            "file_groups 重複排除が効いていません: dedup={est_dec} vs nodedup={est_nodedup_dec}"
        );
        assert!(est_peak > 0);
        let (Value::Image(orig_img), Value::Image(back_img)) =
            (&orig_out.outputs[0].value, &rendered.outputs[0].value)
        else {
            panic!("出力が画像ではありません");
        };
        assert_eq!(
            (orig_img.px.width(), orig_img.px.height()),
            (back_img.px.width(), back_img.px.height())
        );
        // 展開 PSD は canvas_blank(Rgba8) 起点のため全画素 RGB と alpha==255 の 1 ビット完全一致を照合する
        let orig_rows = orig_img.px.to_rows().unwrap();
        let back_rows = back_img.px.to_rows().unwrap();
        let obpp = orig_img.px.format().bytes_per_pixel();
        let bbpp = back_img.px.format().bytes_per_pixel();
        for p in 0..(orig_img.px.width() as usize * orig_img.px.height() as usize) {
            let o = &orig_rows[p * obpp..(p + 1) * obpp];
            let b = &back_rows[p * bbpp..(p + 1) * bbpp];
            assert_eq!(
                &b[..3],
                &o[..3],
                "画素 {p} の RGB が元グラフと一致しません（orig={o:?}, back={b:?}）"
            );
            if bbpp == 4 {
                assert_eq!(b[3], 255, "画素 {p} のアルファが 255 ではありません");
            }
        }

        // 狭予算（1 MiB）でパニックせず EngineError::Limit 安全拒否
        let tight = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let err = run_psd_unfold_and_render(&tight, &codecs, &psd_path).unwrap_err();
        assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
    }

    /// M22 段 7：24MP 多レイヤー PSD 展開読み込み＋描画用子プロセス（`psd_read_24mp_multilayer_stays_within_budget` が起動）。
    #[test]
    #[ignore = "psd_read_24mp_multilayer_stays_within_budget が子プロセスとして起こす"]
    fn psd_read_child() {
        use kura_core::edit::{EngineRuntime, RuntimeConfig};

        let (Some(stage), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
        else {
            return;
        };
        let budget_bytes: u64 = std::env::var(BUDGET_ENV)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4096 * MIB);
        if stage == "base" {
            return;
        }
        let psd_path = Path::new(&file);
        let codecs = CodecSet::pinned();
        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(budget_bytes),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let t0 = std::time::Instant::now();
        let res = run_psd_unfold_and_render(&rt, &codecs, psd_path);
        let secs = t0.elapsed().as_secs_f64();
        match stage.as_str() {
            "run" => {
                let (rendered, est_peak, est_dec, est_nodedup_dec, slots, file_len) =
                    res.expect("4 GiB 予算内で 24MP 11 層 PSD を展開・1 パス読込・描画できる");
                let out_shape = rendered.outputs[0].value.shape();
                assert_eq!(
                    out_shape,
                    kura_engine::Shape::Image {
                        w: kura_engine::shape::Dim::Exact(6000),
                        h: kura_engine::shape::Dim::Exact(4000),
                        fmt: PixelFormat::Rgba8,
                    }
                );
                assert!(
                    est_dec < est_nodedup_dec,
                    "24MP PSD の file_groups 重複排除が効いていません"
                );
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "est_peak": est_peak,
                        "est_decode": est_dec,
                        "est_nodedup_decode": est_nodedup_dec,
                        "slots": slots,
                        "file_len": file_len,
                        "seconds": secs,
                    })
                );
            }
            "tight" => {
                let err = res.unwrap_err();
                assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                println!(
                    "{RESULT_MARK}{}",
                    json!({ "rejected": "Limit", "seconds": secs })
                );
            }
            other => panic!("unknown stage: {other}"),
        }
    }

    /// M22 段 7（E74・NFR-17）：24MP（6000×4000）11 層 PSD のレイヤー展開読み込み＋1 パス
    /// `shapes_batch`/`decode_batch`＋`EstimateSpec` `file_groups` 重複排除＋全層描画通し実測
    /// （4 GiB 予算内・見積もり内完了＋128 MiB 狭予算での `Limit` 安全拒否）。
    /// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::psd_read_24mp_multilayer_stays_within_budget -- --ignored --nocapture`
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn psd_read_24mp_multilayer_stays_within_budget() {
        use kura_core::edit::export_psd::export_graph_to_psd_file;
        use kura_core::edit::{EngineRuntime, RuntimeConfig};
        use kura_engine::budget::Class;

        let dir = tempfile::tempdir().unwrap();
        let photo = InputGen::Photo {
            w: 6000,
            h: 4000,
            seed: 42,
        }
        .generate()
        .unwrap();
        let shape = photo.shape();
        let graph = psd_multilayer_graph(6000, 4000, 5);
        let inputs = BTreeMap::from([(
            InputId(0),
            InputValue {
                value: photo,
                source: Digest([42u8; 32]),
            },
        )]);
        let shapes = BTreeMap::from([(InputId(0), shape)]);
        let prep_rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(4096 * MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let psd_path = dir.path().join("photo_24mp_11layers.psd");
        export_graph_to_psd_file(
            &prep_rt,
            &graph,
            OutputId(0),
            &inputs,
            &shapes,
            &psd_path,
            Class::Bulk,
            0,
            &NoMonitor,
        )
        .unwrap();
        drop(inputs);
        drop(prep_rt);

        let exe = std::env::current_exe().unwrap();
        let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
            let out = time_l()
                .arg(&exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::psd_read_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, stage)
                .env(FILE_ENV, &psd_path)
                .env(BUDGET_ENV, budget.to_string())
                .output()
                .ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let footprint = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(out.status.success(), "{stage}: {stderr}");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let got = stdout
                .lines()
                .find_map(|l| l.strip_prefix(RESULT_MARK))
                .and_then(|l| serde_json::from_str(l).ok())
                .unwrap_or_else(|| json!({}));
            Some((footprint, got))
        };

        let Some((base, _)) = run("base", 4096 * MIB) else {
            eprintln!("/usr/bin/time -l が使えないため 24MP PSD 読み込み実測を見送ります");
            return;
        };
        let (peak, got) = run("run", 4096 * MIB).unwrap();
        let used = peak.saturating_sub(base);
        let est_peak = got["est_peak"].as_u64().unwrap_or(0);
        let est_dec = got["est_decode"].as_u64().unwrap_or(0);
        let est_nodedup_dec = got["est_nodedup_decode"].as_u64().unwrap_or(0);
        let limit_peak = (est_peak as f64 * 1.25) as u64 + 4 * MIB;
        eprintln!(
            "24MP 11 層 PSD 展開読込＋描画（予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB（読込 {:.1} MiB vs 非重複排除 {:.1} MiB）・入力 {:.1} MiB・{} スロット・{:.2} 秒",
            mib(used),
            mib(base),
            mib(est_peak),
            mib(est_dec),
            mib(est_nodedup_dec),
            mib(got["file_len"].as_u64().unwrap_or(0)),
            got["slots"].as_u64().unwrap_or(0),
            got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert!(
            used <= 4096 * MIB,
            "24MP 11 層 PSD 読込＋描画ピーク {:.1} MiB が 4 GiB 予算を超過",
            mib(used)
        );
        assert!(
            used <= limit_peak,
            "24MP 11 層 PSD 読込＋描画ピーク {:.1} MiB が見積×1.25+4 MiB ({:.1} MiB) を超過",
            mib(used),
            mib(limit_peak)
        );

        let (tight_peak, tight_got) = run("tight", 128 * MIB).unwrap();
        let tight_used = tight_peak.saturating_sub(base);
        eprintln!(
            "24MP 11 層 PSD 読込狭予算（128 MiB）: 結果 {}・ピーク {:.1} MiB・{:.2} 秒",
            tight_got["rejected"],
            mib(tight_used),
            tight_got["seconds"].as_f64().unwrap_or(0.0),
        );
        assert_eq!(tight_got["rejected"], "Limit");
    }

    /// M22 段 7：利用者の実アプリ（Pixelmator Pro / Photoshop）目視確認用サンプル PSD と比較用 PNG を
    /// git 管理外 `notes.local/m22-verify-sample/` へ出力し、`psd-kura-dec/1` 読み戻し再合成との 1 ビット一致を検証する。
    #[test]
    #[ignore = "利用者目視確認用サンプル PSD 出力（notes.local/m22-verify-sample/）"]
    fn generate_m22_verify_sample() {
        use std::sync::Arc;

        use kura_core::edit::export_psd::export_graph_to_psd_file;
        use kura_core::edit::{EngineRuntime, RuntimeConfig};
        use kura_engine::budget::Class;
        use kura_engine::codec::psd;
        use kura_engine::doc::{
            Expand, FormatChoice, Graph, InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta,
            OutputSpec, PortRef, RULES, SCHEMA, WorkingColorSpace,
        };
        use kura_engine::geom::IPoint;
        use kura_engine::imaging::color::{ColorSpace, standard_icc};
        use kura_engine::paint::{
            Blend, Brush, BrushShape, PaintAction, PaintColor, PointList, Tool,
        };
        use kura_engine::value::{Image, ImageMeta, Raster};

        let out_dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../notes.local/m22-verify-sample");
        std::fs::create_dir_all(&out_dir).unwrap();

        let (w, h) = (1200u32, 800u32);
        let p3_icc = standard_icc(ColorSpace::DisplayP3);

        // 1. 背景：夕焼け〜海グラデーション＋カラーバー（Display P3 1200×800 RGBA8）
        let mut bg_raw = vec![0u8; (w as usize) * (h as usize) * 4];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) as usize) * 4;
                let u = x as f64 / (w - 1) as f64;
                let v = y as f64 / (h - 1) as f64;
                let mut r = (240.0 * (1.0 - v) + 28.0 * v + 15.0 * u).clamp(0.0, 255.0) as u8;
                let mut g =
                    (115.0 * (1.0 - v) + 92.0 * v + 90.0 * u * (1.0 - v)).clamp(0.0, 255.0) as u8;
                let mut b =
                    (75.0 * (1.0 - v) + 185.0 * v + 45.0 * (1.0 - u)).clamp(0.0, 255.0) as u8;
                // 下部にカラー参照パッチ帯を配置
                if (710..770).contains(&y) && (40..1160).contains(&x) {
                    let band = ((x - 40) / 140) % 8;
                    let patch = match band {
                        0 => [235, 55, 55],
                        1 => [245, 165, 35],
                        2 => [245, 225, 50],
                        3 => [55, 195, 95],
                        4 => [45, 175, 225],
                        5 => [70, 95, 235],
                        6 => [180, 75, 220],
                        _ => [235, 235, 235],
                    };
                    r = patch[0];
                    g = patch[1];
                    b = patch[2];
                }
                bg_raw[off] = r;
                bg_raw[off + 1] = g;
                bg_raw[off + 2] = b;
                bg_raw[off + 3] = 255;
            }
        }
        let bg_val = Value::Image(Arc::new(Image {
            px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &bg_raw).unwrap(),
            meta: ImageMeta {
                icc: Some(Arc::clone(&p3_icc)),
                dpi: Some((144, 144)),
                ..ImageMeta::default()
            },
        }));

        // 2. 固定素材 1：320×220 グラフィックカード（透過外周付き）
        let (f1w, f1h) = (320u32, 220u32);
        let mut f1_raw = vec![0u8; (f1w as usize) * (f1h as usize) * 4];
        for y in 0..f1h {
            for x in 0..f1w {
                let off = ((y * f1w + x) as usize) * 4;
                let in_box = x >= 16 && x < f1w - 16 && y >= 16 && y < f1h - 16;
                if !in_box {
                    continue;
                }
                let stripe = ((x + y) / 20) % 2 == 0;
                f1_raw[off] = if stripe { 245 } else { 85 };
                f1_raw[off + 1] = if stripe { 195 } else { 220 };
                f1_raw[off + 2] = if stripe { 65 } else { 245 };
                f1_raw[off + 3] = 235;
            }
        }
        let fixed1_val = Value::Image(Arc::new(Image {
            px: Raster::from_rows(f1w, f1h, PixelFormat::Rgba8, None, &f1_raw).unwrap(),
            meta: ImageMeta {
                icc: Some(Arc::clone(&p3_icc)),
                ..ImageMeta::default()
            },
        }));

        // 3. 固定素材 2：280×280 円形メダリオン（クリッピング基底用）
        let (f2w, f2h) = (280u32, 280u32);
        let mut f2_raw = vec![0u8; (f2w as usize) * (f2h as usize) * 4];
        let (cx, cy, r_sq) = (140i64, 140i64, 125i64 * 125i64);
        for y in 0..f2h {
            for x in 0..f2w {
                let dx = i64::from(x) - cx;
                let dy = i64::from(y) - cy;
                if dx * dx + dy * dy <= r_sq {
                    let off = ((y * f2w + x) as usize) * 4;
                    f2_raw[off] = 230;
                    f2_raw[off + 1] = 238;
                    f2_raw[off + 2] = 248;
                    f2_raw[off + 3] = 255;
                }
            }
        }
        let fixed2_val = Value::Image(Arc::new(Image {
            px: Raster::from_rows(f2w, f2h, PixelFormat::Rgba8, None, &f2_raw).unwrap(),
            meta: ImageMeta {
                icc: Some(Arc::clone(&p3_icc)),
                ..ImageMeta::default()
            },
        }));

        let h0 = Digest(*blake3::hash(b"m22-sample-bg").as_bytes());
        let h1 = Digest(*blake3::hash(b"m22-sample-fixed1").as_bytes());
        let h2 = Digest(*blake3::hash(b"m22-sample-fixed2").as_bytes());

        let mut g = Graph {
            schema: SCHEMA,
            rules: RULES,
            inputs: vec![
                InputSlot {
                    id: InputId(0),
                    role: InputRole::Primary,
                    decode: DecodeOptions::default(),
                },
                InputSlot {
                    id: InputId(1),
                    role: InputRole::Fixed { hash: h1 },
                    decode: DecodeOptions::default(),
                },
                InputSlot {
                    id: InputId(2),
                    role: InputRole::Fixed { hash: h2 },
                    decode: DecodeOptions::default(),
                },
            ],
            nodes: Vec::new(),
            outputs: vec![OutputSpec {
                id: OutputId(0),
                from: PortRef::Input { id: InputId(0) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            }],
            next_id: 1,
            working_color_space: Some(WorkingColorSpace::DisplayP3),
        };

        let push = |g: &mut Graph,
                    op: &str,
                    v: u16,
                    params: serde_json::Value,
                    inputs: Vec<PortRef>,
                    seed: u64,
                    meta: Option<NodeMeta>|
         -> NodeId {
            let id = NodeId(g.next_id);
            g.next_id += 1;
            g.nodes.push(Node {
                id,
                op: op.into(),
                v,
                params,
                inputs,
                seed,
                enabled: true,
                meta,
            });
            id
        };
        let meta = |name: &str, role: LayerRole, locked: bool| {
            Some(NodeMeta {
                name: Some(name.into()),
                locked,
                role: Some(role),
            })
        };
        let stroke = |pts: &[(i64, i64)], size: u8, rgba: [u8; 4]| PaintAction::Stroke {
            tool: Tool::Pen,
            color: Some(PaintColor::Rgba(rgba)),
            brush: Brush {
                size,
                shape: BrushShape::Circle,
            },
            blend: Blend::Over,
            pixel_perfect: false,
            frame: 0,
            points: PointList(pts.iter().map(|&(x, y)| IPoint { x, y }).collect()),
        };

        let mut spine = PortRef::Input { id: InputId(0) };

        // 層 1：手描き画素レイヤー（乗算）
        let px_blk = push(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            10,
            None,
        );
        let px_paint = push(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": [
                stroke(&[(80, 520), (340, 440), (620, 560), (960, 470)], 44, [55, 90, 210, 220]),
                stroke(&[(140, 580), (480, 500), (880, 610)], 36, [215, 75, 120, 210]),
            ] }),
            vec![PortRef::Node { id: px_blk }],
            11,
            None,
        );
        let l_pixel = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "multiply", "opacity": 217.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            vec![spine, PortRef::Node { id: px_paint }],
            12,
            meta("手描きストローク（乗算）", LayerRole::Pixel, false),
        );
        spine = PortRef::Node { id: l_pixel };

        // 層 2：固定素材画像レイヤー（スクリーン＋楕円フェザー -2 マスク）
        let f1_m_shape = push(
            &mut g,
            "mask.shape",
            1,
            json!({
                "kind": "ellipse",
                "rect": { "x": 110 * 256, "y": 80 * 256, "w": 340 * 256, "h": 240 * 256 },
                "antialias": true,
                "format": "gray8"
            }),
            vec![spine],
            20,
            None,
        );
        let f1_m_ref = push(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 12.0, "invert": false }),
            vec![PortRef::Node { id: f1_m_shape }],
            21,
            None,
        );
        let l_fixed = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "screen", "opacity": 224.0 / 255.0, "offset": { "x": 120, "y": 90 }, "composite": "over" }),
            vec![
                spine,
                PortRef::Input { id: InputId(1) },
                PortRef::Node { id: f1_m_ref },
            ],
            22,
            meta("固定素材カード（スクリーン）", LayerRole::Image, false),
        );
        spine = PortRef::Node { id: l_fixed };

        // 層 3：案 E1 焼き込み済みマスク付き調整レイヤー（ソフトライト＋楕円フェザーマスク）
        let adj_tone = push(
            &mut g,
            "adjust.tone",
            1,
            json!({ "contrast": 24.0, "highlights": -18.0, "shadows": 22.0 }),
            vec![spine],
            30,
            None,
        );
        let adj_m_shape = push(
            &mut g,
            "mask.shape",
            1,
            json!({
                "kind": "ellipse",
                "rect": { "x": 260 * 256, "y": 140 * 256, "w": 680 * 256, "h": 460 * 256 },
                "antialias": true,
                "format": "gray8"
            }),
            vec![spine],
            31,
            None,
        );
        let adj_m_ref = push(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 18.0, "invert": false }),
            vec![PortRef::Node { id: adj_m_shape }],
            32,
            None,
        );
        let l_adj = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "softLight", "opacity": 204.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            vec![
                spine,
                PortRef::Node { id: adj_tone },
                PortRef::Node { id: adj_m_ref },
            ],
            33,
            meta(
                "トーン調整（ソフトライト・E1焼き込み）",
                LayerRole::Adjustment,
                false,
            ),
        );
        spine = PortRef::Node { id: l_adj };

        // 層 4：クリッピングマスク鎖（円形メダリオン基底＋オーバーレイ縞＋カラー塗り）
        let clip_b0 = push(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            40,
            None,
        );
        let clip_l0 = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "normal", "opacity": 1.0, "offset": { "x": 780, "y": 110 }, "composite": "over" }),
            vec![
                PortRef::Node { id: clip_b0 },
                PortRef::Input { id: InputId(2) },
            ],
            41,
            None,
        );
        let c1_blk = push(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            42,
            None,
        );
        let c1_paint = push(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": [
                stroke(&[(740, 120), (1080, 420)], 38, [255, 85, 45, 235]),
                stroke(&[(740, 240), (1080, 100)], 34, [45, 195, 255, 230]),
            ] }),
            vec![PortRef::Node { id: c1_blk }],
            43,
            None,
        );
        let clip_c1 = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "overlay", "opacity": 230.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "atop" }),
            vec![
                PortRef::Node { id: clip_l0 },
                PortRef::Node { id: c1_paint },
            ],
            44,
            meta("クリップ子・斜線（オーバーレイ）", LayerRole::Pixel, false),
        );
        let c2_blk = push(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            45,
            None,
        );
        let c2_paint = push(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": [
                stroke(&[(780, 260), (1060, 260)], 110, [245, 70, 195, 190]),
            ] }),
            vec![PortRef::Node { id: c2_blk }],
            46,
            None,
        );
        let clip_c2 = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "color", "opacity": 199.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "atop" }),
            vec![
                PortRef::Node { id: clip_c1 },
                PortRef::Node { id: c2_paint },
            ],
            47,
            meta("クリップ子・色味（カラー）", LayerRole::Pixel, false),
        );
        let l_clip_rep = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "normal", "opacity": 245.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            vec![spine, PortRef::Node { id: clip_c2 }],
            48,
            meta(
                "クリッピング基底・メダリオン",
                LayerRole::ClippedBase,
                false,
            ),
        );
        spine = PortRef::Node { id: l_clip_rep };

        // 層 5：分離グループ（オーバーレイ＋矩形フェザーマスク＋子 2 層）
        let iso_blk = push(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            50,
            None,
        );
        let iso_c1_blk = push(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            51,
            None,
        );
        let iso_c1_paint = push(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": [
                stroke(&[(480, 180), (660, 180), (660, 340), (480, 340), (480, 180)], 40, [250, 210, 65, 225]),
            ] }),
            vec![PortRef::Node { id: iso_c1_blk }],
            52,
            None,
        );
        let iso_c1 = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "normal", "opacity": 230.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            vec![
                PortRef::Node { id: iso_blk },
                PortRef::Node { id: iso_c1_paint },
            ],
            53,
            meta("分離子・金色フレーム", LayerRole::Pixel, false),
        );
        let iso_c2_blk = push(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            54,
            None,
        );
        let iso_c2_paint = push(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": [
                stroke(&[(520, 220), (620, 300)], 46, [60, 225, 250, 220]),
            ] }),
            vec![PortRef::Node { id: iso_c2_blk }],
            55,
            None,
        );
        let iso_c2 = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "hardLight", "opacity": 217.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            vec![
                PortRef::Node { id: iso_c1 },
                PortRef::Node { id: iso_c2_paint },
            ],
            56,
            meta("分離子・シアン光（ハードライト）", LayerRole::Pixel, true),
        );
        let iso_m_shape = push(
            &mut g,
            "mask.shape",
            1,
            json!({
                "kind": "rect",
                "rect": { "x": 450 * 256, "y": 150 * 256, "w": 260 * 256, "h": 240 * 256 },
                "antialias": true,
                "format": "gray8"
            }),
            vec![spine],
            57,
            None,
        );
        let iso_m_ref = push(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 8.0, "invert": false }),
            vec![PortRef::Node { id: iso_m_shape }],
            58,
            None,
        );
        let l_iso = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "overlay", "opacity": 224.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            vec![
                spine,
                PortRef::Node { id: iso_c2 },
                PortRef::Node { id: iso_m_ref },
            ],
            59,
            meta(
                "分離グループ（オーバーレイ）",
                LayerRole::IsolatedGroup,
                false,
            ),
        );
        spine = PortRef::Node { id: l_iso };

        // 層 6：通過グループ（composite = "mix"＋マスク＋子 2 層［スクリーン画素＋E1 焼き込み HSL 調整］）
        let pt_entry = spine;
        let pt_c1_blk = push(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            60,
            None,
        );
        let pt_c1_paint = push(
            &mut g,
            "paint.actions",
            1,
            json!({ "actions": [
                stroke(&[(200, 380), (1020, 380)], 30, [255, 240, 180, 185]),
            ] }),
            vec![PortRef::Node { id: pt_c1_blk }],
            61,
            None,
        );
        let pt_c1 = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "screen", "opacity": 199.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            vec![pt_entry, PortRef::Node { id: pt_c1_paint }],
            62,
            meta(
                "通過子・ハイライト帯（スクリーン）",
                LayerRole::Pixel,
                false,
            ),
        );
        let pt_c2_hsl = push(
            &mut g,
            "adjust.hsl",
            1,
            json!({ "mode": "adjust", "hue": 14.0, "saturation": 18.0 }),
            vec![PortRef::Node { id: pt_c1 }],
            63,
            None,
        );
        let pt_c2 = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "normal", "opacity": 191.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "over" }),
            vec![PortRef::Node { id: pt_c1 }, PortRef::Node { id: pt_c2_hsl }],
            64,
            meta(
                "通過子・色相彩度（E1焼き込み）",
                LayerRole::Adjustment,
                false,
            ),
        );
        let pt_m_shape = push(
            &mut g,
            "mask.shape",
            1,
            json!({
                "kind": "rect",
                "rect": { "x": 160 * 256, "y": 320 * 256, "w": 880 * 256, "h": 140 * 256 },
                "antialias": true,
                "format": "gray8"
            }),
            vec![pt_entry],
            65,
            None,
        );
        let pt_m_ref = push(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 16.0, "invert": false }),
            vec![PortRef::Node { id: pt_m_shape }],
            66,
            None,
        );
        let l_pt = push(
            &mut g,
            "layer.blend",
            2,
            json!({ "mode": "normal", "opacity": 217.0 / 255.0, "offset": { "x": 0, "y": 0 }, "composite": "mix" }),
            vec![
                pt_entry,
                PortRef::Node { id: pt_c2 },
                PortRef::Node { id: pt_m_ref },
            ],
            67,
            meta(
                "通過グループ（仕上げ帯）",
                LayerRole::PassThroughGroup,
                false,
            ),
        );
        spine = PortRef::Node { id: l_pt };

        g.outputs[0].from = spine;
        g.sort_dfs().unwrap();

        let inputs = BTreeMap::from([
            (
                InputId(0),
                InputValue {
                    value: bg_val.clone(),
                    source: h0,
                },
            ),
            (
                InputId(1),
                InputValue {
                    value: fixed1_val.clone(),
                    source: h1,
                },
            ),
            (
                InputId(2),
                InputValue {
                    value: fixed2_val.clone(),
                    source: h2,
                },
            ),
        ]);
        let shapes = BTreeMap::from([
            (InputId(0), bg_val.shape()),
            (InputId(1), fixed1_val.shape()),
            (InputId(2), fixed2_val.shape()),
        ]);

        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(1024 * MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();

        // Kura 合成参照 PNG を書き出す（Display P3 ICC 保持）
        let plan = rt.bulk(|e| e.compile(&g, &shapes)).unwrap();
        let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
        let ref_val = &rendered.outputs[0].value;
        let codecs = CodecSet::pinned();
        let (png_bytes, _) = codecs
            .encode_bytes(
                ref_val,
                "png",
                &json!({ "compression": "balanced" }),
                &NoMonitor,
            )
            .unwrap();
        let png_path = out_dir.join("kura-m22-layers-reference.png");
        std::fs::write(&png_path, &png_bytes).unwrap();

        // psd-kura-enc/1 でレイヤー付き PSD を書き出す
        let psd_path = out_dir.join("kura-m22-layers-sample.psd");
        let exp = export_graph_to_psd_file(
            &rt,
            &g,
            OutputId(0),
            &inputs,
            &shapes,
            &psd_path,
            Class::Bulk,
            0,
            &NoMonitor,
        )
        .unwrap();

        // psd-kura-dec/1 で読み戻し＋再合成し、参照 PNG と 1 ビット完全一致を照合
        let limits = rt.bulk(|e| e.limits().clone());
        let doc = psd::inspect_layers_path(&psd_path, &limits)
            .unwrap()
            .expect("書き出したサンプル PSD のレイヤー木を読める");
        let (back_rendered, _, _, _, slots, _) =
            run_psd_unfold_and_render(&rt, &codecs, &psd_path).unwrap();
        let (png_decoded, _) = codecs
            .decode_path(
                &png_path,
                "png",
                &DecodeOptions::default(),
                &limits,
                &NoMonitor,
            )
            .unwrap();
        let (Value::Image(back_img), Value::Image(png_img)) =
            (&back_rendered.outputs[0].value, &png_decoded)
        else {
            panic!("画像出力ではありません");
        };
        assert_eq!(back_img.px.format(), png_img.px.format());
        assert_eq!(
            (back_img.px.width(), back_img.px.height()),
            (png_img.px.width(), png_img.px.height())
        );
        let back_rows = back_img.px.to_rows().unwrap();
        let png_rows = png_img.px.to_rows().unwrap();
        assert_eq!(
            back_rows, png_rows,
            "サンプル PSD の psd-kura-dec/1 読み戻し再合成画素が参照 PNG と 1 ビット一致しません"
        );
        // Display P3 ICC (1039) と DPI (1005) も PSD ヘッダに保持されていることを確認
        let (flat_psd, _) = codecs
            .decode_path(
                &psd_path,
                "psd",
                &DecodeOptions::default(),
                &limits,
                &NoMonitor,
            )
            .unwrap();
        let Value::Image(flat_img) = flat_psd else {
            panic!("平坦 PSD 出力が画像ではありません");
        };
        assert_eq!(
            flat_img.meta.icc.as_deref(),
            Some(p3_icc.as_ref()),
            "Display P3 ICC (1039) が PSD に保持されていません"
        );
        assert_eq!(
            flat_img.meta.dpi,
            Some((144, 144)),
            "DPI (1005) が PSD に保持されていません"
        );
        let px_hash = Digest(*blake3::hash(&back_rows).as_bytes());
        eprintln!(
            "M22 実アプリ確認用サンプル出力完了:\n  PSD: {} ({} bytes, {}×{}, {}bit, {} レイヤーレコード, トップ {} 要素, 展開 {} スロット, 警告 {} 件)\n  PNG: {} ({} bytes)\n  psd-kura-dec/1 読み戻し再合成 vs 参照 PNG: 全画素 1 ビット完全一致 ({px_hash:?})・Display P3 ICC(1039) ＆ DPI(144) 保持確認済み",
            psd_path.display(),
            exp.size_bytes,
            exp.width,
            exp.height,
            exp.depth,
            exp.layer_count,
            doc.nodes.len(),
            slots,
            doc.warnings.len(),
            png_path.display(),
            png_bytes.len(),
        );
    }

    /// M23 段 7 共通：柔らかい筆＋角度グラデーション＋ぼかし筆を並べた `paint.actions` v2 文書。
    fn m23_soft_and_gradient_graph(w: u32, h: u32) -> Graph {
        use kura_engine::geom::{FIXED_SCALE, IPoint};
        use kura_engine::paint::{
            BlurSharpenKind, BrushShape, FixedPointList, GradientKind, GradientStop, PaintAction,
            PaintColor, RetouchKind, SoftBlendMode, SoftBrush, SoftTool,
        };
        let wi = i64::from(w);
        let hi = i64::from(h);
        let pts: Vec<IPoint> = (0..40i64)
            .map(|k| IPoint {
                x: (wi / 8 + k * (wi * 3 / 4) / 40) * FIXED_SCALE,
                y: (hi / 3 + (k % 5) * (hi / 20)) * FIXED_SCALE,
            })
            .collect();
        let soft = PaintAction::SoftStroke {
            tool: SoftTool::Brush,
            color: Some(PaintColor::Rgba([220, 96, 48, 255])),
            blend: SoftBlendMode::Normal,
            brush: SoftBrush {
                shape: BrushShape::Circle,
                size: if w >= 2000 { 128 } else { 48 },
                hardness: 50,
                spacing: 15,
            },
            flow: 60,
            opacity: 80,
            frame: 0,
            points: FixedPointList(pts),
        };
        let grad = PaintAction::Gradient {
            kind: GradientKind::Angular,
            start: IPoint {
                x: (wi / 2) * FIXED_SCALE,
                y: (hi / 2) * FIXED_SCALE,
            },
            end: IPoint {
                x: (wi * 3 / 4) * FIXED_SCALE,
                y: (hi / 2) * FIXED_SCALE,
            },
            stops: vec![
                GradientStop {
                    pos: 0,
                    color: [20, 40, 80, 128],
                },
                GradientStop {
                    pos: 32_768,
                    color: [240, 180, 60, 128],
                },
                GradientStop {
                    pos: 65_535,
                    color: [20, 40, 80, 128],
                },
            ],
            opacity: 40,
            blend: SoftBlendMode::Overlay,
            dither: true,
            frame: 0,
        };
        let blur = PaintAction::Retouch {
            kind: RetouchKind::BlurSharpen {
                kind: BlurSharpenKind::Blur,
                strength: 60,
            },
            brush: SoftBrush {
                shape: BrushShape::Circle,
                size: if w >= 2000 { 64 } else { 32 },
                hardness: 50,
                spacing: 15,
            },
            points: FixedPointList(vec![
                IPoint {
                    x: (wi / 4) * FIXED_SCALE,
                    y: (hi / 2) * FIXED_SCALE,
                },
                IPoint {
                    x: (wi / 2) * FIXED_SCALE,
                    y: (hi / 2) * FIXED_SCALE,
                },
            ]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
            frame: 0,
        };
        single_node_graph("paint.actions", 2, json!({ "actions": [soft, grad, blur] })).unwrap()
    }

    /// M23 段 7 共通：修復ブラシ（`RetouchKind::Heal`）単体の `paint.actions` v2 文書。
    #[allow(clippy::too_many_arguments)]
    fn m23_heal_graph(
        _w: u32,
        _h: u32,
        size: u16,
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
        delta: Option<(i64, i64)>,
    ) -> Graph {
        use kura_engine::geom::{FIXED_SCALE, IPoint};
        use kura_engine::paint::{
            BrushShape, FixedPointList, HealMode, PaintAction, RetouchKind, SoftBrush,
        };
        let mode = match delta {
            Some((dx, dy)) => HealMode::Source {
                delta: IPoint {
                    x: dx * FIXED_SCALE,
                    y: dy * FIXED_SCALE,
                },
            },
            None => HealMode::Spot,
        };
        let heal = PaintAction::Retouch {
            kind: RetouchKind::Heal { mode },
            brush: SoftBrush {
                shape: BrushShape::Circle,
                size,
                hardness: 50,
                spacing: 15,
            },
            points: FixedPointList(vec![
                IPoint {
                    x: x0 * FIXED_SCALE,
                    y: y0 * FIXED_SCALE,
                },
                IPoint {
                    x: x1 * FIXED_SCALE,
                    y: y1 * FIXED_SCALE,
                },
            ]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
            frame: 0,
        };
        single_node_graph("paint.actions", 2, json!({ "actions": [heal] })).unwrap()
    }

    /// M23 段 7 共通：背景 `root_paint_node`（`paint.actions` v2）＋`LayerKind::Image`（`InputRole::Fixed`
    /// ＋非破壊 `paint_node`）を持つレイヤー文書を組み立てる。戻り値は `(graph, bg_paint, img_paint)`。
    fn m23_layered_bg_and_image_doc(
        fixed_hash: Digest,
        ox: i64,
        oy: i64,
    ) -> (Graph, kura_engine::doc::NodeId, kura_engine::doc::NodeId) {
        use kura_engine::doc::{
            Expand, FormatChoice, InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta,
            OutputSpec, PortRef, RULES, SCHEMA,
        };
        let mut g = Graph {
            schema: SCHEMA,
            rules: RULES,
            inputs: vec![
                InputSlot {
                    id: InputId(0),
                    role: InputRole::Primary,
                    decode: DecodeOptions::default(),
                },
                InputSlot {
                    id: InputId(1),
                    role: InputRole::Fixed { hash: fixed_hash },
                    decode: DecodeOptions::default(),
                },
            ],
            nodes: Vec::new(),
            outputs: vec![OutputSpec {
                id: OutputId(0),
                from: PortRef::Input { id: InputId(0) },
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            }],
            next_id: 1,
            working_color_space: None,
        };
        let bg_paint = NodeId(1);
        g.nodes.push(Node {
            id: bg_paint,
            op: "paint.actions".into(),
            v: 2,
            params: json!({ "actions": [] }),
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 0,
            enabled: true,
            meta: None,
        });
        let img_paint = NodeId(2);
        g.nodes.push(Node {
            id: img_paint,
            op: "paint.actions".into(),
            v: 2,
            params: json!({ "actions": [] }),
            inputs: vec![PortRef::Input { id: InputId(1) }],
            seed: 0,
            enabled: true,
            meta: None,
        });
        let blend = NodeId(3);
        g.nodes.push(Node {
            id: blend,
            op: "layer.blend".into(),
            v: 2,
            params: json!({
                "mode": "normal",
                "opacity": 0.9,
                "offset": { "x": ox, "y": oy },
                "composite": "over",
            }),
            inputs: vec![
                PortRef::Node { id: bg_paint },
                PortRef::Node { id: img_paint },
            ],
            seed: 0,
            enabled: true,
            meta: Some(NodeMeta {
                name: Some("画像レイヤー".into()),
                locked: false,
                role: Some(LayerRole::Image),
            }),
        });
        g.outputs[0].from = PortRef::Node { id: blend };
        g.next_id = 4;
        (g, bg_paint, img_paint)
    }

    /// M23 段 7 共通：背景 `root_paint_node`＋画像レイヤー文書を `EditorPath`＋`EngineRuntime` で開き、
    /// 背景 `root_paint_node`・`LayerKind::Image` への `SoftStroke` 追記と背景への大型 `Heal`（上限近傍 bbox）
    /// 適用を通して描画し、クローズ後の予算使用量 0 復帰まで検証する。
    fn run_m23_layered_editor_flow(
        rt: &kura_core::edit::EngineRuntime,
        bg_val: Value,
        fixed_val: Value,
        level: u8,
        heal_size: u16,
        heal_span: i64,
    ) -> Result<(u64, u64, u64), kura_engine::EngineError> {
        use kura_engine::budget::default_reserved;
        use kura_engine::geom::{FIXED_SCALE, IPoint};
        use kura_engine::paint::{
            BrushShape, FixedPointList, HealMode, PaintAction, PaintColor, RetouchKind,
            SoftBlendMode, SoftBrush, SoftTool,
        };
        use kura_engine::render::cache::FingerprintedInput;
        use kura_engine::render::estimate::EstimateSpec;
        use kura_engine::session::{CommitMode, Edit};
        use kura_engine::testing::bench::path::{EditorPath, Step};

        let (bw, bh) = match &bg_val {
            Value::Image(im) => (im.px.width(), im.px.height()),
            _ => {
                return Err(kura_engine::EngineError::Internal(
                    "背景値が画像ではありません".into(),
                ));
            }
        };
        let fixed_hash = Digest([0x66; 32]);
        let (graph, bg_paint, img_paint) =
            m23_layered_bg_and_image_doc(fixed_hash, i64::from(bw / 6), i64::from(bh / 6));
        let inputs = BTreeMap::from([
            (
                InputId(0),
                FingerprintedInput::new(bg_val, Digest([0x55; 32]))?,
            ),
            (InputId(1), FingerprintedInput::new(fixed_val, fixed_hash)?),
        ]);
        let want = default_reserved(rt.budget().total());
        rt.budget().set_reserved(want)?;

        let run_inner = || -> Result<u64, kura_engine::EngineError> {
            let mut ed =
                rt.preview(|e| EditorPath::open(e, &graph, inputs, want, Some(bg_paint)))?;
            let mut lease = rt.open_cache(ed.cache_mut(), want)?;
            let mut max_need = 0u64;

            let render_lv = |ed: &mut EditorPath,
                             lease: &mut kura_engine::render::estimate::CacheLease,
                             max_need: &mut u64|
             -> Result<(), kura_engine::EngineError> {
                rt.preview(|e| ed.plan_view(e, level))?;
                let (plan, ins, cache) = ed.view_parts();
                let held = cache.bytes();
                let spec = EstimateSpec::new(0).all_inputs(plan, Source::Held);
                let est = rt.admit_preview(plan, spec, ins, cache, lease)?;
                *max_need = (*max_need).max(held.saturating_add(est.peak));
                let _ = rt.preview(|e| ed.render_view(e, &NoMonitor))?;
                lease.settle(ed.cache_mut())?;
                Ok(())
            };

            // 初回表示
            render_lv(&mut ed, &mut lease, &mut max_need)?;

            let wi = i64::from(bw);
            let hi = i64::from(bh);
            // 1. 背景 root_paint_node へ柔らかい筆を 1 本確定
            let soft_bg = serde_json::to_value(PaintAction::SoftStroke {
                tool: SoftTool::Brush,
                color: Some(PaintColor::Rgba([210, 80, 50, 255])),
                blend: SoftBlendMode::Normal,
                brush: SoftBrush {
                    shape: BrushShape::Circle,
                    size: if bw >= 2000 { 64 } else { 24 },
                    hardness: 50,
                    spacing: 15,
                },
                flow: 60,
                opacity: 80,
                frame: 0,
                points: FixedPointList(vec![
                    IPoint {
                        x: (wi / 5) * FIXED_SCALE,
                        y: (hi / 4) * FIXED_SCALE,
                    },
                    IPoint {
                        x: (wi / 3) * FIXED_SCALE,
                        y: (hi / 3) * FIXED_SCALE,
                    },
                ]),
            })
            .unwrap();
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Commit(
                        Edit::AppendItems {
                            node: bg_paint,
                            field: "actions".into(),
                            items: vec![soft_bg],
                        },
                        CommitMode::Step,
                    ),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need)?;

            // 2. 画像レイヤーの非破壊 paint_node へ柔らかい筆を 1 本確定
            let soft_img = serde_json::to_value(PaintAction::SoftStroke {
                tool: SoftTool::Brush,
                color: Some(PaintColor::Rgba([40, 180, 220, 255])),
                blend: SoftBlendMode::Screen,
                brush: SoftBrush {
                    shape: BrushShape::Circle,
                    size: if bw >= 2000 { 64 } else { 24 },
                    hardness: 40,
                    spacing: 15,
                },
                flow: 70,
                opacity: 85,
                frame: 0,
                points: FixedPointList(vec![
                    IPoint {
                        x: 40 * FIXED_SCALE,
                        y: 40 * FIXED_SCALE,
                    },
                    IPoint {
                        x: 120 * FIXED_SCALE,
                        y: 90 * FIXED_SCALE,
                    },
                ]),
            })
            .unwrap();
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Commit(
                        Edit::AppendItems {
                            node: img_paint,
                            field: "actions".into(),
                            items: vec![soft_img],
                        },
                        CommitMode::Step,
                    ),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need)?;

            // 3. 背景 root_paint_node へ大型修復ブラシ（Heal::Source、上限近傍 bbox）を確定
            let hx0 = wi / 3;
            let hy0 = hi / 3;
            let heal_bg = serde_json::to_value(PaintAction::Retouch {
                kind: RetouchKind::Heal {
                    mode: HealMode::Source {
                        delta: IPoint {
                            x: -(wi / 6) * FIXED_SCALE,
                            y: -(hi / 6) * FIXED_SCALE,
                        },
                    },
                },
                brush: SoftBrush {
                    shape: BrushShape::Circle,
                    size: heal_size,
                    hardness: 50,
                    spacing: 15,
                },
                points: FixedPointList(vec![
                    IPoint {
                        x: hx0 * FIXED_SCALE,
                        y: hy0 * FIXED_SCALE,
                    },
                    IPoint {
                        x: (hx0 + heal_span) * FIXED_SCALE,
                        y: (hy0 + heal_span) * FIXED_SCALE,
                    },
                ]),
                carry_rem: 0,
                skip_first: false,
                prev_dab: None,
                frame: 0,
            })
            .unwrap();
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Commit(
                        Edit::AppendItems {
                            node: bg_paint,
                            field: "actions".into(),
                            items: vec![heal_bg],
                        },
                        CommitMode::Step,
                    ),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need)?;
            Ok(max_need)
        };

        let res = run_inner();
        let _ = rt.budget().set_reserved(0);
        let max_need = res?;
        let usage = rt.budget().usage()?;
        Ok((max_need, rt.budget().used()?, usage.reserved))
    }

    /// M23 段 7（NFR-17・E80）：小寸レイヤー文書（背景 `root_paint_node`＋画像レイヤー `paint_node`）での
    /// 柔らかい筆＋修復ブラシ実行・クローズ後の予算 0 復帰・狭予算 `Limit` 安全拒否の常時スモーク。
    #[test]
    fn m23_brush_heal_editor_small_smoke() {
        use kura_core::edit::{EngineRuntime, RuntimeConfig};

        let bg = InputGen::Photo {
            w: 512,
            h: 384,
            seed: 231,
        }
        .generate()
        .unwrap();
        let fixed = InputGen::Noise {
            w: 200,
            h: 160,
            fmt: PixelFormat::Rgba8,
            seed: 232,
        }
        .generate()
        .unwrap();

        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(256 * MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let (max_need, used_after, reserved_after) =
            run_m23_layered_editor_flow(&rt, bg.clone(), fixed.clone(), 0, 64, 60).unwrap();
        assert!(max_need > 0);
        assert_eq!(used_after, 0, "エディタ終了後に予算使用量が戻っていません");
        assert_eq!(
            reserved_after, 0,
            "エディタ終了後に取り置きが解放されていません"
        );

        // 狭予算（1 MiB）で落ちずに EngineError::Limit で安全拒否され、予算使用量も 0 に戻る
        let tight = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let err = run_m23_layered_editor_flow(&tight, bg, fixed, 0, 64, 60).unwrap_err();
        assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
        assert_eq!(tight.budget().used().unwrap(), 0);
        assert_eq!(tight.budget().usage().unwrap().reserved, 0);
    }

    /// M23 段 7：24MP 柔らかい筆・修復ブラシ（上限近傍）・レイヤーエディタ用子プロセス
    /// （`photo_24mp_m23_brush_and_heal_stays_within_budget` が起動）。
    #[test]
    #[ignore = "photo_24mp_m23_brush_and_heal_stays_within_budget が子プロセスとして起こす"]
    fn m23_brush_heal_child() {
        use kura_core::edit::{EngineRuntime, RuntimeConfig};

        let (Some(stage), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
        else {
            return;
        };
        let budget_bytes: u64 = std::env::var(BUDGET_ENV)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4096 * MIB);
        if stage == "base" {
            return;
        }
        let photo_path = Path::new(&file);
        let codecs = CodecSet::pinned();
        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(TASKS),
            bulk_threads: Some(TASKS),
            budget: Some(budget_bytes),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let limits = rt.bulk(|e| e.limits().clone());
        let t0 = std::time::Instant::now();

        match stage.as_str() {
            "soft-flat" | "heal-near-max" | "tight-heal" => {
                let g = if stage == "soft-flat" {
                    m23_soft_and_gradient_graph(6000, 4000)
                } else {
                    // size=256, span=680px → 外接矩形 ~938×938 ≈ 880,000 px² ≤ MAX_HEAL_BBOX_AREA (1,048,576)
                    m23_heal_graph(6000, 4000, 256, 2000, 1500, 2680, 2180, Some((-800, -500)))
                };
                let (shape, _) = codecs
                    .shape_path(photo_path, "jpeg", &DecodeOptions::default(), &limits)
                    .unwrap();
                let plan = rt
                    .bulk(|e| e.compile(&g, &BTreeMap::from([(InputId(0), shape)])))
                    .unwrap();
                let file_len = std::fs::metadata(photo_path).unwrap().len();
                let png_opts = json!({ "compression": "fast" });
                let spec = EstimateSpec::new(TASKS as u64)
                    .digests(true)
                    .input(
                        InputId(0),
                        Source::Decode {
                            codecs: &codecs,
                            format: "jpeg",
                        },
                    )
                    .input_len(InputId(0), file_len)
                    .output(
                        OutputId(0),
                        Sink::Encode {
                            codecs: &codecs,
                            format: "png",
                            opts: &png_opts,
                        },
                    );
                let admit = rt.admit_bulk(&plan, spec, &NoMonitor);
                if stage == "tight-heal" {
                    let err = admit.unwrap_err();
                    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                    assert_eq!(rt.budget().used().unwrap(), 0);
                    println!(
                        "{RESULT_MARK}{}",
                        json!({
                            "rejected": "Limit",
                            "used_after": rt.budget().used().unwrap(),
                            "seconds": t0.elapsed().as_secs_f64(),
                        })
                    );
                    return;
                }
                let admission = admit.expect("4 GiB 予算内で受理される");
                let est_peak = admission.estimate.peak;
                let (val, _) = codecs
                    .decode_path(
                        photo_path,
                        "jpeg",
                        &DecodeOptions::default(),
                        &limits,
                        &NoMonitor,
                    )
                    .unwrap();
                let inputs = BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: val,
                        source: Digest([0x42; 32]),
                    },
                )]);
                let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
                let (png_bytes, _) = codecs
                    .encode_bytes(&rendered.outputs[0].value, "png", &png_opts, &NoMonitor)
                    .unwrap();
                drop(admission.lease);
                assert_eq!(rt.budget().used().unwrap(), 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "est_peak": est_peak,
                        "out_bytes": png_bytes.len(),
                        "used_after": rt.budget().used().unwrap(),
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
            }
            "editor-layered" | "tight-editor" => {
                let (bg_val, _) = codecs
                    .decode_path(
                        photo_path,
                        "jpeg",
                        &DecodeOptions::default(),
                        &limits,
                        &NoMonitor,
                    )
                    .unwrap();
                let fixed_val = InputGen::Noise {
                    w: 1500,
                    h: 1000,
                    fmt: PixelFormat::Rgba8,
                    seed: 235,
                }
                .generate()
                .unwrap();
                // 24MP 段 2 プレビュー＋背景 root_paint_node 上の大型修復（size=256, span=640px → ~898×898）
                let res = run_m23_layered_editor_flow(&rt, bg_val, fixed_val, 2, 256, 640);
                if stage == "tight-editor" {
                    let err = res.unwrap_err();
                    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                    assert_eq!(rt.budget().used().unwrap(), 0);
                    assert_eq!(rt.budget().usage().unwrap().reserved, 0);
                    println!(
                        "{RESULT_MARK}{}",
                        json!({
                            "rejected": "Limit",
                            "used_after": rt.budget().used().unwrap(),
                            "reserved_after": rt.budget().usage().unwrap().reserved,
                            "seconds": t0.elapsed().as_secs_f64(),
                        })
                    );
                    return;
                }
                let (max_need, used_after, reserved_after) =
                    res.expect("4 GiB 予算内で 24MP レイヤー文書＋大型修復が通る");
                assert_eq!(used_after, 0);
                assert_eq!(reserved_after, 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "max_need": max_need,
                        "used_after": used_after,
                        "reserved_after": reserved_after,
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
            }
            other => panic!("unknown stage: {other}"),
        }
    }

    /// M23 段 7（NFR-17・E80）：24MP 写真（6000×4000）に対する柔らかい筆＋角度グラデーション＋ぼかし、
    /// `MAX_HEAL_BBOX_AREA` 近傍の大型 Poisson 修復（~938×938）、および背景 `root_paint_node`＋画像レイヤー
    /// `EditorPath` 編集の実測メモリフットプリントが 4 GiB 予算内かつ `見積もり × 1.25 + 4 MiB` 以下であり、
    /// クローズ後に予算使用量が 0 へ復帰し、狭予算 128 MiB では落ちずに `EngineError::Limit` となることを検証する。
    /// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_m23_brush_and_heal_stays_within_budget -- --ignored --nocapture`
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_m23_brush_and_heal_stays_within_budget() {
        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let photo = InputGen::Photo {
            w: 6000,
            h: 4000,
            seed: 42,
        }
        .generate()
        .unwrap();
        let (jpeg, _) = CodecSet::pinned()
            .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
            .unwrap();
        let src_path = dir.path().join("photo_24mp_m23.jpg");
        std::fs::write(&src_path, &jpeg).unwrap();
        drop(photo);
        drop(jpeg);

        let exe = std::env::current_exe().unwrap();
        let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
            let out = time_l()
                .arg(&exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::m23_brush_heal_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, stage)
                .env(FILE_ENV, &src_path)
                .env(BUDGET_ENV, budget.to_string())
                .output()
                .ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let footprint = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(out.status.success(), "{stage}: {stderr}");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let got = stdout
                .lines()
                .find_map(|l| l.strip_prefix(RESULT_MARK))
                .and_then(|l| serde_json::from_str(l).ok())
                .unwrap_or_else(|| json!({}));
            Some((footprint, got))
        };

        let Some((base, _)) = run("base", 4 * GIB) else {
            eprintln!("/usr/bin/time -l が使えないため M23 24MP 実測を見送ります");
            return;
        };

        for (stage, label) in [
            (
                "soft-flat",
                "24MP 柔らかい筆＋角度グラデ＋ぼかし（通し保存）",
            ),
            (
                "heal-near-max",
                "24MP 大型修復 Poisson ~938×938（通し保存）",
            ),
        ] {
            let (peak, got) = run(stage, 4 * GIB).unwrap();
            let used = peak.saturating_sub(base);
            let est_peak = got["est_peak"].as_u64().unwrap_or(0);
            let limit = bound(est_peak);
            eprintln!(
                "{label}（予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB・上限 {:.1} MiB・終了後使用 {} B・{:.2} 秒",
                mib(used),
                mib(base),
                mib(est_peak),
                mib(limit),
                got["used_after"].as_u64().unwrap_or(u64::MAX),
                got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert!(used <= 4 * GIB, "{stage}: {:.1} MiB > 4 GiB", mib(used));
            assert!(
                used <= limit,
                "{stage}: {:.1} MiB > 見積上限 {:.1} MiB",
                mib(used),
                mib(limit)
            );
            assert_eq!(got["used_after"].as_u64(), Some(0));
        }

        // レイヤー文書（背景 root_paint_node＋画像レイヤー）での 24MP 段 2 エディタ編集＋クローズ後 0 復帰
        {
            let (peak, got) = run("editor-layered", 4 * GIB).unwrap();
            let used = peak.saturating_sub(base);
            let max_need = got["max_need"].as_u64().unwrap_or(0);
            let limit = bound(max_need);
            eprintln!(
                "24MP レイヤー文書エディタ（背景 root_paint_node＋画像レイヤー＋大型修復 ~898×898）: 通し {:.1} MiB（基準 {:.1} MiB）・見積最大 {:.1} MiB・上限 {:.1} MiB・終了後使用/取り置き {}/{} B・{:.2} 秒",
                mib(used),
                mib(base),
                mib(max_need),
                mib(limit),
                got["used_after"].as_u64().unwrap_or(u64::MAX),
                got["reserved_after"].as_u64().unwrap_or(u64::MAX),
                got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert!(
                used <= 4 * GIB,
                "editor-layered: {:.1} MiB > 4 GiB",
                mib(used)
            );
            assert!(
                used <= limit,
                "editor-layered: {:.1} MiB > 見積上限 {:.1} MiB",
                mib(used),
                mib(limit)
            );
            assert_eq!(got["used_after"].as_u64(), Some(0));
            assert_eq!(got["reserved_after"].as_u64(), Some(0));
        }

        // 狭予算 128 MiB での安全拒否（通し保存・レイヤーエディタ双方）
        for (stage, label) in [
            ("tight-heal", "24MP 大型修復 狭予算 128 MiB"),
            ("tight-editor", "24MP レイヤー文書エディタ 狭予算 128 MiB"),
        ] {
            let (tight_peak, tight_got) = run(stage, 128 * MIB).unwrap();
            let tight_used = tight_peak.saturating_sub(base);
            eprintln!(
                "{label}: 結果 {}・ピーク {:.1} MiB・終了後使用 {} B・{:.2} 秒",
                tight_got["rejected"],
                mib(tight_used),
                tight_got["used_after"].as_u64().unwrap_or(u64::MAX),
                tight_got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert_eq!(tight_got["rejected"], "Limit");
            assert_eq!(tight_got["used_after"].as_u64(), Some(0));
        }
    }

    /// M24 段 7：常時 CI `cases()` 用 4 操作通しグラフ（`image.perspective(sliders/crop)` →
    /// `image.transform(expand)` → `image.warp(8×8, keep)` → `image.liquify` 多ストローク）。
    fn m24_transform_small_ci_graph(w: u32, h: u32) -> Graph {
        let mut g = Graph::new_single();
        g.push_linear(
            "image.perspective",
            1,
            json!({
                "mode": "sliders",
                "vertical": 10.0,
                "horizontal": -8.0,
                "aspect": 0.0,
                "quad": [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                "canvas": "crop",
                "filter": "lanczos3"
            }),
            0,
        )
        .unwrap();
        let tail = m24_transform_full_save_graph(w, h);
        for n in tail.nodes {
            g.push_linear(&n.op, n.v, n.params, n.seed).unwrap();
        }
        g
    }

    /// M24 段 7：24MP 通し保存用の変形グラフ（`image.transform(expand)` → `image.warp(8×8, keep)` →
    /// `image.liquify` 多ストローク［`push`＋`twirlCw`＋`bloat`＋`reconstruct`］）。
    fn m24_transform_full_save_graph(w: u32, h: u32) -> Graph {
        use kura_engine::geom::{FIXED_SCALE, IPoint};
        use kura_engine::ops::image::liquify::{LiquifyStroke, LiquifyTool};
        use kura_engine::paint::FixedPointList;

        let mut g = Graph::new_single();
        let tx = g
            .push_linear(
                "image.transform",
                1,
                json!({
                    "corners": [[-0.03, 0.02], [1.02, -0.02], [0.99, 1.03], [0.01, 0.98]],
                    "canvas": "expand",
                    "outside": "transparent",
                    "filter": "lanczos3"
                }),
                1,
            )
            .unwrap();
        let _ = tx;

        let mut warp_pts: Vec<[f64; 2]> = Vec::with_capacity(81);
        for r in 0..=8 {
            let v = r as f64 / 8.0;
            for c in 0..=8 {
                let u = c as f64 / 8.0;
                let du = if c > 0 && c < 8 {
                    0.035 * (0.5 - v) * if (c + r) % 2 == 0 { 1.0 } else { -0.8 }
                } else {
                    0.0
                };
                let dv = if r > 0 && r < 8 {
                    0.035 * (u - 0.5) * if r % 2 == 1 { 1.0 } else { -0.7 }
                } else {
                    0.0
                };
                warp_pts.push([u + du, v + dv]);
            }
        }
        g.push_linear(
            "image.warp",
            1,
            json!({
                "cols": 8,
                "rows": 8,
                "points": warp_pts,
                "canvas": "keep",
                "outside": "transparent",
                "filter": "lanczos3"
            }),
            2,
        )
        .unwrap();

        let wf = f64::from(w.max(64));
        let hf = f64::from(h.max(64));
        let sz: u16 = if w >= 2000 { 128 } else { 32 };
        let pt = |fx: f64, fy: f64| IPoint {
            x: (fx * wf * FIXED_SCALE as f64).round() as i64,
            y: (fy * hf * FIXED_SCALE as f64).round() as i64,
        };
        let strokes = vec![
            LiquifyStroke {
                tool: LiquifyTool::Push,
                size: sz,
                hardness: 55,
                strength: 80,
                spacing: 15,
                points: FixedPointList(vec![
                    pt(0.15, 0.25),
                    pt(0.35, 0.30),
                    pt(0.55, 0.28),
                    pt(0.75, 0.35),
                ]),
                carry_rem: 0,
                skip_first: false,
                prev_dab: None,
            },
            LiquifyStroke {
                tool: LiquifyTool::TwirlCw,
                size: sz,
                hardness: 50,
                strength: 75,
                spacing: 15,
                points: FixedPointList(vec![pt(0.40, 0.55), pt(0.45, 0.58), pt(0.52, 0.60)]),
                carry_rem: 0,
                skip_first: false,
                prev_dab: None,
            },
            LiquifyStroke {
                tool: LiquifyTool::Bloat,
                size: sz,
                hardness: 45,
                strength: 70,
                spacing: 15,
                points: FixedPointList(vec![pt(0.68, 0.65), pt(0.72, 0.68)]),
                carry_rem: 0,
                skip_first: false,
                prev_dab: None,
            },
            LiquifyStroke {
                tool: LiquifyTool::Reconstruct,
                size: sz,
                hardness: 60,
                strength: 50,
                spacing: 15,
                points: FixedPointList(vec![pt(0.20, 0.27), pt(0.40, 0.30)]),
                carry_rem: 0,
                skip_first: false,
                prev_dab: None,
            },
        ];
        g.push_linear(
            "image.liquify",
            1,
            json!({
                "strokes": strokes,
                "filter": "lanczos3",
                "edge": "clamp"
            }),
            3,
        )
        .unwrap();
        g
    }

    /// M24 段 7：レイヤーエディタ用グラフ（背景 `image.liquify` ＋ 画像レイヤー `image.transform(expand)`
    /// → `image.warp(4×4, keep)` → `layer.blend` ＋ 選択範囲内画素変形 `SelectionTransform` ダイヤモンド）。
    fn m24_transform_layered_doc(
        w: u32,
        h: u32,
        fixed_hash: Digest,
    ) -> (Graph, kura_engine::doc::NodeId, kura_engine::doc::NodeId) {
        use kura_engine::doc::{InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta, PortRef};
        use kura_engine::geom::{FIXED_SCALE, IPoint};
        use kura_engine::ops::image::liquify::{LiquifyStroke, LiquifyTool};
        use kura_engine::paint::FixedPointList;

        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: fixed_hash },
            decode: DecodeOptions::default(),
        });
        let mut add = |op: &str,
                       v: u16,
                       params: serde_json::Value,
                       inputs: Vec<PortRef>,
                       seed: u64,
                       meta: Option<NodeMeta>|
         -> NodeId {
            let id = NodeId(g.next_id);
            g.next_id += 1;
            g.nodes.push(Node {
                id,
                op: op.into(),
                v,
                params,
                inputs,
                seed,
                enabled: true,
                meta,
            });
            id
        };

        let wf = f64::from(w.max(64));
        let hf = f64::from(h.max(64));
        let sz: u16 = if w >= 2000 { 96 } else { 24 };
        let pt = |fx: f64, fy: f64| IPoint {
            x: (fx * wf * FIXED_SCALE as f64).round() as i64,
            y: (fy * hf * FIXED_SCALE as f64).round() as i64,
        };
        let init_stroke = LiquifyStroke {
            tool: LiquifyTool::Push,
            size: sz,
            hardness: 50,
            strength: 75,
            spacing: 15,
            points: FixedPointList(vec![pt(0.20, 0.30), pt(0.35, 0.34), pt(0.50, 0.38)]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        };
        let bg_liquify = add(
            "image.liquify",
            1,
            json!({
                "strokes": [init_stroke],
                "filter": "lanczos3",
                "edge": "clamp"
            }),
            vec![PortRef::Input { id: InputId(0) }],
            1,
            None,
        );

        let img_tx = add(
            "image.transform",
            1,
            json!({
                "corners": [[-0.02, 0.02], [1.03, -0.01], [0.98, 1.02], [0.01, 0.99]],
                "canvas": "expand",
                "outside": "transparent",
                "filter": "lanczos3"
            }),
            vec![PortRef::Input { id: InputId(1) }],
            2,
            None,
        );
        let mut warp_pts: Vec<[f64; 2]> = Vec::with_capacity(25);
        for r in 0..=4 {
            let v = r as f64 / 4.0;
            for c in 0..=4 {
                let u = c as f64 / 4.0;
                let du = if c > 0 && c < 4 {
                    if (c + r) % 2 == 0 { 0.03 } else { -0.025 }
                } else {
                    0.0
                };
                let dv = if r > 0 && r < 4 {
                    if r % 2 == 1 { 0.025 } else { -0.02 }
                } else {
                    0.0
                };
                warp_pts.push([u + du, v + dv]);
            }
        }
        let img_warp = add(
            "image.warp",
            1,
            json!({
                "cols": 4,
                "rows": 4,
                "points": warp_pts,
                "canvas": "keep",
                "outside": "transparent",
                "filter": "lanczos3"
            }),
            vec![PortRef::Node { id: img_tx }],
            3,
            None,
        );
        let blend = add(
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 0.9,
                "offset": { "x": i64::from(w / 6), "y": i64::from(h / 6) },
                "composite": "over"
            }),
            vec![
                PortRef::Node { id: bg_liquify },
                PortRef::Node { id: img_warp },
            ],
            4,
            Some(NodeMeta {
                name: Some("画像レイヤー".into()),
                locked: false,
                role: Some(LayerRole::Image),
            }),
        );

        // 選択範囲内画素の自由変形 1 単位ダイヤモンド（外殻 mix role=SelectionTransform）
        let prev = PortRef::Node { id: blend };
        let m_id = add(
            "mask.color_range",
            1,
            json!({
                "color": [110, 140, 180],
                "tolerance": 40,
                "softness": 12,
                "format": "gray8"
            }),
            vec![prev],
            5,
            None,
        );
        let m_inv = add(
            "mask.refine",
            1,
            json!({ "morph": 0, "feather": 0.0, "invert": true }),
            vec![PortRef::Node { id: m_id }],
            6,
            None,
        );
        let e_id = add(
            "mask.erase",
            1,
            json!({ "opacity": 1.0 }),
            vec![prev, PortRef::Node { id: m_id }],
            7,
            None,
        );
        let c_id = add(
            "mask.erase",
            1,
            json!({ "opacity": 1.0 }),
            vec![prev, PortRef::Node { id: m_inv }],
            8,
            None,
        );
        let sel_tx = add(
            "image.transform",
            1,
            json!({
                "corners": [[0.02, 0.01], [0.98, 0.03], [0.97, 0.98], [0.01, 0.97]],
                "canvas": "keep",
                "outside": "transparent",
                "filter": "lanczos3"
            }),
            vec![PortRef::Node { id: c_id }],
            9,
            None,
        );
        let f_id = add(
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "composite": "over",
                "opacity": 1.0,
                "offset": { "x": 0, "y": 0 }
            }),
            vec![PortRef::Node { id: e_id }, PortRef::Node { id: sel_tx }],
            10,
            None,
        );
        let out = add(
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "composite": "mix",
                "opacity": 1.0,
                "offset": { "x": 0, "y": 0 }
            }),
            vec![prev, PortRef::Node { id: f_id }],
            11,
            Some(NodeMeta {
                name: None,
                locked: false,
                role: Some(LayerRole::SelectionTransform),
            }),
        );
        g.outputs[0].from = PortRef::Node { id: out };
        (g, bg_liquify, img_tx)
    }

    /// M24 段 7 共通：背景 `image.liquify`（`SparseDispField` `OpState`）＋画像レイヤー `image.transform`＋
    /// `image.warp`＋`SelectionTransform` を `EditorPath`＋`EngineRuntime` で開き、
    /// `AppendItems`（`push` / `reconstruct`）および `SetParam`（`corners`）描画後にクローズし、
    /// 予算使用量・取り置きとも 0 へ復帰する（`OpState` リーク 0）ことを検証する。
    fn run_m24_layered_editor_flow(
        rt: &kura_core::edit::EngineRuntime,
        bg_val: Value,
        fixed_val: Value,
        level: u8,
    ) -> Result<(u64, u64, u64), kura_engine::EngineError> {
        use kura_engine::budget::default_reserved;
        use kura_engine::geom::{FIXED_SCALE, IPoint};
        use kura_engine::ops::image::liquify::{LiquifyStroke, LiquifyTool};
        use kura_engine::paint::FixedPointList;
        use kura_engine::render::cache::FingerprintedInput;
        use kura_engine::render::estimate::EstimateSpec;
        use kura_engine::session::{CommitMode, Edit};
        use kura_engine::testing::bench::path::{EditorPath, Step};

        let (bw, bh) = match &bg_val {
            Value::Image(im) => (im.px.width(), im.px.height()),
            _ => {
                return Err(kura_engine::EngineError::Internal(
                    "背景値が画像ではありません".into(),
                ));
            }
        };
        let fixed_hash = Digest([0x77; 32]);
        let (graph, bg_liquify, img_tx) = m24_transform_layered_doc(bw, bh, fixed_hash);
        let inputs = BTreeMap::from([
            (
                InputId(0),
                FingerprintedInput::new(bg_val, Digest([0x76; 32]))?,
            ),
            (InputId(1), FingerprintedInput::new(fixed_val, fixed_hash)?),
        ]);
        let want = default_reserved(rt.budget().total());
        rt.budget().set_reserved(want)?;

        let run_inner = || -> Result<u64, kura_engine::EngineError> {
            let mut ed =
                rt.preview(|e| EditorPath::open(e, &graph, inputs, want, Some(bg_liquify)))?;
            let mut lease = rt.open_cache(ed.cache_mut(), want)?;
            let mut max_need = 0u64;

            let render_lv = |ed: &mut EditorPath,
                             lease: &mut kura_engine::render::estimate::CacheLease,
                             max_need: &mut u64,
                             lv: u8|
             -> Result<(), kura_engine::EngineError> {
                rt.preview(|e| ed.plan_view(e, lv))?;
                let (plan, ins, cache) = ed.view_parts();
                let held = cache.bytes();
                let spec = EstimateSpec::new(0).all_inputs(plan, Source::Held);
                let est = rt.admit_preview(plan, spec, ins, cache, lease)?;
                *max_need = (*max_need).max(held.saturating_add(est.peak));
                let _ = rt.preview(|e| ed.render_view(e, &NoMonitor))?;
                lease.settle(ed.cache_mut())?;
                Ok(())
            };

            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            let wf = f64::from(bw.max(64));
            let hf = f64::from(bh.max(64));
            let sz: u16 = if bw >= 2000 { 96 } else { 24 };
            let pt = |fx: f64, fy: f64| IPoint {
                x: (fx * wf * FIXED_SCALE as f64).round() as i64,
                y: (fy * hf * FIXED_SCALE as f64).round() as i64,
            };

            // 1. 背景 image.liquify へ push ストローク追記（OpState SparseDispField 増分更新）
            let push_more = serde_json::to_value(LiquifyStroke {
                tool: LiquifyTool::Push,
                size: sz,
                hardness: 55,
                strength: 80,
                spacing: 15,
                points: FixedPointList(vec![pt(0.45, 0.45), pt(0.58, 0.50), pt(0.70, 0.55)]),
                carry_rem: 0,
                skip_first: false,
                prev_dab: None,
            })
            .unwrap();
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Commit(
                        Edit::AppendItems {
                            node: bg_liquify,
                            field: "strokes".into(),
                            items: vec![push_more],
                        },
                        CommitMode::Step,
                    ),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 2. 背景 image.liquify へ reconstruct ストローク追記
            let rec_stroke = serde_json::to_value(LiquifyStroke {
                tool: LiquifyTool::Reconstruct,
                size: sz,
                hardness: 50,
                strength: 60,
                spacing: 15,
                points: FixedPointList(vec![pt(0.48, 0.46), pt(0.60, 0.51)]),
                carry_rem: 0,
                skip_first: false,
                prev_dab: None,
            })
            .unwrap();
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Commit(
                        Edit::AppendItems {
                            node: bg_liquify,
                            field: "strokes".into(),
                            items: vec![rec_stroke],
                        },
                        CommitMode::Step,
                    ),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 3. 画像レイヤーの image.transform corners を更新
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Preview(Edit::SetParam {
                        node: img_tx,
                        key: "corners".into(),
                        value: json!([[-0.04, 0.03], [1.04, -0.02], [0.97, 1.04], [0.02, 0.97]]),
                    }),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 4. 等倍（100% ズーム、段 0）表示も通して等倍 SparseDispField OpState の確保・解放を検証する
            if level > 0 {
                render_lv(&mut ed, &mut lease, &mut max_need, 0)?;
            }

            Ok(max_need)
        };

        let res = run_inner();
        let _ = rt.budget().set_reserved(0);
        let max_need = res?;
        let usage = rt.budget().usage()?;
        Ok((max_need, rt.budget().used()?, usage.reserved))
    }

    /// M24 段 7（NFR-17・E85）：小寸通し保存（`transform(expand)`＋`warp(8×8)`＋`liquify`）および
    /// 小寸レイヤーエディタ（背景 `liquify` `OpState`＋画像レイヤー `transform`＋`warp`＋`SelectionTransform`）での
    /// クローズ後予算 0 復帰（`OpState` リーク 0）と狭予算 `Limit` 安全拒否の常時スモーク。
    #[test]
    fn m24_transform_small_smoke() {
        use kura_core::edit::{EngineRuntime, RuntimeConfig};

        let bg = InputGen::Photo {
            w: 512,
            h: 384,
            seed: 241,
        }
        .generate()
        .unwrap();
        let fixed = InputGen::Noise {
            w: 200,
            h: 160,
            fmt: PixelFormat::Rgba8,
            seed: 242,
        }
        .generate()
        .unwrap();

        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(256 * MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();

        // 1. レイヤーエディタ（OpState SparseDispField 確保 → 増分追記 → クローズ後 0/0 B）
        let (max_need, used_after, reserved_after) =
            run_m24_layered_editor_flow(&rt, bg.clone(), fixed.clone(), 0).unwrap();
        assert!(max_need > 0);
        assert_eq!(used_after, 0, "エディタ終了後に予算使用量が戻っていません");
        assert_eq!(
            reserved_after, 0,
            "エディタ終了後に取り置きが解放されていません"
        );

        // 2. 通し保存経路（transform(expand) + warp(8×8) + liquify）
        let g = m24_transform_full_save_graph(512, 384);
        let plan = rt
            .bulk(|e| e.compile(&g, &BTreeMap::from([(InputId(0), bg.shape())])))
            .unwrap();
        let spec = EstimateSpec::new(TASKS as u64)
            .digests(true)
            .all_inputs(&plan, Source::Held);
        let admission = rt.admit_bulk(&plan, spec, &NoMonitor).unwrap();
        let inputs = BTreeMap::from([(
            InputId(0),
            InputValue {
                value: bg.clone(),
                source: Digest([0x78; 32]),
            },
        )]);
        let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
        assert!(!rendered.outputs.is_empty());
        drop(admission.lease);
        assert_eq!(rt.budget().used().unwrap(), 0);

        // 3. 狭予算（1 MiB）でレイヤーエディタ・通し保存とも落ちずに EngineError::Limit で安全拒否され 0/0 B へ戻る
        let tight = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let err_ed = run_m24_layered_editor_flow(&tight, bg.clone(), fixed, 0).unwrap_err();
        assert!(
            matches!(err_ed, kura_engine::EngineError::Limit(_)),
            "{err_ed:?}"
        );
        assert_eq!(tight.budget().used().unwrap(), 0);
        assert_eq!(tight.budget().usage().unwrap().reserved, 0);

        let spec_tight = EstimateSpec::new(TASKS as u64)
            .digests(true)
            .all_inputs(&plan, Source::Held);
        let err_bulk = tight.admit_bulk(&plan, spec_tight, &NoMonitor).unwrap_err();
        assert!(
            matches!(err_bulk, kura_engine::EngineError::Limit(_)),
            "{err_bulk:?}"
        );
        assert_eq!(tight.budget().used().unwrap(), 0);
    }

    /// M24 段 7：24MP 変形 4 操作（通し保存＋レイヤーエディタ＋狭予算拒否）子プロセス
    /// （`photo_24mp_m24_transform_stays_within_budget` が起動）。
    #[test]
    #[ignore = "photo_24mp_m24_transform_stays_within_budget が子プロセスとして起こす"]
    fn m24_transform_child() {
        use kura_core::edit::{EngineRuntime, RuntimeConfig};

        let (Some(stage), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
        else {
            return;
        };
        let budget_bytes: u64 = std::env::var(BUDGET_ENV)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4096 * MIB);
        if stage == "base" {
            return;
        }
        let photo_path = Path::new(&file);
        let codecs = CodecSet::pinned();
        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(TASKS),
            bulk_threads: Some(TASKS),
            budget: Some(budget_bytes),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let limits = rt.bulk(|e| e.limits().clone());
        let t0 = std::time::Instant::now();

        match stage.as_str() {
            "full-save" | "tight-save" => {
                let g = m24_transform_full_save_graph(6000, 4000);
                let (shape, _) = codecs
                    .shape_path(photo_path, "jpeg", &DecodeOptions::default(), &limits)
                    .unwrap();
                let plan = rt
                    .bulk(|e| e.compile(&g, &BTreeMap::from([(InputId(0), shape)])))
                    .unwrap();
                let file_len = std::fs::metadata(photo_path).unwrap().len();
                let png_opts = json!({ "compression": "fast" });
                let spec = EstimateSpec::new(TASKS as u64)
                    .digests(true)
                    .input(
                        InputId(0),
                        Source::Decode {
                            codecs: &codecs,
                            format: "jpeg",
                        },
                    )
                    .input_len(InputId(0), file_len)
                    .output(
                        OutputId(0),
                        Sink::Encode {
                            codecs: &codecs,
                            format: "png",
                            opts: &png_opts,
                        },
                    );
                let admit = rt.admit_bulk(&plan, spec, &NoMonitor);
                if stage == "tight-save" {
                    let err = admit.unwrap_err();
                    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                    assert_eq!(rt.budget().used().unwrap(), 0);
                    println!(
                        "{RESULT_MARK}{}",
                        json!({
                            "rejected": "Limit",
                            "used_after": rt.budget().used().unwrap(),
                            "seconds": t0.elapsed().as_secs_f64(),
                        })
                    );
                    return;
                }
                let admission = admit.expect("4 GiB 予算内で受理される");
                let est_peak = admission.estimate.peak;
                let (val, _) = codecs
                    .decode_path(
                        photo_path,
                        "jpeg",
                        &DecodeOptions::default(),
                        &limits,
                        &NoMonitor,
                    )
                    .unwrap();
                let inputs = BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: val,
                        source: Digest([0x44; 32]),
                    },
                )]);
                let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
                let (png_bytes, _) = codecs
                    .encode_bytes(&rendered.outputs[0].value, "png", &png_opts, &NoMonitor)
                    .unwrap();
                drop(admission.lease);
                assert_eq!(rt.budget().used().unwrap(), 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "est_peak": est_peak,
                        "out_bytes": png_bytes.len(),
                        "used_after": rt.budget().used().unwrap(),
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
            }
            "editor-layered" | "tight-editor" => {
                let (bg_val, _) = codecs
                    .decode_path(
                        photo_path,
                        "jpeg",
                        &DecodeOptions::default(),
                        &limits,
                        &NoMonitor,
                    )
                    .unwrap();
                let fixed_val = InputGen::Noise {
                    w: 1500,
                    h: 1000,
                    fmt: PixelFormat::Rgba8,
                    seed: 245,
                }
                .generate()
                .unwrap();
                let res = run_m24_layered_editor_flow(&rt, bg_val, fixed_val, 2);
                if stage == "tight-editor" {
                    let err = res.unwrap_err();
                    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                    assert_eq!(rt.budget().used().unwrap(), 0);
                    assert_eq!(rt.budget().usage().unwrap().reserved, 0);
                    println!(
                        "{RESULT_MARK}{}",
                        json!({
                            "rejected": "Limit",
                            "used_after": rt.budget().used().unwrap(),
                            "reserved_after": rt.budget().usage().unwrap().reserved,
                            "seconds": t0.elapsed().as_secs_f64(),
                        })
                    );
                    return;
                }
                let (max_need, used_after, reserved_after) =
                    res.expect("4 GiB 予算内で 24MP 変形レイヤーエディタが通る");
                assert_eq!(used_after, 0);
                assert_eq!(reserved_after, 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "max_need": max_need,
                        "used_after": used_after,
                        "reserved_after": reserved_after,
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
            }
            other => panic!("unknown stage: {other}"),
        }
    }

    /// M24 段 7（NFR-17・E85）：24MP 写真（6000×4000）に対する通し保存
    /// （`image.transform(expand)`＋`image.warp(8×8)`＋`image.liquify` 多ストローク）および
    /// 24MP レイヤーエディタ（背景 `image.liquify` `OpState`＋画像レイヤー `transform`＋`warp`＋`SelectionTransform`）
    /// の実測メモリフットプリントが 4 GiB 予算内かつ `見積もり × 1.25 + 4 MiB` 以下であり、
    /// クローズ後に予算使用量・取り置きとも 0 へ復帰し（`SparseDispField` リーク 0）、
    /// 狭予算 128 MiB では落ちずに `EngineError::Limit` となることを検証する。
    /// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_m24_transform_stays_within_budget -- --ignored --nocapture`
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_m24_transform_stays_within_budget() {
        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let photo = InputGen::Photo {
            w: 6000,
            h: 4000,
            seed: 44,
        }
        .generate()
        .unwrap();
        let (jpeg, _) = CodecSet::pinned()
            .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
            .unwrap();
        let src_path = dir.path().join("photo_24mp_m24.jpg");
        std::fs::write(&src_path, &jpeg).unwrap();
        drop(photo);
        drop(jpeg);

        let exe = std::env::current_exe().unwrap();
        let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
            let out = time_l()
                .arg(&exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::m24_transform_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, stage)
                .env(FILE_ENV, &src_path)
                .env(BUDGET_ENV, budget.to_string())
                .output()
                .ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let footprint = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(out.status.success(), "{stage}: {stderr}");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let got = stdout
                .lines()
                .find_map(|l| l.strip_prefix(RESULT_MARK))
                .and_then(|l| serde_json::from_str(l).ok())
                .unwrap_or_else(|| json!({}));
            Some((footprint, got))
        };

        let Some((base, _)) = run("base", 4 * GIB) else {
            eprintln!("/usr/bin/time -l が使えないため M24 24MP 実測を見送ります");
            return;
        };

        // 1. 24MP 通し保存（transform(expand) + warp(8×8) + liquify 多ストローク）
        {
            let (peak, got) = run("full-save", 4 * GIB).unwrap();
            let used = peak.saturating_sub(base);
            let est_peak = got["est_peak"].as_u64().unwrap_or(0);
            let limit = bound(est_peak);
            eprintln!(
                "24MP 変形通し保存（transform expand＋warp 8×8＋liquify 多ストローク、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB・上限 {:.1} MiB・終了後使用 {} B・{:.2} 秒",
                mib(used),
                mib(base),
                mib(est_peak),
                mib(limit),
                got["used_after"].as_u64().unwrap_or(u64::MAX),
                got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert!(used <= 4 * GIB, "full-save: {:.1} MiB > 4 GiB", mib(used));
            assert!(
                used <= limit,
                "full-save: {:.1} MiB > 見積上限 {:.1} MiB",
                mib(used),
                mib(limit)
            );
            assert_eq!(got["used_after"].as_u64(), Some(0));
        }

        // 2. 24MP レイヤーエディタ（背景 liquify OpState＋画像レイヤー transform＋warp＋SelectionTransform）
        {
            let (peak, got) = run("editor-layered", 4 * GIB).unwrap();
            let used = peak.saturating_sub(base);
            let max_need = got["max_need"].as_u64().unwrap_or(0);
            let limit = bound(max_need);
            eprintln!(
                "24MP 変形レイヤーエディタ（背景 liquify OpState＋画像レイヤー transform/warp＋SelectionTransform、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積最大 {:.1} MiB・上限 {:.1} MiB・終了後使用/取り置き {}/{} B・{:.2} 秒",
                mib(used),
                mib(base),
                mib(max_need),
                mib(limit),
                got["used_after"].as_u64().unwrap_or(u64::MAX),
                got["reserved_after"].as_u64().unwrap_or(u64::MAX),
                got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert!(
                used <= 4 * GIB,
                "editor-layered: {:.1} MiB > 4 GiB",
                mib(used)
            );
            assert!(
                used <= limit,
                "editor-layered: {:.1} MiB > 見積上限 {:.1} MiB",
                mib(used),
                mib(limit)
            );
            assert_eq!(got["used_after"].as_u64(), Some(0));
            assert_eq!(got["reserved_after"].as_u64(), Some(0));
        }

        // 3. 狭予算 128 MiB での安全拒否（通し保存・レイヤーエディタ双方）
        for (stage, label) in [
            ("tight-save", "24MP 変形通し保存 狭予算 128 MiB"),
            ("tight-editor", "24MP 変形レイヤーエディタ 狭予算 128 MiB"),
        ] {
            let (tight_peak, tight_got) = run(stage, 128 * MIB).unwrap();
            let tight_used = tight_peak.saturating_sub(base);
            eprintln!(
                "{label}: 結果 {}・ピーク {:.1} MiB・終了後使用 {} B・{:.2} 秒",
                tight_got["rejected"],
                mib(tight_used),
                tight_got["used_after"].as_u64().unwrap_or(u64::MAX),
                tight_got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert_eq!(tight_got["rejected"], "Limit");
            assert_eq!(tight_got["used_after"].as_u64(), Some(0));
        }
    }

    /// M25 段 7：常時 CI `cases()` 用の小寸図形＋レイヤー効果グラフ（単一 JPEG 入力＋角丸グラデ `outside`
    /// ストローク→4 種同時 `layer.effects`＋ベジェ複合パス破線→`layer.effects`）。
    fn m25_text_shapes_small_ci_graph(w: u32, h: u32) -> Graph {
        use kura_engine::doc::{LayerRole, Node, NodeId, NodeMeta, PortRef};
        use kura_engine::ops::layer::effects::{
            DropShadowEffect, InnerGlowEffect, LayerEffectsParams, OuterGlowEffect, StrokeEffect,
            StrokePosition, effects_pad,
        };

        let mut g = Graph::new_single();
        let mut add = |op: &str,
                       v: u16,
                       params: serde_json::Value,
                       inputs: Vec<PortRef>,
                       seed: u64,
                       role: Option<LayerRole>|
         -> NodeId {
            let id = NodeId(g.next_id);
            g.next_id += 1;
            g.nodes.push(Node {
                id,
                op: op.into(),
                v,
                params,
                inputs,
                seed,
                enabled: true,
                meta: role.map(|r| NodeMeta {
                    name: None,
                    locked: false,
                    role: Some(r),
                }),
            });
            id
        };

        let sw = f64::from(w) * 0.55;
        let sh = f64::from(h) * 0.45;
        let shape_n = add(
            "shape.render",
            1,
            json!({
                "shape": { "kind": "roundedRect", "width": sw, "height": sh, "radius": 24.0 },
                "fill": {
                    "kind": "linearGradient",
                    "start": [0.0, 0.0],
                    "end": [1.0, 1.0],
                    "stops": [
                        { "offset": 0.0, "color": [250, 200, 72, 232] },
                        { "offset": 1.0, "color": [210, 68, 128, 232] }
                    ]
                },
                "stroke": {
                    "color": [248, 248, 255, 255],
                    "width": 6.0,
                    "align": "outside",
                    "cap": "round",
                    "join": "round"
                }
            }),
            vec![],
            1,
            Some(LayerRole::Shape),
        );
        let fx_p = LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: StrokePosition::Outside,
                width: 4,
                color: [24, 30, 46, 255],
                opacity: 96,
            }),
            drop_shadow: Some(DropShadowEffect {
                enabled: true,
                offset_x: 8,
                offset_y: 10,
                blur: 12,
                spread: 3,
                color: [8, 12, 20, 255],
                opacity: 80,
            }),
            outer_glow: Some(OuterGlowEffect {
                enabled: true,
                blur: 10,
                spread: 2,
                color: [72, 196, 255, 255],
                opacity: 72,
            }),
            inner_glow: Some(InnerGlowEffect {
                enabled: true,
                blur: 8,
                choke: 2,
                color: [255, 236, 140, 255],
                opacity: 68,
            }),
            preview_pad: None,
        };
        let [pl, pt, _, _] = effects_pad(&fx_p);
        let fx_n = add(
            "layer.effects",
            1,
            serde_json::to_value(&fx_p).unwrap(),
            vec![PortRef::Node { id: shape_n }],
            2,
            None,
        );
        let blend = add(
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "composite": "over",
                "opacity": 1.0,
                "offset": {
                    "x": i64::from(w / 6) - i64::from(pl),
                    "y": i64::from(h / 6) - i64::from(pt)
                }
            }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: fx_n },
            ],
            3,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        g
    }

    /// M25 段 7：固定フォント素材＋横書き（可変軸＋補助フォールバック）＋縦書き＋大判図形＋4 種同時レイヤー効果の
    /// 複合文書（通し保存およびレイヤーエディタ共用）。
    struct M25MemDoc {
        graph: Graph,
        shape_node: kura_engine::doc::NodeId,
        shape_blend: kura_engine::doc::NodeId,
        fx_node: kura_engine::doc::NodeId,
        text_node: kura_engine::doc::NodeId,
        text_blend: kura_engine::doc::NodeId,
        shape_anchor: kura_engine::geom::IPoint,
        text_anchor: kura_engine::geom::IPoint,
    }

    fn m25_text_shapes_doc(
        w: u32,
        h: u32,
        var_hash: Digest,
        fb_hash: Digest,
        std_hash: Digest,
    ) -> M25MemDoc {
        use kura_engine::doc::{InputRole, InputSlot, LayerRole, Node, NodeId, NodeMeta, PortRef};
        use kura_engine::geom::IPoint;
        use kura_engine::ops::layer::effects::{
            DropShadowEffect, InnerGlowEffect, LayerEffectsParams, OuterGlowEffect, StrokeEffect,
            StrokePosition, effects_pad,
        };
        use kura_engine::ops::shape::render::{
            ShapeKind, ShapeRenderParams, StrokeAlign, StrokeCap, VectorStroke, shape_bounds,
        };
        use kura_engine::ops::text::render::{
            FontVariation, TextAlign, TextLayoutMode, TextRenderParams, TextStroke, WritingMode,
        };
        use kura_engine::ops::vector::{GradientStop, StrokeJoin, VectorFill};

        let mut g = Graph::new_single();
        for (idx, hash) in [var_hash, fb_hash, std_hash].into_iter().enumerate() {
            g.inputs.push(InputSlot {
                id: InputId((idx + 1) as u16),
                role: InputRole::Fixed { hash },
                decode: DecodeOptions::default(),
            });
        }
        let mut add = |op: &str,
                       v: u16,
                       params: serde_json::Value,
                       inputs: Vec<PortRef>,
                       seed: u64,
                       role: Option<LayerRole>|
         -> NodeId {
            let id = NodeId(g.next_id);
            g.next_id += 1;
            g.nodes.push(Node {
                id,
                op: op.into(),
                v,
                params,
                inputs,
                seed,
                enabled: true,
                meta: role.map(|r| NodeMeta {
                    name: None,
                    locked: false,
                    role: Some(r),
                }),
            });
            id
        };

        let scale = f64::from(w) / 6000.0;
        let large = w >= 2000;

        // 1. 大判角丸図形（グラデ塗り＋outside ストローク）→ 4 種同時 layer.effects
        let shape_p = ShapeRenderParams {
            shape: ShapeKind::RoundedRect {
                width: (2400.0 * scale).clamp(160.0, 2800.0),
                height: (1400.0 * scale).clamp(110.0, 1800.0),
                radius: (120.0 * scale).clamp(12.0, 160.0),
            },
            fill: VectorFill::LinearGradient {
                start: [0.0, 0.0],
                end: [1.0, 1.0],
                stops: vec![
                    GradientStop {
                        offset: 0.0,
                        color: [248, 192, 68, 224],
                    },
                    GradientStop {
                        offset: 1.0,
                        color: [198, 64, 138, 224],
                    },
                ],
            },
            stroke: Some(VectorStroke {
                color: [246, 248, 255, 255],
                width: (18.0 * scale).clamp(3.0, 24.0),
                align: StrokeAlign::Outside,
                cap: StrokeCap::Round,
                join: StrokeJoin::Round,
                miter_limit: 4.0,
                dash: Vec::new(),
                dash_offset: 0.0,
            }),
            scale_level: 0,
        };
        let sb = shape_bounds(&shape_p).unwrap();
        let shape_anchor = IPoint {
            x: i64::from(w / 10),
            y: i64::from(h / 2),
        };
        let shape_node = add(
            "shape.render",
            1,
            serde_json::to_value(&shape_p).unwrap(),
            vec![],
            1,
            Some(LayerRole::Shape),
        );
        let fx_p = LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: StrokePosition::Outside,
                width: if large { 14 } else { 3 },
                color: [24, 28, 42, 255],
                opacity: 96,
            }),
            drop_shadow: Some(DropShadowEffect {
                enabled: true,
                offset_x: if large { 28 } else { 6 },
                offset_y: if large { 32 } else { 8 },
                blur: if large { 36 } else { 8 },
                spread: if large { 8 } else { 2 },
                color: [8, 12, 20, 255],
                opacity: 80,
            }),
            outer_glow: Some(OuterGlowEffect {
                enabled: true,
                blur: if large { 28 } else { 6 },
                spread: if large { 6 } else { 1 },
                color: [72, 196, 255, 255],
                opacity: 72,
            }),
            inner_glow: Some(InnerGlowEffect {
                enabled: true,
                blur: if large { 22 } else { 5 },
                choke: if large { 4 } else { 1 },
                color: [255, 236, 148, 255],
                opacity: 70,
            }),
            preview_pad: None,
        };
        let [spl, spt, _, _] = effects_pad(&fx_p);
        let fx_node = add(
            "layer.effects",
            1,
            serde_json::to_value(&fx_p).unwrap(),
            vec![PortRef::Node { id: shape_node }],
            2,
            None,
        );
        let shape_blend = add(
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "composite": "over",
                "opacity": 1.0,
                "offset": {
                    "x": shape_anchor.x + sb.origin_x - i64::from(spl),
                    "y": shape_anchor.y + sb.origin_y - i64::from(spt)
                }
            }),
            vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Node { id: fx_node },
            ],
            3,
            None,
        );

        // 2. 横書き日英混在 40 字ボックス（可変フォント軸＋補助フォールバック）＋効果
        let text_anchor = IPoint {
            x: i64::from(w / 10),
            y: i64::from(h / 10),
        };
        let text_p = TextRenderParams {
            text: "日本語の文字組版と図形表現をKura 2026で見本描画★αβγ♠試作テスト！".into(),
            face_index: 0,
            fallback_face_indices: vec![0],
            font_size: (136.0 * scale).clamp(24.0, 180.0),
            writing_mode: WritingMode::Horizontal,
            layout: TextLayoutMode::Box,
            box_extent: Some((2600.0 * scale).clamp(240.0, 3200.0)),
            align: TextAlign::Start,
            line_height: 1.35,
            letter_spacing: 1.0,
            underline: true,
            strikethrough: false,
            variations: vec![FontVariation {
                tag: "wght".into(),
                value: 740.0,
            }],
            fill: VectorFill::LinearGradient {
                start: [0.0, 0.0],
                end: [1.0, 1.0],
                stops: vec![
                    GradientStop {
                        offset: 0.0,
                        color: [255, 242, 196, 255],
                    },
                    GradientStop {
                        offset: 1.0,
                        color: [110, 212, 255, 255],
                    },
                ],
            },
            stroke: Some(TextStroke {
                color: [18, 22, 34, 255],
                width: (6.0 * scale).clamp(1.5, 12.0),
                join: StrokeJoin::Round,
            }),
            scale_level: 0,
        };
        let text_node = add(
            "text.render",
            1,
            serde_json::to_value(&text_p).unwrap(),
            vec![
                PortRef::Input { id: InputId(1) },
                PortRef::Input { id: InputId(2) },
            ],
            4,
            Some(LayerRole::Text),
        );
        let text_fx_p = LayerEffectsParams {
            stroke: Some(StrokeEffect {
                enabled: true,
                position: StrokePosition::Outside,
                width: if large { 10 } else { 2 },
                color: [16, 20, 32, 255],
                opacity: 95,
            }),
            drop_shadow: Some(DropShadowEffect {
                enabled: true,
                offset_x: if large { 20 } else { 4 },
                offset_y: if large { 24 } else { 5 },
                blur: if large { 24 } else { 5 },
                spread: if large { 4 } else { 1 },
                color: [6, 10, 18, 255],
                opacity: 76,
            }),
            outer_glow: None,
            inner_glow: None,
            preview_pad: None,
        };
        let [tpl, tpt, _, _] = effects_pad(&text_fx_p);
        let text_fx = add(
            "layer.effects",
            1,
            serde_json::to_value(&text_fx_p).unwrap(),
            vec![PortRef::Node { id: text_node }],
            5,
            None,
        );
        let text_blend = add(
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "composite": "over",
                "opacity": 1.0,
                "offset": {
                    "x": text_anchor.x - i64::from(tpl),
                    "y": text_anchor.y - i64::from(tpt)
                }
            }),
            vec![
                PortRef::Node { id: shape_blend },
                PortRef::Node { id: text_fx },
            ],
            6,
            None,
        );

        // 3. 縦書き文字（vrt2/vert）
        let vert_p = TextRenderParams {
            text: "「縦書き・組版（2026）」ーKura!".into(),
            face_index: 0,
            fallback_face_indices: Vec::new(),
            font_size: (120.0 * scale).clamp(20.0, 160.0),
            writing_mode: WritingMode::Vertical,
            layout: TextLayoutMode::Box,
            box_extent: Some((2200.0 * scale).clamp(200.0, 2600.0)),
            align: TextAlign::Start,
            line_height: 1.35,
            letter_spacing: 0.0,
            underline: false,
            strikethrough: false,
            variations: Vec::new(),
            fill: VectorFill::Solid {
                color: [255, 180, 120, 255],
            },
            stroke: Some(TextStroke {
                color: [20, 16, 28, 255],
                width: (4.0 * scale).clamp(1.0, 10.0),
                join: StrokeJoin::Round,
            }),
            scale_level: 0,
        };
        let vert_node = add(
            "text.render",
            1,
            serde_json::to_value(&vert_p).unwrap(),
            vec![PortRef::Input { id: InputId(3) }],
            7,
            Some(LayerRole::Text),
        );
        let out_blend = add(
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "composite": "over",
                "opacity": 1.0,
                "offset": { "x": i64::from(w * 3 / 4), "y": i64::from(h / 10) }
            }),
            vec![
                PortRef::Node { id: text_blend },
                PortRef::Node { id: vert_node },
            ],
            8,
            None,
        );
        g.outputs[0].from = PortRef::Node { id: out_blend };

        M25MemDoc {
            graph: g,
            shape_node,
            shape_blend,
            fx_node,
            text_node,
            text_blend,
            shape_anchor,
            text_anchor,
        }
    }

    /// M25 段 7 共通：固定フォント＋横／縦文字＋図形＋4 種レイヤー効果文書を `EditorPath`＋`EngineRuntime` で開き、
    /// 段 `level` 初期描画 → 文字更新 → 効果 4 種更新（`effects_pad` 同期）→ 図形更新 → 等倍（100% ズーム）描画後に
    /// クローズし、予算使用量・取り置きとも 0 へ復帰することを検証する。
    fn run_m25_layered_editor_flow(
        rt: &kura_core::edit::EngineRuntime,
        bg_val: Value,
        level: u8,
    ) -> Result<(u64, u64, u64), kura_engine::EngineError> {
        use kura_engine::budget::default_reserved;
        use kura_engine::ops::layer::effects::{
            DropShadowEffect, InnerGlowEffect, LayerEffectsParams, OuterGlowEffect, StrokeEffect,
            StrokePosition, effects_pad,
        };
        use kura_engine::render::cache::FingerprintedInput;
        use kura_engine::render::estimate::EstimateSpec;
        use kura_engine::session::{Edit, NodeParamUpdate};
        use kura_engine::testing::bench::path::{EditorPath, Step};
        use kura_engine::testing::font_gen::{FontPreset, generate_font_value};

        let (bw, bh) = match &bg_val {
            Value::Image(im) => (im.px.width(), im.px.height()),
            _ => {
                return Err(kura_engine::EngineError::Internal(
                    "背景値が画像ではありません".into(),
                ));
            }
        };
        let font_var = generate_font_value(FontPreset::Variable)?;
        let font_fb = generate_font_value(FontPreset::FallbackExtra)?;
        let font_std = generate_font_value(FontPreset::Standard)?;
        let var_hash = font_var.digest()?;
        let fb_hash = font_fb.digest()?;
        let std_hash = font_std.digest()?;

        let doc = m25_text_shapes_doc(bw, bh, var_hash, fb_hash, std_hash);
        let inputs = BTreeMap::from([
            (
                InputId(0),
                FingerprintedInput::new(bg_val, Digest([0x85; 32]))?,
            ),
            (InputId(1), FingerprintedInput::new(font_var, var_hash)?),
            (InputId(2), FingerprintedInput::new(font_fb, fb_hash)?),
            (InputId(3), FingerprintedInput::new(font_std, std_hash)?),
        ]);
        let want = default_reserved(rt.budget().total());
        rt.budget().set_reserved(want)?;

        let run_inner = || -> Result<u64, kura_engine::EngineError> {
            let mut ed =
                rt.preview(|e| EditorPath::open(e, &doc.graph, inputs, want, Some(doc.text_node)))?;
            let mut lease = rt.open_cache(ed.cache_mut(), want)?;
            let mut max_need = 0u64;

            let render_lv = |ed: &mut EditorPath,
                             lease: &mut kura_engine::render::estimate::CacheLease,
                             max_need: &mut u64,
                             lv: u8|
             -> Result<(), kura_engine::EngineError> {
                rt.preview(|e| ed.plan_view(e, lv))?;
                let (plan, ins, cache) = ed.view_parts();
                let held = cache.bytes();
                let spec = EstimateSpec::new(0).all_inputs(plan, Source::Held);
                let est = rt.admit_preview(plan, spec, ins, cache, lease)?;
                *max_need = (*max_need).max(held.saturating_add(est.peak));
                let _ = rt.preview(|e| ed.render_view(e, &NoMonitor))?;
                lease.settle(ed.cache_mut())?;
                Ok(())
            };

            // 1. 段 `level` 初期表示
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 2. 文字レイヤー更新（fontSize + offset）
            let scale = f64::from(bw) / 6000.0;
            let large = bw >= 2000;
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Preview(Edit::SetMultiParams {
                        updates: vec![
                            NodeParamUpdate {
                                node: doc.text_node,
                                key: "fontSize".into(),
                                value: json!((148.0 * scale).clamp(28.0, 200.0)),
                            },
                            NodeParamUpdate {
                                node: doc.text_blend,
                                key: "offset".into(),
                                value: json!({
                                    "x": doc.text_anchor.x,
                                    "y": doc.text_anchor.y
                                }),
                            },
                        ],
                    }),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 3. 4 種同時レイヤー効果更新（effects_pad 0 ドリフト同期）
            let fx2 = LayerEffectsParams {
                stroke: Some(StrokeEffect {
                    enabled: true,
                    position: StrokePosition::Outside,
                    width: if large { 18 } else { 4 },
                    color: [240, 250, 255, 255],
                    opacity: 98,
                }),
                drop_shadow: Some(DropShadowEffect {
                    enabled: true,
                    offset_x: if large { 36 } else { 8 },
                    offset_y: if large { 40 } else { 10 },
                    blur: if large { 44 } else { 10 },
                    spread: if large { 10 } else { 2 },
                    color: [10, 14, 24, 255],
                    opacity: 82,
                }),
                outer_glow: Some(OuterGlowEffect {
                    enabled: true,
                    blur: if large { 34 } else { 8 },
                    spread: if large { 8 } else { 2 },
                    color: [96, 220, 255, 255],
                    opacity: 76,
                }),
                inner_glow: Some(InnerGlowEffect {
                    enabled: true,
                    blur: if large { 26 } else { 6 },
                    choke: if large { 6 } else { 2 },
                    color: [255, 240, 160, 255],
                    opacity: 74,
                }),
                preview_pad: None,
            };
            let [pl, pt, _, _] = effects_pad(&fx2);
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Preview(Edit::SetMultiParams {
                        updates: vec![
                            NodeParamUpdate {
                                node: doc.fx_node,
                                key: "stroke".into(),
                                value: serde_json::to_value(&fx2.stroke).unwrap(),
                            },
                            NodeParamUpdate {
                                node: doc.fx_node,
                                key: "dropShadow".into(),
                                value: serde_json::to_value(&fx2.drop_shadow).unwrap(),
                            },
                            NodeParamUpdate {
                                node: doc.fx_node,
                                key: "outerGlow".into(),
                                value: serde_json::to_value(&fx2.outer_glow).unwrap(),
                            },
                            NodeParamUpdate {
                                node: doc.fx_node,
                                key: "innerGlow".into(),
                                value: serde_json::to_value(&fx2.inner_glow).unwrap(),
                            },
                            NodeParamUpdate {
                                node: doc.shape_blend,
                                key: "offset".into(),
                                value: json!({
                                    "x": doc.shape_anchor.x - i64::from(pl),
                                    "y": doc.shape_anchor.y - i64::from(pt)
                                }),
                            },
                        ],
                    }),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 4. 図形パラメータ更新
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Preview(Edit::SetParam {
                        node: doc.shape_node,
                        key: "shape".into(),
                        value: json!({
                            "kind": "roundedRect",
                            "width": (2520.0 * scale).clamp(170.0, 2900.0),
                            "height": (1460.0 * scale).clamp(120.0, 1900.0),
                            "radius": (140.0 * scale).clamp(16.0, 180.0)
                        }),
                    }),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 5. 等倍（100% ズーム、段 0）表示まで通して解放を検証する
            if level > 0 {
                render_lv(&mut ed, &mut lease, &mut max_need, 0)?;
            }

            Ok(max_need)
        };

        let res = run_inner();
        let _ = rt.budget().set_reserved(0);
        let max_need = res?;
        let usage = rt.budget().usage()?;
        Ok((max_need, rt.budget().used()?, usage.reserved))
    }

    /// M25 段 7（NFR-17・E90）：小寸通し保存（固定フォント＋横／縦文字＋図形＋4 種同時効果）および
    /// 小寸レイヤーエディタでのクローズ後予算 0 復帰（`0 / 0 B`）と狭予算 `Limit` 安全拒否の常時スモーク。
    #[test]
    fn m25_text_shapes_small_smoke() {
        use kura_core::edit::{EngineRuntime, RuntimeConfig};
        use kura_engine::testing::font_gen::{FontPreset, generate_font_value};

        let bg = InputGen::Photo {
            w: 512,
            h: 384,
            seed: 251,
        }
        .generate()
        .unwrap();
        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(256 * MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();

        // 1. レイヤーエディタ（終了後 0/0 B）
        let (max_need, used_after, reserved_after) =
            run_m25_layered_editor_flow(&rt, bg.clone(), 0).unwrap();
        assert!(max_need > 0);
        assert_eq!(used_after, 0, "エディタ終了後に予算使用量が戻っていません");
        assert_eq!(
            reserved_after, 0,
            "エディタ終了後に取り置きが解放されていません"
        );

        // 2. 通し保存経路
        let font_var = generate_font_value(FontPreset::Variable).unwrap();
        let font_fb = generate_font_value(FontPreset::FallbackExtra).unwrap();
        let font_std = generate_font_value(FontPreset::Standard).unwrap();
        let var_hash = font_var.digest().unwrap();
        let fb_hash = font_fb.digest().unwrap();
        let std_hash = font_std.digest().unwrap();
        let doc = m25_text_shapes_doc(512, 384, var_hash, fb_hash, std_hash);
        let shapes = BTreeMap::from([
            (InputId(0), bg.shape()),
            (InputId(1), font_var.shape()),
            (InputId(2), font_fb.shape()),
            (InputId(3), font_std.shape()),
        ]);
        let plan = rt.bulk(|e| e.compile(&doc.graph, &shapes)).unwrap();
        let spec = EstimateSpec::new(TASKS as u64)
            .digests(true)
            .all_inputs(&plan, Source::Held);
        let admission = rt.admit_bulk(&plan, spec, &NoMonitor).unwrap();
        let inputs = BTreeMap::from([
            (
                InputId(0),
                InputValue {
                    value: bg.clone(),
                    source: Digest([0x86; 32]),
                },
            ),
            (
                InputId(1),
                InputValue {
                    value: font_var,
                    source: var_hash,
                },
            ),
            (
                InputId(2),
                InputValue {
                    value: font_fb,
                    source: fb_hash,
                },
            ),
            (
                InputId(3),
                InputValue {
                    value: font_std,
                    source: std_hash,
                },
            ),
        ]);
        let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
        assert!(!rendered.outputs.is_empty());
        drop(admission.lease);
        assert_eq!(rt.budget().used().unwrap(), 0);

        // 3. 狭予算（1 MiB）でレイヤーエディタ・通し保存とも落ちずに EngineError::Limit で安全拒否され 0/0 B へ戻る
        let tight = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let err_ed = run_m25_layered_editor_flow(&tight, bg, 0).unwrap_err();
        assert!(
            matches!(err_ed, kura_engine::EngineError::Limit(_)),
            "{err_ed:?}"
        );
        assert_eq!(tight.budget().used().unwrap(), 0);
        assert_eq!(tight.budget().usage().unwrap().reserved, 0);

        let spec_tight = EstimateSpec::new(TASKS as u64)
            .digests(true)
            .all_inputs(&plan, Source::Held);
        let err_bulk = tight.admit_bulk(&plan, spec_tight, &NoMonitor).unwrap_err();
        assert!(
            matches!(err_bulk, kura_engine::EngineError::Limit(_)),
            "{err_bulk:?}"
        );
        assert_eq!(tight.budget().used().unwrap(), 0);
    }

    /// M25 段 7：24MP 文字＋図形＋4 種レイヤー効果（通し保存＋レイヤーエディタ＋狭予算拒否）子プロセス
    /// （`photo_24mp_m25_text_shapes_stays_within_budget` が起動）。
    #[test]
    #[ignore = "photo_24mp_m25_text_shapes_stays_within_budget が子プロセスとして起こす"]
    fn m25_text_shapes_child() {
        use kura_core::edit::{EngineRuntime, RuntimeConfig};
        use kura_engine::testing::font_gen::{FontPreset, generate_font_value};

        let (Some(stage), Some(file)) = (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
        else {
            return;
        };
        let budget_bytes: u64 = std::env::var(BUDGET_ENV)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4096 * MIB);
        if stage == "base" {
            return;
        }
        let photo_path = Path::new(&file);
        let codecs = CodecSet::pinned();
        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(TASKS),
            bulk_threads: Some(TASKS),
            budget: Some(budget_bytes),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let limits = rt.bulk(|e| e.limits().clone());
        let t0 = std::time::Instant::now();

        match stage.as_str() {
            "full-save" | "tight-save" => {
                let font_var = generate_font_value(FontPreset::Variable).unwrap();
                let font_fb = generate_font_value(FontPreset::FallbackExtra).unwrap();
                let font_std = generate_font_value(FontPreset::Standard).unwrap();
                let var_hash = font_var.digest().unwrap();
                let fb_hash = font_fb.digest().unwrap();
                let std_hash = font_std.digest().unwrap();
                let doc = m25_text_shapes_doc(6000, 4000, var_hash, fb_hash, std_hash);
                let (shape0, _) = codecs
                    .shape_path(photo_path, "jpeg", &DecodeOptions::default(), &limits)
                    .unwrap();
                let shapes = BTreeMap::from([
                    (InputId(0), shape0),
                    (InputId(1), font_var.shape()),
                    (InputId(2), font_fb.shape()),
                    (InputId(3), font_std.shape()),
                ]);
                let plan = rt.bulk(|e| e.compile(&doc.graph, &shapes)).unwrap();
                let file_len = std::fs::metadata(photo_path).unwrap().len();
                let png_opts = json!({ "compression": "fast" });
                let spec = EstimateSpec::new(TASKS as u64)
                    .digests(true)
                    .input(
                        InputId(0),
                        Source::Decode {
                            codecs: &codecs,
                            format: "jpeg",
                        },
                    )
                    .input_len(InputId(0), file_len)
                    .input(InputId(1), Source::Held)
                    .input(InputId(2), Source::Held)
                    .input(InputId(3), Source::Held)
                    .output(
                        OutputId(0),
                        Sink::Encode {
                            codecs: &codecs,
                            format: "png",
                            opts: &png_opts,
                        },
                    );
                let admit = rt.admit_bulk(&plan, spec, &NoMonitor);
                if stage == "tight-save" {
                    let err = admit.unwrap_err();
                    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                    assert_eq!(rt.budget().used().unwrap(), 0);
                    println!(
                        "{RESULT_MARK}{}",
                        json!({
                            "rejected": "Limit",
                            "used_after": rt.budget().used().unwrap(),
                            "seconds": t0.elapsed().as_secs_f64(),
                        })
                    );
                    return;
                }
                let admission = admit.expect("4 GiB 予算内で受理される");
                let est_peak = admission.estimate.peak;
                let (val, _) = codecs
                    .decode_path(
                        photo_path,
                        "jpeg",
                        &DecodeOptions::default(),
                        &limits,
                        &NoMonitor,
                    )
                    .unwrap();
                let inputs = BTreeMap::from([
                    (
                        InputId(0),
                        InputValue {
                            value: val,
                            source: Digest([0x45; 32]),
                        },
                    ),
                    (
                        InputId(1),
                        InputValue {
                            value: font_var,
                            source: var_hash,
                        },
                    ),
                    (
                        InputId(2),
                        InputValue {
                            value: font_fb,
                            source: fb_hash,
                        },
                    ),
                    (
                        InputId(3),
                        InputValue {
                            value: font_std,
                            source: std_hash,
                        },
                    ),
                ]);
                let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
                let (png_bytes, _) = codecs
                    .encode_bytes(&rendered.outputs[0].value, "png", &png_opts, &NoMonitor)
                    .unwrap();
                drop(admission.lease);
                assert_eq!(rt.budget().used().unwrap(), 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "est_peak": est_peak,
                        "out_bytes": png_bytes.len(),
                        "used_after": rt.budget().used().unwrap(),
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
            }
            "editor-layered" | "tight-editor" => {
                let (bg_val, _) = codecs
                    .decode_path(
                        photo_path,
                        "jpeg",
                        &DecodeOptions::default(),
                        &limits,
                        &NoMonitor,
                    )
                    .unwrap();
                let res = run_m25_layered_editor_flow(&rt, bg_val, 2);
                if stage == "tight-editor" {
                    let err = res.unwrap_err();
                    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                    assert_eq!(rt.budget().used().unwrap(), 0);
                    assert_eq!(rt.budget().usage().unwrap().reserved, 0);
                    println!(
                        "{RESULT_MARK}{}",
                        json!({
                            "rejected": "Limit",
                            "used_after": rt.budget().used().unwrap(),
                            "reserved_after": rt.budget().usage().unwrap().reserved,
                            "seconds": t0.elapsed().as_secs_f64(),
                        })
                    );
                    return;
                }
                let (max_need, used_after, reserved_after) =
                    res.expect("4 GiB 予算内で 24MP 文字・図形・効果レイヤーエディタが通る");
                assert_eq!(used_after, 0);
                assert_eq!(reserved_after, 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "max_need": max_need,
                        "used_after": used_after,
                        "reserved_after": reserved_after,
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
            }
            other => panic!("unknown stage: {other}"),
        }
    }

    /// M25 段 7（NFR-17・E90）：24MP 写真（6000×4000）に対する通し保存
    /// （固定フォント素材＋横／縦文字＋大判図形＋4 種同時レイヤー効果）および
    /// 24MP レイヤーエディタ（段 2 編集 3 手＋100% 等倍ズーム）の実測メモリフットプリントが
    /// 4 GiB 予算内かつ `見積もり × 1.25 + 4 MiB` 以下であり、
    /// クローズ後に予算使用量・取り置きとも 0 へ復帰し、
    /// 狭予算 128 MiB では落ちずに `EngineError::Limit` となることを検証する。
    /// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_m25_text_shapes_stays_within_budget -- --ignored --nocapture`
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_m25_text_shapes_stays_within_budget() {
        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let photo = InputGen::Photo {
            w: 6000,
            h: 4000,
            seed: 45,
        }
        .generate()
        .unwrap();
        let (jpeg, _) = CodecSet::pinned()
            .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
            .unwrap();
        let src_path = dir.path().join("photo_24mp_m25.jpg");
        std::fs::write(&src_path, &jpeg).unwrap();
        drop(photo);
        drop(jpeg);

        let exe = std::env::current_exe().unwrap();
        let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
            let out = time_l()
                .arg(&exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::m25_text_shapes_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, stage)
                .env(FILE_ENV, &src_path)
                .env(BUDGET_ENV, budget.to_string())
                .output()
                .ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let footprint = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(out.status.success(), "{stage}: {stderr}");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let got = stdout
                .lines()
                .find_map(|l| l.strip_prefix(RESULT_MARK))
                .and_then(|l| serde_json::from_str(l).ok())
                .unwrap_or_else(|| json!({}));
            Some((footprint, got))
        };

        let Some((base, _)) = run("base", 4 * GIB) else {
            eprintln!("/usr/bin/time -l が使えないため M25 24MP 実測を見送ります");
            return;
        };

        // 1. 24MP 通し保存（固定フォント＋横／縦文字＋大判図形＋4 種同時レイヤー効果）
        {
            let (peak, got) = run("full-save", 4 * GIB).unwrap();
            let used = peak.saturating_sub(base);
            let est_peak = got["est_peak"].as_u64().unwrap_or(0);
            let limit = bound(est_peak);
            eprintln!(
                "24MP 文字・図形・効果通し保存（固定フォント＋横／縦文字＋図形＋4 効果同時、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB・上限 {:.1} MiB・終了後使用 {} B・{:.2} 秒",
                mib(used),
                mib(base),
                mib(est_peak),
                mib(limit),
                got["used_after"].as_u64().unwrap_or(u64::MAX),
                got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert!(used <= 4 * GIB, "full-save: {:.1} MiB > 4 GiB", mib(used));
            assert!(
                used <= limit,
                "full-save: {:.1} MiB > 見積上限 {:.1} MiB",
                mib(used),
                mib(limit)
            );
            assert_eq!(got["used_after"].as_u64(), Some(0));
        }

        // 2. 24MP レイヤーエディタ（段 2 編集 3 手＋100% 等倍ズーム）
        {
            let (peak, got) = run("editor-layered", 4 * GIB).unwrap();
            let used = peak.saturating_sub(base);
            let max_need = got["max_need"].as_u64().unwrap_or(0);
            let limit = bound(max_need);
            eprintln!(
                "24MP 文字・図形・効果レイヤーエディタ（段 2 編集 3 手＋等倍ズーム、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積最大 {:.1} MiB・上限 {:.1} MiB・終了後使用/取り置き {}/{} B・{:.2} 秒",
                mib(used),
                mib(base),
                mib(max_need),
                mib(limit),
                got["used_after"].as_u64().unwrap_or(u64::MAX),
                got["reserved_after"].as_u64().unwrap_or(u64::MAX),
                got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert!(
                used <= 4 * GIB,
                "editor-layered: {:.1} MiB > 4 GiB",
                mib(used)
            );
            assert!(
                used <= limit,
                "editor-layered: {:.1} MiB > 見積上限 {:.1} MiB",
                mib(used),
                mib(limit)
            );
            assert_eq!(got["used_after"].as_u64(), Some(0));
            assert_eq!(got["reserved_after"].as_u64(), Some(0));
        }

        // 3. 狭予算 128 MiB での安全拒否（通し保存・レイヤーエディタ双方）
        for (stage, label) in [
            ("tight-save", "24MP 文字・図形・効果通し保存 狭予算 128 MiB"),
            (
                "tight-editor",
                "24MP 文字・図形・効果レイヤーエディタ 狭予算 128 MiB",
            ),
        ] {
            let (tight_peak, tight_got) = run(stage, 128 * MIB).unwrap();
            let tight_used = tight_peak.saturating_sub(base);
            eprintln!(
                "{label}: 結果 {}・ピーク {:.1} MiB・終了後使用 {} B・{:.2} 秒",
                tight_got["rejected"],
                mib(tight_used),
                tight_got["used_after"].as_u64().unwrap_or(u64::MAX),
                tight_got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert_eq!(tight_got["rejected"], "Limit");
            assert_eq!(tight_got["used_after"].as_u64(), Some(0));
        }
    }

    /// M26 段 5（常時 CI `cases()` 用）：単一入力 `512×384` で非破壊背景削除グラフ
    /// （`image.blank` 透明下地＋`adjust.curves`＋`mask.shape`→`mask.paint`→`mask.refine`→`layer.blend` v2）を
    /// 組み、`/usr/bin/time -l` ピーク見積もり検証に通す。
    fn m26_ml_subject_small_ci_graph(w: u32, h: u32) -> Graph {
        use kura_engine::doc::{Node, NodeId, PortRef};
        use kura_engine::geom::IPoint;
        use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
        use kura_engine::paint::{Brush, BrushShape, PointList};

        let mut g = Graph::new_single();
        let push = |g: &mut Graph,
                    op: &str,
                    v: u16,
                    params: serde_json::Value,
                    inputs: Vec<PortRef>,
                    seed: u64|
         -> NodeId {
            let id = NodeId(g.next_id);
            g.next_id += 1;
            g.nodes.push(Node {
                id,
                op: op.into(),
                v,
                params,
                inputs,
                seed,
                enabled: true,
                meta: None,
            });
            id
        };

        let fx = 256i64;
        let wi = i64::from(w);
        let hi = i64::from(h);
        let blank = push(
            &mut g,
            "image.blank",
            1,
            json!({ "width": w, "height": h, "format": "rgba8", "color": [0, 0, 0, 0] }),
            vec![],
            1,
        );
        let curves = push(
            &mut g,
            "adjust.curves",
            1,
            json!({ "master": [[0.0, 0.0], [0.25, 0.20], [0.75, 0.82], [1.0, 1.0]] }),
            vec![PortRef::Input { id: InputId(0) }],
            2,
        );
        let m_shape = push(
            &mut g,
            "mask.shape",
            1,
            json!({
                "kind": "ellipse",
                "rect": {
                    "x": (wi / 4) * fx,
                    "y": (hi / 6) * fx,
                    "w": (wi / 2) * fx,
                    "h": (hi * 2 / 3) * fx
                },
                "antialias": true,
                "format": "gray8"
            }),
            vec![PortRef::Input { id: InputId(0) }],
            3,
        );
        let stroke = MaskPaintAction {
            mode: MaskPaintMode::Add,
            value: 255,
            brush: Brush {
                shape: BrushShape::Circle,
                size: 16,
            },
            points: PointList(vec![
                IPoint {
                    x: wi / 6,
                    y: hi / 2,
                },
                IPoint {
                    x: wi / 3,
                    y: hi / 2 + 12,
                },
            ]),
        };
        let m_paint = push(
            &mut g,
            "mask.paint",
            1,
            json!({ "actions": [serde_json::to_value(stroke).unwrap()] }),
            vec![PortRef::Node { id: m_shape }],
            4,
        );
        let m_refine = push(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 2, "feather": 6.0, "invert": false }),
            vec![PortRef::Node { id: m_paint }],
            5,
        );
        let blend = push(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 1.0,
                "offset": { "x": 0, "y": 0 },
                "composite": "over"
            }),
            vec![
                PortRef::Node { id: blank },
                PortRef::Node { id: curves },
                PortRef::Node { id: m_refine },
            ],
            6,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        g
    }

    struct M26MemDoc {
        graph: Graph,
        mask_paint: kura_engine::doc::NodeId,
        mask_refine: kura_engine::doc::NodeId,
        subj_curves: kura_engine::doc::NodeId,
        blend: kura_engine::doc::NodeId,
    }

    /// M26 段 5（小寸スモーク＆24MP 実測共通）：3 入力（主写真 `Input(0)`＋固定 ML `Gray8` マスク `Input(1)`＋
    /// 差し替え背景 `Input(2)`）の非破壊合成文書（`adjust.tone(bg)`＋`adjust.curves(subj)`＋
    /// `mask.paint(ml_mask)`→`mask.refine`→`layer.blend` v2）。
    fn m26_ml_subject_doc(w: u32, h: u32, mask_hash: Digest, repl_bg_hash: Digest) -> M26MemDoc {
        use kura_engine::doc::{InputRole, InputSlot, Node, NodeId, PortRef};
        use kura_engine::geom::IPoint;
        use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
        use kura_engine::paint::{Brush, BrushShape, PointList};

        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed { hash: mask_hash },
            decode: Default::default(),
        });
        g.inputs.push(InputSlot {
            id: InputId(2),
            role: InputRole::Fixed { hash: repl_bg_hash },
            decode: Default::default(),
        });
        let push = |g: &mut Graph,
                    op: &str,
                    v: u16,
                    params: serde_json::Value,
                    inputs: Vec<PortRef>,
                    seed: u64|
         -> NodeId {
            let id = NodeId(g.next_id);
            g.next_id += 1;
            g.nodes.push(Node {
                id,
                op: op.into(),
                v,
                params,
                inputs,
                seed,
                enabled: true,
                meta: None,
            });
            id
        };

        let wi = i64::from(w);
        let hi = i64::from(h);
        let bg_tone = push(
            &mut g,
            "adjust.tone",
            1,
            json!({ "contrast": 12.0, "highlights": -10.0, "shadows": 14.0 }),
            vec![PortRef::Input { id: InputId(2) }],
            1,
        );
        let subj_curves = push(
            &mut g,
            "adjust.curves",
            1,
            json!({ "master": [[0.0, 0.0], [0.25, 0.21], [0.75, 0.81], [1.0, 1.0]] }),
            vec![PortRef::Input { id: InputId(0) }],
            2,
        );
        let init_stroke = MaskPaintAction {
            mode: MaskPaintMode::Add,
            value: 255,
            brush: Brush {
                shape: BrushShape::Circle,
                size: if w >= 1000 { 64 } else { 12 },
            },
            points: PointList(vec![
                IPoint {
                    x: wi / 8,
                    y: hi / 2,
                },
                IPoint {
                    x: wi / 5,
                    y: hi / 2 + (hi / 40).max(2),
                },
            ]),
        };
        let mask_paint = push(
            &mut g,
            "mask.paint",
            1,
            json!({ "actions": [serde_json::to_value(init_stroke).unwrap()] }),
            vec![PortRef::Input { id: InputId(1) }],
            3,
        );
        let mask_refine = push(
            &mut g,
            "mask.refine",
            1,
            json!({ "morph": 2, "feather": 8.0, "invert": false }),
            vec![PortRef::Node { id: mask_paint }],
            4,
        );
        let blend = push(
            &mut g,
            "layer.blend",
            2,
            json!({
                "mode": "normal",
                "opacity": 1.0,
                "offset": { "x": 0, "y": 0 },
                "composite": "over"
            }),
            vec![
                PortRef::Node { id: bg_tone },
                PortRef::Node { id: subj_curves },
                PortRef::Node { id: mask_refine },
            ],
            5,
        );
        g.outputs[0].from = PortRef::Node { id: blend };
        M26MemDoc {
            graph: g,
            mask_paint,
            mask_refine,
            subj_curves,
            blend,
        }
    }

    /// M26 段 5 共通：主写真＋固定 ML マスク＋差し替え背景の 3 入力文書を `EditorPath`＋`EngineRuntime` で開き、
    /// 段 `level` 初期表示 → `mask.refine` 更新 → `mask.paint` 追記 → `adjust.curves` 更新 →
    /// `layer.blend.offset` 移動 → 等倍（100% ズーム）表示後にクローズし、`0 / 0 B` 復帰を検証する。
    fn run_m26_layered_editor_flow(
        rt: &kura_core::edit::EngineRuntime,
        photo_val: Value,
        ml_mask_val: Value,
        mask_hash: Digest,
        repl_bg_val: Value,
        repl_bg_hash: Digest,
        level: u8,
    ) -> Result<(u64, u64, u64), kura_engine::EngineError> {
        use kura_engine::budget::default_reserved;
        use kura_engine::geom::IPoint;
        use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
        use kura_engine::paint::{Brush, BrushShape, PointList};
        use kura_engine::render::cache::FingerprintedInput;
        use kura_engine::render::estimate::EstimateSpec;
        use kura_engine::session::{CommitMode, Edit, NodeParamUpdate};
        use kura_engine::testing::bench::path::{EditorPath, Step};

        let (bw, bh) = match &photo_val {
            Value::Image(im) => (im.px.width(), im.px.height()),
            _ => {
                return Err(kura_engine::EngineError::Internal(
                    "主入力値が画像ではありません".into(),
                ));
            }
        };
        let doc = m26_ml_subject_doc(bw, bh, mask_hash, repl_bg_hash);
        let inputs = BTreeMap::from([
            (
                InputId(0),
                FingerprintedInput::new(photo_val, Digest([0x96; 32]))?,
            ),
            (InputId(1), FingerprintedInput::new(ml_mask_val, mask_hash)?),
            (
                InputId(2),
                FingerprintedInput::new(repl_bg_val, repl_bg_hash)?,
            ),
        ]);
        let want = default_reserved(rt.budget().total());
        rt.budget().set_reserved(want)?;

        let run_inner = || -> Result<u64, kura_engine::EngineError> {
            let mut ed = rt.preview(|e| {
                EditorPath::open(e, &doc.graph, inputs, want, Some(doc.mask_refine))
            })?;
            let mut lease = rt.open_cache(ed.cache_mut(), want)?;
            let mut max_need = 0u64;

            let render_lv = |ed: &mut EditorPath,
                             lease: &mut kura_engine::render::estimate::CacheLease,
                             max_need: &mut u64,
                             lv: u8|
             -> Result<(), kura_engine::EngineError> {
                rt.preview(|e| ed.plan_view(e, lv))?;
                let (plan, ins, cache) = ed.view_parts();
                let held = cache.bytes();
                let spec = EstimateSpec::new(0).all_inputs(plan, Source::Held);
                let est = rt.admit_preview(plan, spec, ins, cache, lease)?;
                *max_need = (*max_need).max(held.saturating_add(est.peak));
                let _ = rt.preview(|e| ed.render_view(e, &NoMonitor))?;
                lease.settle(ed.cache_mut())?;
                Ok(())
            };

            // 1. 段 `level` 初期表示
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 2. ML マスク整え（morph + feather）
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Preview(Edit::SetMultiParams {
                        updates: vec![
                            NodeParamUpdate {
                                node: doc.mask_refine,
                                key: "morph".into(),
                                value: json!(-4),
                            },
                            NodeParamUpdate {
                                node: doc.mask_refine,
                                key: "feather".into(),
                                value: json!(16.0),
                            },
                        ],
                    }),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 3. ML マスク筆修正（mask.paint AppendItems）
            let stroke = MaskPaintAction {
                mode: MaskPaintMode::Add,
                value: 255,
                brush: Brush {
                    shape: BrushShape::Circle,
                    size: if bw >= 1000 { 64 } else { 12 },
                },
                points: PointList(vec![
                    IPoint {
                        x: i64::from(bw * 3 / 4),
                        y: i64::from(bh / 3),
                    },
                    IPoint {
                        x: i64::from(bw * 7 / 8),
                        y: i64::from(bh / 3 + 16),
                    },
                ]),
            };
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Commit(
                        Edit::AppendItems {
                            node: doc.mask_paint,
                            field: "actions".into(),
                            items: vec![serde_json::to_value(stroke).unwrap()],
                        },
                        CommitMode::Step,
                    ),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 4. 被写体側トーンカーブ調整
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Preview(Edit::SetParam {
                        node: doc.subj_curves,
                        key: "master".into(),
                        value: json!([[0.0, 0.0], [0.25, 0.16], [0.75, 0.86], [1.0, 1.0]]),
                    }),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 5. 被写体レイヤー移動
            rt.preview(|e| {
                ed.apply(
                    e,
                    Step::Preview(Edit::SetParam {
                        node: doc.blend,
                        key: "offset".into(),
                        value: json!({ "x": 32, "y": -16 }),
                    }),
                )
            })?;
            render_lv(&mut ed, &mut lease, &mut max_need, level)?;

            // 6. 等倍（100% ズーム、段 0）表示
            if level > 0 {
                render_lv(&mut ed, &mut lease, &mut max_need, 0)?;
            }

            Ok(max_need)
        };

        let res = run_inner();
        let _ = rt.budget().set_reserved(0);
        let max_need = res?;
        let usage = rt.budget().usage()?;
        Ok((max_need, rt.budget().used()?, usage.reserved))
    }

    /// 明瞭な前景被写体（陰影付き球体＋暗青グレー背景）の乗算済み `Rgba8` バッファを合成する
    /// （Apple Vision `VNGenerateForegroundInstanceMaskRequest` の 24MP 実機計測用）。
    fn synth_vision_subject_rgba(w: u32, h: u32) -> Vec<u8> {
        let wu = w as usize;
        let hu = h as usize;
        let mut img = vec![0u8; wu.saturating_mul(hu).saturating_mul(4)];
        let cx = f64::from(w) * 0.5;
        let cy = f64::from(h) * 0.5;
        let rad = f64::from(w.min(h)) * 0.25;
        let rad2 = rad * rad;
        let inv_rad = 1.0 / rad;
        let inv_h = 1.0 / f64::from(h);
        for y in 0..hu {
            let yf = y as f64;
            let dy = yf - cy;
            let dy2 = dy * dy;
            let t = yf * inv_h;
            let bg_r = (24.0 + 18.0 * t) as u8;
            let bg_g = (32.0 + 22.0 * t) as u8;
            let bg_b = (44.0 + 26.0 * t) as u8;
            let row = &mut img[y * wu * 4..(y + 1) * wu * 4];
            if dy2 > rad2 {
                for px in row.as_chunks_mut::<4>().0 {
                    px[0] = bg_r;
                    px[1] = bg_g;
                    px[2] = bg_b;
                    px[3] = 255;
                }
                continue;
            }
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let dx = x as f64 - cx;
                let d2 = dx * dx + dy2;
                if d2 <= rad2 {
                    let z = (rad2 - d2).sqrt() * inv_rad;
                    let lx =
                        (-0.4 * (dx * inv_rad) - 0.5 * (dy * inv_rad) + 0.75 * z).clamp(0.15, 1.0);
                    px[0] = (245.0 * lx) as u8;
                    px[1] = (120.0 * lx) as u8;
                    px[2] = (55.0 * lx) as u8;
                    px[3] = 255;
                } else {
                    px[0] = bg_r;
                    px[1] = bg_g;
                    px[2] = bg_b;
                    px[3] = 255;
                }
            }
        }
        img
    }

    /// 隣にある `kura-devtools` 実行ファイル（`--kura-ml-worker` 働き手）のパスを返す。
    fn ml_worker_devtools_bin() -> Option<std::path::PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let bin = exe.parent()?.parent()?.join("kura-devtools");
        bin.is_file().then_some(bin)
    }

    /// M26 段 5（NFR-17・E94）：小寸 3 入力（主写真＋固定 ML `Gray8` マスク＋差し替え背景）の
    /// レイヤーエディタ・通し保存・終了後 `0 / 0 B` 復帰・狭予算 `1 MiB` `EngineError::Limit` 安全拒否の常時スモーク。
    #[test]
    fn m26_ml_subject_small_smoke() {
        use kura_core::edit::{EngineRuntime, RuntimeConfig};

        let photo = InputGen::Photo {
            w: 512,
            h: 384,
            seed: 261,
        }
        .generate()
        .unwrap();
        let (ml_mask, mask_hash) = crate::bench_edit::ml::synth_ml_subject_mask(512, 384).unwrap();
        let repl_bg = InputGen::Photo {
            w: 512,
            h: 384,
            seed: 262,
        }
        .generate()
        .unwrap();
        let repl_bg_hash = repl_bg.digest().unwrap();

        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(256 * MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();

        // 1. レイヤーエディタ（終了後 0 / 0 B）
        let (max_need, used_after, reserved_after) = run_m26_layered_editor_flow(
            &rt,
            photo.clone(),
            ml_mask.clone(),
            mask_hash,
            repl_bg.clone(),
            repl_bg_hash,
            0,
        )
        .unwrap();
        assert!(max_need > 0);
        assert_eq!(used_after, 0, "エディタ終了後に予算使用量が戻っていません");
        assert_eq!(
            reserved_after, 0,
            "エディタ終了後に取り置きが解放されていません"
        );

        // 2. 通し保存経路
        let doc = m26_ml_subject_doc(512, 384, mask_hash, repl_bg_hash);
        let shapes = BTreeMap::from([
            (InputId(0), photo.shape()),
            (InputId(1), ml_mask.shape()),
            (InputId(2), repl_bg.shape()),
        ]);
        let plan = rt.bulk(|e| e.compile(&doc.graph, &shapes)).unwrap();
        let spec = EstimateSpec::new(TASKS as u64)
            .digests(true)
            .all_inputs(&plan, Source::Held);
        let admission = rt.admit_bulk(&plan, spec, &NoMonitor).unwrap();
        let inputs = BTreeMap::from([
            (
                InputId(0),
                InputValue {
                    value: photo.clone(),
                    source: Digest([0x97; 32]),
                },
            ),
            (
                InputId(1),
                InputValue {
                    value: ml_mask.clone(),
                    source: mask_hash,
                },
            ),
            (
                InputId(2),
                InputValue {
                    value: repl_bg.clone(),
                    source: repl_bg_hash,
                },
            ),
        ]);
        let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
        assert!(!rendered.outputs.is_empty());
        drop(admission.lease);
        assert_eq!(rt.budget().used().unwrap(), 0);

        // 3. 狭予算（1 MiB）でレイヤーエディタ・通し保存とも落ちずに EngineError::Limit で安全拒否され 0 / 0 B へ戻る
        let tight = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(2),
            bulk_threads: Some(TASKS),
            budget: Some(MIB),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let err_ed = run_m26_layered_editor_flow(
            &tight,
            photo,
            ml_mask,
            mask_hash,
            repl_bg,
            repl_bg_hash,
            0,
        )
        .unwrap_err();
        assert!(
            matches!(err_ed, kura_engine::EngineError::Limit(_)),
            "{err_ed:?}"
        );
        assert_eq!(tight.budget().used().unwrap(), 0);
        assert_eq!(tight.budget().usage().unwrap().reserved, 0);

        let spec_tight = EstimateSpec::new(TASKS as u64)
            .digests(true)
            .all_inputs(&plan, Source::Held);
        let err_bulk = tight.admit_bulk(&plan, spec_tight, &NoMonitor).unwrap_err();
        assert!(
            matches!(err_bulk, kura_engine::EngineError::Limit(_)),
            "{err_bulk:?}"
        );
        assert_eq!(tight.budget().used().unwrap(), 0);
    }

    /// M26 段 5：24MP ML マスク付き合成（通し保存・レイヤーエディタ・狭予算拒否・実機 Apple Vision 働き手）
    /// 子プロセス（`photo_24mp_m26_ml_subject_stays_within_budget` が起動）。
    #[test]
    #[ignore = "photo_24mp_m26_ml_subject_stays_within_budget が子プロセスとして起こす"]
    fn m26_ml_subject_child() {
        use kura_core::edit::{EngineRuntime, RuntimeConfig};
        use kura_core::ml_worker::{
            MlColorSpace, MlGenerator, MlMaskOutcome, MlMaskProvider, MlMaskRequest,
            ProcessMlMaskProvider, WORKER_ARG, WorkerCommand,
        };

        let (Some(stage), Some(dir_os)) =
            (std::env::var(CASE_ENV).ok(), std::env::var_os(FILE_ENV))
        else {
            return;
        };
        let budget_bytes: u64 = std::env::var(BUDGET_ENV)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4096 * MIB);
        if stage == "base" {
            return;
        }
        let dir = Path::new(&dir_os);
        let photo_path = dir.join("photo_24mp.jpg");
        let mask_path = dir.join("ml_mask_24mp.png");
        let repl_path = dir.join("repl_bg_24mp.jpg");
        let codecs = CodecSet::pinned();
        let rt = EngineRuntime::new(&RuntimeConfig {
            preview_threads: Some(TASKS),
            bulk_threads: Some(TASKS),
            budget: Some(budget_bytes),
            ..RuntimeConfig::default()
        })
        .unwrap();
        let limits = rt.bulk(|e| e.limits().clone());
        let t0 = std::time::Instant::now();

        match stage.as_str() {
            "full-save" | "tight-save" => {
                let mask_hash =
                    Digest(*blake3::hash(&std::fs::read(&mask_path).unwrap()).as_bytes());
                let repl_hash =
                    Digest(*blake3::hash(&std::fs::read(&repl_path).unwrap()).as_bytes());
                let doc = m26_ml_subject_doc(6000, 4000, mask_hash, repl_hash);
                let files: [(InputId, &Path, &str); 3] = [
                    (InputId(0), &photo_path, "jpeg"),
                    (InputId(1), &mask_path, "png"),
                    (InputId(2), &repl_path, "jpeg"),
                ];
                let mut shapes = BTreeMap::new();
                let mut spec = EstimateSpec::new(TASKS as u64).digests(true);
                for &(id, path, fmt) in &files {
                    let (shape, _) = codecs
                        .shape_path(path, fmt, &DecodeOptions::default(), &limits)
                        .unwrap();
                    shapes.insert(id, shape);
                    let len = std::fs::metadata(path).unwrap().len();
                    spec = spec
                        .input(
                            id,
                            Source::Decode {
                                codecs: &codecs,
                                format: fmt,
                            },
                        )
                        .input_len(id, len);
                }
                let png_opts = json!({ "compression": "fast" });
                let spec = spec.output(
                    OutputId(0),
                    Sink::Encode {
                        codecs: &codecs,
                        format: "png",
                        opts: &png_opts,
                    },
                );
                let plan = rt.bulk(|e| e.compile(&doc.graph, &shapes)).unwrap();
                let admit = rt.admit_bulk(&plan, spec, &NoMonitor);
                if stage == "tight-save" {
                    let err = admit.unwrap_err();
                    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                    assert_eq!(rt.budget().used().unwrap(), 0);
                    println!(
                        "{RESULT_MARK}{}",
                        json!({
                            "rejected": "Limit",
                            "used_after": rt.budget().used().unwrap(),
                            "seconds": t0.elapsed().as_secs_f64(),
                        })
                    );
                    return;
                }
                let admission = admit.expect("4 GiB 予算内で受理される");
                let est_peak = admission.estimate.peak;
                let mut inputs = BTreeMap::new();
                let sources = [Digest([0x96; 32]), mask_hash, repl_hash];
                for (&(id, path, fmt), src) in files.iter().zip(sources) {
                    let (val, _) = codecs
                        .decode_path(path, fmt, &DecodeOptions::default(), &limits, &NoMonitor)
                        .unwrap();
                    inputs.insert(
                        id,
                        InputValue {
                            value: val,
                            source: src,
                        },
                    );
                }
                let rendered = rt.bulk(|e| e.render(&plan, &inputs, &NoMonitor)).unwrap();
                let (png_bytes, _) = codecs
                    .encode_bytes(&rendered.outputs[0].value, "png", &png_opts, &NoMonitor)
                    .unwrap();
                drop(admission.lease);
                assert_eq!(rt.budget().used().unwrap(), 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "est_peak": est_peak,
                        "out_bytes": png_bytes.len(),
                        "used_after": rt.budget().used().unwrap(),
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
            }
            "editor-layered" | "tight-editor" => {
                let (photo_val, _) = codecs
                    .decode_path(
                        &photo_path,
                        "jpeg",
                        &DecodeOptions::default(),
                        &limits,
                        &NoMonitor,
                    )
                    .unwrap();
                let (mask_val, _) = codecs
                    .decode_path(
                        &mask_path,
                        "png",
                        &DecodeOptions::default(),
                        &limits,
                        &NoMonitor,
                    )
                    .unwrap();
                let (repl_val, _) = codecs
                    .decode_path(
                        &repl_path,
                        "jpeg",
                        &DecodeOptions::default(),
                        &limits,
                        &NoMonitor,
                    )
                    .unwrap();
                let mask_hash = mask_val.digest().unwrap();
                let repl_hash = repl_val.digest().unwrap();
                let res = run_m26_layered_editor_flow(
                    &rt, photo_val, mask_val, mask_hash, repl_val, repl_hash, 2,
                );
                if stage == "tight-editor" {
                    let err = res.unwrap_err();
                    assert!(matches!(err, kura_engine::EngineError::Limit(_)), "{err:?}");
                    assert_eq!(rt.budget().used().unwrap(), 0);
                    assert_eq!(rt.budget().usage().unwrap().reserved, 0);
                    println!(
                        "{RESULT_MARK}{}",
                        json!({
                            "rejected": "Limit",
                            "used_after": rt.budget().used().unwrap(),
                            "reserved_after": rt.budget().usage().unwrap().reserved,
                            "seconds": t0.elapsed().as_secs_f64(),
                        })
                    );
                    return;
                }
                let (max_need, used_after, reserved_after) =
                    res.expect("4 GiB 予算内で 24MP ML レイヤーエディタが通る");
                assert_eq!(used_after, 0);
                assert_eq!(reserved_after, 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "max_need": max_need,
                        "used_after": used_after,
                        "reserved_after": reserved_after,
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
            }
            "vision-worker" => {
                let worker_bin = ml_worker_devtools_bin().expect(
                    "target/release/kura-devtools が見つかりません（先に cargo build --release -p kura-devtools を実行してください）",
                );
                let staging_dir = dir.join("ml_staging");
                std::fs::create_dir_all(&staging_dir).unwrap();
                let provider =
                    ProcessMlMaskProvider::new(WorkerCommand::new(worker_bin, [WORKER_ARG]));
                let (w, h) = (6000u32, 4000u32);
                let rgba_template = synth_vision_subject_rgba(w, h);

                let mut fg_runs = Vec::new();
                let mut os_version = String::new();
                let mut compute_device = String::new();
                let mut fg_png_bytes = 0usize;
                let mut fg_nonzero = 0u64;
                for run_idx in 0..3usize {
                    let req = MlMaskRequest {
                        generator: MlGenerator::Foreground,
                        color_space: MlColorSpace::DisplayP3,
                        width: w,
                        height: h,
                        rgba_premultiplied: rgba_template.clone(),
                        staging_dir: staging_dir.clone(),
                    };
                    let start = std::time::Instant::now();
                    let outcome = provider.generate_mask(req, &NoMonitor).unwrap();
                    let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
                    let MlMaskOutcome::Generated(generated) = outcome else {
                        panic!("24MP 前景球体で vision.foreground/1 が Empty を返しました");
                    };
                    assert_eq!((generated.width, generated.height), (w, h));
                    assert!(generated.non_zero_pixels > 0);
                    if run_idx == 0 {
                        // 初回のみ Gray8 PNG をデコードして中心前景・四隅背景を検証
                        let (mask_val, _) = codecs
                            .decode(
                                &mut std::io::Cursor::new(&generated.png_bytes),
                                "png",
                                &DecodeOptions::default(),
                                &limits,
                                &NoMonitor,
                            )
                            .unwrap();
                        let Value::Image(im) = mask_val else {
                            panic!("マスク PNG が画像ではありません");
                        };
                        assert_eq!(im.px.format(), PixelFormat::Gray8);
                        assert_eq!((im.px.width(), im.px.height()), (w, h));
                        let rows = im.px.to_rows().unwrap();
                        let center = rows[((h / 2) * w + (w / 2)) as usize];
                        let corner = rows[0];
                        assert!(
                            center >= 128 && corner <= 64,
                            "24MP Vision マスクの内外不一致: center={center}, corner={corner}"
                        );
                        os_version = generated.os_version.clone();
                        compute_device = generated.compute_device.clone();
                        fg_png_bytes = generated.png_bytes.len();
                        fg_nonzero = generated.non_zero_pixels;
                    }
                    assert_eq!(
                        std::fs::read_dir(&staging_dir).unwrap().count(),
                        0,
                        "vision.foreground/1 実行後に staging/ml-* が残っています"
                    );
                    fg_runs.push(json!({
                        "wall_ms": wall_ms,
                        "child_ms": generated.elapsed_ms,
                    }));
                }

                let mut person_runs = Vec::new();
                for _ in 0..2usize {
                    let req = MlMaskRequest {
                        generator: MlGenerator::Person,
                        color_space: MlColorSpace::Srgb,
                        width: w,
                        height: h,
                        rgba_premultiplied: rgba_template.clone(),
                        staging_dir: staging_dir.clone(),
                    };
                    let start = std::time::Instant::now();
                    let outcome = provider.generate_mask(req, &NoMonitor).unwrap();
                    let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
                    assert_eq!(
                        std::fs::read_dir(&staging_dir).unwrap().count(),
                        0,
                        "vision.person/1 実行後に staging/ml-* が残っています"
                    );
                    let (status, child_ms) = match outcome {
                        MlMaskOutcome::Generated(g) => ("generated", Some(g.elapsed_ms)),
                        MlMaskOutcome::Empty => ("empty", None),
                    };
                    person_runs.push(json!({
                        "status": status,
                        "wall_ms": wall_ms,
                        "child_ms": child_ms,
                    }));
                }
                drop(rgba_template);
                assert!(!provider.is_busy());
                assert_eq!(rt.budget().used().unwrap(), 0);
                println!(
                    "{RESULT_MARK}{}",
                    json!({
                        "os_version": os_version,
                        "compute_device": compute_device,
                        "fg_png_bytes": fg_png_bytes,
                        "fg_nonzero": fg_nonzero,
                        "fg_runs": fg_runs,
                        "person_runs": person_runs,
                        "staging_leftovers": std::fs::read_dir(&staging_dir).unwrap().count(),
                        "used_after": rt.budget().used().unwrap(),
                        "seconds": t0.elapsed().as_secs_f64(),
                    })
                );
            }
            other => panic!("unknown stage: {other}"),
        }
    }

    /// M26 段 5（NFR-17・E94）：24MP 写真（6000×4000）＋固定 ML `Gray8` マスク＋差し替え背景の
    /// 通し保存・レイヤーエディタ・狭予算 128 MiB 拒否および Apple Vision `--kura-ml-worker` 実機 24MP 推論の
    /// レイテンシ・子プロセス終了後 OS メモリ返却を `/usr/bin/time -l` で実測する。
    /// `MallocSpaceEfficient=1 cargo test --release -p kura-devtools mem_smoke::tests::photo_24mp_m26_ml_subject_stays_within_budget -- --ignored --nocapture`
    #[test]
    #[ignore = "重い（--release で --ignored を付けて回す）"]
    fn photo_24mp_m26_ml_subject_stays_within_budget() {
        const GIB: u64 = 1 << 30;
        let dir = tempfile::tempdir().unwrap();
        let codecs = CodecSet::pinned();

        // 24MP 入力 3 点を用意（主写真 JPEG・ML 固定マスク PNG・差し替え背景 JPEG）
        {
            let photo = InputGen::Photo {
                w: 6000,
                h: 4000,
                seed: 56,
            }
            .generate()
            .unwrap();
            let (jpeg, _) = codecs
                .encode_bytes(&photo, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
                .unwrap();
            std::fs::write(dir.path().join("photo_24mp.jpg"), &jpeg).unwrap();
        }
        {
            let (mask_val, _) = crate::bench_edit::ml::synth_ml_subject_mask(6000, 4000).unwrap();
            let (png, _) = codecs
                .encode_bytes(
                    &mask_val,
                    "png",
                    &json!({ "compression": "fast" }),
                    &NoMonitor,
                )
                .unwrap();
            std::fs::write(dir.path().join("ml_mask_24mp.png"), &png).unwrap();
        }
        {
            let repl = InputGen::Photo {
                w: 6000,
                h: 4000,
                seed: 57,
            }
            .generate()
            .unwrap();
            let (jpeg, _) = codecs
                .encode_bytes(&repl, "jpeg", &json!({ "quality": 90 }), &NoMonitor)
                .unwrap();
            std::fs::write(dir.path().join("repl_bg_24mp.jpg"), &jpeg).unwrap();
        }

        let exe = std::env::current_exe().unwrap();
        let run = |stage: &str, budget: u64| -> Option<(u64, serde_json::Value)> {
            let out = time_l()
                .arg(&exe)
                .args([
                    "--exact",
                    "mem_smoke::tests::m26_ml_subject_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(CASE_ENV, stage)
                .env(FILE_ENV, dir.path())
                .env(BUDGET_ENV, budget.to_string())
                .output()
                .ok()?;
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            let footprint = stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())?;
            assert!(out.status.success(), "{stage}: {stderr}");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let got = stdout
                .lines()
                .find_map(|l| l.strip_prefix(RESULT_MARK))
                .and_then(|l| serde_json::from_str(l).ok())
                .unwrap_or_else(|| json!({}));
            Some((footprint, got))
        };

        let Some((base, _)) = run("base", 4 * GIB) else {
            eprintln!("/usr/bin/time -l が使えないため M26 24MP 実測を見送ります");
            return;
        };

        // 1. 24MP 通し保存（主写真＋固定 ML Gray8 マスク＋差し替え背景 → PNG）
        {
            let (peak, got) = run("full-save", 4 * GIB).unwrap();
            let used = peak.saturating_sub(base);
            let est_peak = got["est_peak"].as_u64().unwrap_or(0);
            let limit = bound(est_peak);
            eprintln!(
                "24MP ML マスク通し保存（主写真＋固定 ML マスク＋差し替え背景→PNG、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積 {:.1} MiB・上限 {:.1} MiB・終了後使用 {} B・{:.2} 秒",
                mib(used),
                mib(base),
                mib(est_peak),
                mib(limit),
                got["used_after"].as_u64().unwrap_or(u64::MAX),
                got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert!(used <= 4 * GIB, "full-save: {:.1} MiB > 4 GiB", mib(used));
            assert!(
                used <= limit,
                "full-save: {:.1} MiB > 見積上限 {:.1} MiB",
                mib(used),
                mib(limit)
            );
            assert_eq!(got["used_after"].as_u64(), Some(0));
        }

        // 2. 24MP レイヤーエディタ（段 2 編集 4 手＋100% 等倍ズーム）
        {
            let (peak, got) = run("editor-layered", 4 * GIB).unwrap();
            let used = peak.saturating_sub(base);
            let max_need = got["max_need"].as_u64().unwrap_or(0);
            let limit = bound(max_need);
            eprintln!(
                "24MP ML マスクレイヤーエディタ（段 2 編集 4 手＋等倍ズーム、予算 4 GiB）: 通し {:.1} MiB（基準 {:.1} MiB）・見積最大 {:.1} MiB・上限 {:.1} MiB・終了後使用/取り置き {}/{} B・{:.2} 秒",
                mib(used),
                mib(base),
                mib(max_need),
                mib(limit),
                got["used_after"].as_u64().unwrap_or(u64::MAX),
                got["reserved_after"].as_u64().unwrap_or(u64::MAX),
                got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert!(
                used <= 4 * GIB,
                "editor-layered: {:.1} MiB > 4 GiB",
                mib(used)
            );
            assert!(
                used <= limit,
                "editor-layered: {:.1} MiB > 見積上限 {:.1} MiB",
                mib(used),
                mib(limit)
            );
            assert_eq!(got["used_after"].as_u64(), Some(0));
            assert_eq!(got["reserved_after"].as_u64(), Some(0));
        }

        // 3. 狭予算 128 MiB での安全拒否（通し保存・レイヤーエディタ双方）
        for (stage, label) in [
            ("tight-save", "24MP ML マスク通し保存 狭予算 128 MiB"),
            (
                "tight-editor",
                "24MP ML マスクレイヤーエディタ 狭予算 128 MiB",
            ),
        ] {
            let (tight_peak, tight_got) = run(stage, 128 * MIB).unwrap();
            let tight_used = tight_peak.saturating_sub(base);
            eprintln!(
                "{label}: 結果 {}・ピーク {:.1} MiB・終了後使用 {} B・{:.2} 秒",
                tight_got["rejected"],
                mib(tight_used),
                tight_got["used_after"].as_u64().unwrap_or(u64::MAX),
                tight_got["seconds"].as_f64().unwrap_or(0.0),
            );
            assert_eq!(tight_got["rejected"], "Limit");
            assert_eq!(tight_got["used_after"].as_u64(), Some(0));
        }

        // 4. Apple Vision `--kura-ml-worker` 実機 24MP 推論（レイテンシ・親プロセス隔離・子終了後 OS 返却）
        #[cfg(target_os = "macos")]
        {
            let (parent_peak, got) = run("vision-worker", 4 * GIB).unwrap();
            let parent_used = parent_peak.saturating_sub(base);

            // 子プロセス単体（`--kura-ml-worker`）の Vision/ANE/Metal ピークも `/usr/bin/time -l` で直接計測
            let worker_bin = ml_worker_devtools_bin().expect("kura-devtools バイナリが必要");
            let single_dir = dir.path().join("single_worker");
            std::fs::create_dir_all(&single_dir).unwrap();
            let in_raw = single_dir.join("in.raw");
            let out_png = single_dir.join("out.png");
            std::fs::write(&in_raw, synth_vision_subject_rgba(6000, 4000)).unwrap();
            let stamp = kura_core::ml_worker::build_stamp();
            let req = kura_core::ml_worker::wire::RequestHead {
                protocol: kura_core::ml_worker::wire::PROTOCOL_VERSION,
                stamp,
                generator: kura_core::ml_worker::MlGenerator::Foreground
                    .as_str()
                    .into(),
                params: json!({}),
                width: 6000,
                height: 4000,
                color_space: kura_core::ml_worker::MlColorSpace::DisplayP3,
                input_path: in_raw.to_string_lossy().into_owned(),
                output_path: out_png.to_string_lossy().into_owned(),
                deadline_ms: 30_000,
            };
            let mut req_bytes = Vec::new();
            kura_core::ml_worker::wire::write_request(&mut req_bytes, &req).unwrap();
            let mut child_cmd = time_l();
            let mut child = child_cmd
                .arg(&worker_bin)
                .arg(kura_core::ml_worker::WORKER_ARG)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            {
                use std::io::Write;
                child.stdin.take().unwrap().write_all(&req_bytes).unwrap();
            }
            let out = child.wait_with_output().unwrap();
            let worker_stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "worker failed: {worker_stderr}");
            let worker_peak: u64 = worker_stderr
                .lines()
                .find(|l| l.contains("peak memory footprint"))
                .and_then(|l| l.split_whitespace().next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            assert!(out_png.is_file());

            eprintln!(
                "24MP Apple Vision `--kura-ml-worker` 実機計測（{} / {}）:\n  \
                 親プロセス増分ピーク {:.1} MiB（基準 {:.1} MiB、Vision 非ロード）・子プロセス単体ピーク {:.1} MiB（終了時に 100% OS 返却）\n  \
                 foreground 出力 PNG {} B（非ゼロ {} px）・staging 残留 {} 件・終了後予算 {} B\n  \
                 vision.foreground/1: {}\n  \
                 vision.person/1: {}",
                got["os_version"].as_str().unwrap_or(""),
                got["compute_device"].as_str().unwrap_or(""),
                mib(parent_used),
                mib(base),
                mib(worker_peak),
                got["fg_png_bytes"].as_u64().unwrap_or(0),
                got["fg_nonzero"].as_u64().unwrap_or(0),
                got["staging_leftovers"].as_u64().unwrap_or(u64::MAX),
                got["used_after"].as_u64().unwrap_or(u64::MAX),
                got["fg_runs"],
                got["person_runs"],
            );
            assert_eq!(got["staging_leftovers"].as_u64(), Some(0));
            assert_eq!(got["used_after"].as_u64(), Some(0));
            assert!(
                parent_used <= 4 * GIB,
                "vision-worker 親ピーク {:.1} MiB > 4 GiB",
                mib(parent_used)
            );
        }
    }
}
