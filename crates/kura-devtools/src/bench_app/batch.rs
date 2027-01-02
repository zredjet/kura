//! `kura-devtools bench batch`：一括加工のジョブの通し（NFR-14 のアプリの経路。M14 段 8）と、エディタで同じ編集操作を保存した結果との
//! バイト列の照合（E4 のアプリの経路。M14 の完了条件）。
//!
//! ```text
//! kura-devtools bench batch --work <dir> [--items 1000] [--bulk-threads 3] [--threads 4,16] [--runs 3] [--e4 20] [--quick]
//!                           [--audio | --adjust | --mask | --transform | --text-shapes] [--json <file>] [--markdown <file|->] [--keep]
//! ```
//!
//! - 入力：ドット絵の PNG（`sprite_batch(N, 1)`。M10 の bench edit の NFR-14 と同じ画像・同じ PNG の設定 `bulk_png`）を `--work`
//!   の下に書き、回 × スレッドの数ごとに新しいライブラリ（`BenchFactory`：アプリのコーデックセット・アプリと同じ耐久
//!   `MacDurability`・一括のプールをその数）にアプリと同じ取り込みのジョブで入れ、後のジョブ（サムネイル・解析）が動き
//!   終えるまで待つ。レシピ「トリム・4 倍」（`bulk_doc`：`image.trim_alpha` → `image.resize` 最近傍 4 倍。形式は元と同じ）を
//!   アプリの「レシピとして保存」と同じ表に入れる（`recipes::insert`）。
//! - 1 つのライブラリで：まず別のレシピ（反転）の別名の一括（慣らし。元を変えず、出力が判定の上書きの出力と重ならない。
//!   測らない）、後のジョブが終わってから上書きの一括（判定）を回す。同じレシピの別名は、上書きの出力と同じ内容のコピーを
//!   作って上書きを「同じ内容」（existing）にしてしまうので、もう 1 つの新しいライブラリで測る（記録）。
//!   測るのは `start_batch` の直前から一括のジョブの終わりの通知（`JobEvent` の Done）まで（投入する・待ち行列・行を読む・
//!   元を読む・描く・書く・1 件ずつの fsync・区切りの F_FULLFSYNC・まとまりのコミット・後のジョブを投入する。利用者の決定 1）。
//!   後のジョブが動き終えるまでの時間は別の行（記録）。どの行も saved になったことを確認する（違えば失敗で終わる）。
//! - 判定（NFR-14）：判定のスレッドの数の上書きの通しの、回をまたいだ最大 ≤ 5 秒（M10 と同じく慣らし 1 回のあと 3 回の最大）。
//! - E4（利用者の決定 2）：判定のスレッドの数の最後の回の上書きのあと、`--e4` 件（等間隔）の元だけを新しいライブラリに入れ、
//!   エディタ（`editor::open` → 同じ文書を `Edit::Replace` → `editor::save` の上書き）で保存して、ヘッドのファイルのバイト列
//!   （内容のハッシュ）が一括の結果と同じことを確認する。違えば失敗で終わる。
//! - `--audio`（M18 段 6。roadmap M18 の完了条件「一括加工で 1,000 件にコンプ＋リミッターをかけられる」。ADR-248）：入力を
//!   10 秒・48 kHz ステレオ・16 ビットの WAV（件ごとにシードと 1 秒ごとの大きさの段をずらす。`bench_edit::audio::write_wav_seeded`）
//!   にし、レシピ「コンプ → リミッター」（`dyn_recipe_doc`：クリーン −24 dB・4:1 → 上限 −1 dBTP。形式は元と同じ）を適用する。
//!   慣らしは音量の別名。時間は記録だけ（目標なし）。E4 は同じ。メモリ（NFR-17）は `mem_smoke` の
//!   `batch_audio_1000_stays_within_the_budget` で見る。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kura_core::edit::batch::{
    BatchMode, BatchRequest, DEFAULT_SAVE_AS_NAME, RecipeSource, start_batch,
};
use kura_core::edit::{recipes, versions};
use kura_core::jobs::JobState;
use kura_core::library::LibrarySession;
use kura_editor_runtime::{self as editor, EditorEnv, OpenRequest, SaveMode, Step, Viewport};
use kura_engine::recipe::{Recipe, RecipeKind};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::{Graph, NoMonitor};
use kura_test_support::testing::bench::cases::{bulk_doc, bulk_png};
use kura_test_support::testing::bench::{Stats, sprite_batch};
use serde_json::{Value as J, json};

use super::report::emit;
use super::{Recorder, Report, Row, Verdict};
use crate::bench_edit::{load1, loadavg};

const USAGE: &str = "使い方: kura-devtools bench batch --work <dir> [--items 1000] [--bulk-threads 3] [--threads 4,16] \
                     [--runs 3] [--e4 20] [--quick] [--audio | --adjust | --mask | --transform | --text-shapes] [--json <file>] [--markdown <file|->] [--keep]";

/// NFR-14 の目標（ミリ秒）。
const NFR14_MS: f64 = 5000.0;

/// 一括・保存のジョブ 1 つを待つ上限。
const JOB_WAIT: Duration = Duration::from_secs(900);

/// レシピの名前（NFR-14 と同じ編集操作）。
pub(crate) const RECIPE_NAME: &str = "トリム・4 倍";

/// 慣らしのレシピの名前（判定の上書きと出力が重ならない編集操作）。
const WARMUP_NAME: &str = "反転（慣らし）";

/// 慣らしの文書：左右の反転だけ（音声は音量だけ）。
fn warmup_doc(audio: bool) -> Result<Graph, String> {
    let mut g = Graph::new_single();
    let (op, params) = if audio {
        ("audio.gain", json!({ "db": -1.0 }))
    } else {
        ("image.flip", json!({ "axis": "horizontal" }))
    };
    g.push_linear(op, 1, params, 0).map_err(|e| e.to_string())?;
    Ok(g)
}

/// 音声のレシピの名前（M18 段 6）。
pub(crate) const AUDIO_RECIPE_NAME: &str = "コンプ → リミッター";

/// 音声の入力の長さ（秒）とレート。
pub(crate) const AUDIO_SECS: u64 = 10;
const AUDIO_RATE: u32 = 48_000;

/// 音声のレシピ「コンプ → リミッター」（クリーン −24 dB・4:1 → 上限 −1 dBTP・入力の利得 6 dB。`bench edit` の
/// ダイナミクスと同じ引数）。
pub(crate) fn dyn_recipe_doc() -> Result<Graph, String> {
    use crate::bench_edit::dynamics::{compress_params, limit_params};
    let mut g = Graph::new_single();
    g.push_linear("audio.compress", 1, compress_params("clean", -24.0), 0)
        .map_err(|e| e.to_string())?;
    g.push_linear("audio.limit", 1, limit_params(-1.0), 1)
        .map_err(|e| e.to_string())?;
    Ok(g)
}

/// M19 画像調整レシピの名前（M19 段 8）。
pub(crate) const ADJUST_RECIPE_NAME: &str = "M19 写真調整・効果・回転・自動補正";

/// M19 画像調整のレシピ（自動レベル → 自動 WB → 露光 → トーン → カーブ → 自然な彩度 → 水平補正 rotate(crop) →
/// ぼかし → ビネット → シード付き粒子。元と同じ JPEG へ保存でき、E4・自動補正の個別解析・シード付き決定性をまとめて検証する）。
pub(crate) fn adjust_recipe_doc() -> Result<Graph, String> {
    let mut g = Graph::new_single();
    for (op, params, seed) in [
        (
            "adjust.auto_levels",
            json!({ "clip": 0.5, "perChannel": false }),
            0u64,
        ),
        ("adjust.auto_white_balance", json!({ "amount": 80.0 }), 0),
        ("adjust.exposure", json!({ "ev": 0.25 }), 0),
        (
            "adjust.tone",
            json!({ "contrast": 12.0, "highlights": -10.0, "shadows": 15.0 }),
            0,
        ),
        (
            "adjust.curves",
            json!({ "master": [[0.0, 0.0], [0.25, 0.22], [0.75, 0.78], [1.0, 1.0]] }),
            0,
        ),
        ("adjust.vibrance", json!({ "vibrance": 15.0 }), 0),
        (
            "image.rotate",
            json!({ "angle": 3.5, "canvas": "crop", "filter": "lanczos3" }),
            0,
        ),
        ("filter.gaussian_blur", json!({ "radius": 1.5 }), 0),
        (
            "filter.vignette",
            json!({ "amount": -20.0, "midpoint": 50.0, "roundness": 0.0, "feather": 50.0 }),
            0,
        ),
        (
            "filter.noise",
            json!({ "amount": 8.0, "monochrome": false }),
            19,
        ),
    ] {
        g.push_linear(op, 1, params, seed)
            .map_err(|e| e.to_string())?;
    }
    Ok(g)
}

/// M19 写真入力の名前。
pub(crate) fn photo_name(i: usize) -> String {
    format!("photo-{i:04}.jpg")
}

/// M19 写真入力の JPEG を書く（件ごとにシードを変えて内容とヒストグラムを別にする）。
pub(crate) fn write_adjust_inputs(src: &Path, n: usize, quick: bool) -> Result<(), String> {
    use kura_engine::testgen::InputGen;
    use kura_test_support::testing::bench::cases::save_jpeg;
    std::fs::create_dir_all(src).map_err(|e| e.to_string())?;
    let codecs = crate::app_codecs(src);
    let (w, h) = if quick { (120, 80) } else { (640, 480) };
    let opts = save_jpeg();
    for i in 0..n {
        let v = InputGen::Photo {
            w,
            h,
            seed: 100 + i as u64,
        }
        .generate()
        .map_err(|e| e.to_string())?;
        let (bytes, _) = codecs
            .encode_bytes(&v, "jpeg", &opts, &NoMonitor)
            .map_err(|e| e.to_string())?;
        std::fs::write(src.join(photo_name(i)), bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// M21 マスク DAG レシピの名前（M21 段 7）。
pub(crate) const MASK_RECIPE_NAME: &str = "M21 色域マスク調整＋塗り＋消し";

/// M21 マスク DAG レシピ（異サイズ画像へそのまま適用できる `Origin::Free` な `mask.color_range` を用い、
/// マスク付き調整ダイヤモンド［`layer.blend`＋`adjust.exposure`＋`mask.refine`］→ `mask.fill` → `mask.erase` を通す）。
pub(crate) fn mask_recipe_doc() -> Result<Graph, String> {
    use kura_engine::doc::{InputId, Node, NodeId, PortRef};
    let mut g = Graph::new_single();
    let mut add = |op: &str, params: J, inputs: Vec<PortRef>, seed: u64| -> NodeId {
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
    let in0 = PortRef::Input { id: InputId(0) };
    let exp = add("adjust.exposure", json!({ "ev": 0.4 }), vec![in0], 1);
    let cr1 = add(
        "mask.color_range",
        json!({ "color": [110, 140, 180], "tolerance": 36, "softness": 16, "format": "gray8" }),
        vec![in0],
        2,
    );
    let rfn1 = add(
        "mask.refine",
        json!({ "morph": 2, "feather": 3.0, "invert": false }),
        vec![PortRef::Node { id: cr1 }],
        3,
    );
    let blend = add(
        "layer.blend",
        json!({ "mode": "normal", "opacity": 0.85, "offset": { "x": 0, "y": 0 } }),
        vec![in0, PortRef::Node { id: exp }, PortRef::Node { id: rfn1 }],
        4,
    );
    let p1 = PortRef::Node { id: blend };
    let cr2 = add(
        "mask.color_range",
        json!({ "color": [200, 150, 90], "tolerance": 32, "softness": 12, "format": "gray8" }),
        vec![p1],
        5,
    );
    let fill = add(
        "mask.fill",
        json!({ "color": [220, 110, 50, 200], "opacity": 0.6, "blend": "over" }),
        vec![p1, PortRef::Node { id: cr2 }],
        6,
    );
    let p2 = PortRef::Node { id: fill };
    let cr3 = add(
        "mask.color_range",
        json!({ "color": [40, 50, 60], "tolerance": 28, "softness": 8, "format": "gray8" }),
        vec![p2],
        7,
    );
    let erase = add(
        "mask.erase",
        json!({ "opacity": 0.5 }),
        vec![p2, PortRef::Node { id: cr3 }],
        8,
    );
    g.outputs[0].from = PortRef::Node { id: erase };
    Ok(g)
}

/// M21 マスク入力の名前。
pub(crate) fn mask_input_name(i: usize) -> String {
    format!("masked-{i:04}.png")
}

/// M21 マスク入力の PNG を書く（異サイズ 3 通りを巡回し、シードを変えて内容を別にする）。
pub(crate) fn write_mask_inputs(src: &Path, n: usize, quick: bool) -> Result<(), String> {
    use kura_engine::testgen::InputGen;
    std::fs::create_dir_all(src).map_err(|e| e.to_string())?;
    let codecs = crate::app_codecs(src);
    let dims: [(u32, u32); 3] = if quick {
        [(96, 64), (80, 72), (112, 80)]
    } else {
        [(640, 480), (480, 360), (512, 384)]
    };
    let opts = json!({ "compression": "fast" });
    for i in 0..n {
        let (w, h) = dims[i % dims.len()];
        let v = InputGen::Photo {
            w,
            h,
            seed: 210 + i as u64,
        }
        .generate()
        .map_err(|e| e.to_string())?;
        let (bytes, _) = codecs
            .encode_bytes(&v, "png", &opts, &NoMonitor)
            .map_err(|e| e.to_string())?;
        std::fs::write(src.join(mask_input_name(i)), bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// M24 変形 DAG レシピの名前（M24 段 7）。
pub(crate) const TRANSFORM_RECIPE_NAME: &str = "M24 遠近＋自由変形＋ワープ＋ゆがみ＋選択範囲内変形";

/// M24 変形 DAG レシピ（遠近の補正 `sliders`/`crop` → 自由変形 `expand` → ワープ `3×3` `keep` →
/// ゆがみ `push`/`twirlCw`/`reconstruct` → 異サイズ対応 `Origin::Free` な `mask.color_range` を用いた
/// 選択範囲内画素の自由変形 1 単位ダイヤモンド［外殻 `mix`・`LayerRole::SelectionTransform`］を通す）。
pub(crate) fn transform_recipe_doc() -> Result<Graph, String> {
    use kura_engine::doc::{InputId, LayerRole, Node, NodeId, NodeMeta, PortRef};
    use kura_engine::geom::{FIXED_SCALE, IPoint};
    use kura_engine::ops::image::liquify::{LiquifyStroke, LiquifyTool};
    use kura_engine::paint::FixedPointList;

    let mut g = Graph::new_single();
    let mut add = |op: &str,
                   v: u16,
                   params: J,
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

    let in0 = PortRef::Input { id: InputId(0) };

    // 1. 遠近の補正（sliders + 自動 crop）
    let persp = add(
        "image.perspective",
        1,
        json!({
            "mode": "sliders",
            "vertical": 6.0,
            "horizontal": -4.0,
            "aspect": 0.0,
            "quad": [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            "canvas": "crop",
            "filter": "lanczos3"
        }),
        vec![in0],
        1,
        None,
    );

    // 2. 自由変形（射影 4 隅・expand）
    let tx = add(
        "image.transform",
        1,
        json!({
            "corners": [[-0.02, 0.01], [1.02, -0.01], [0.99, 1.02], [0.01, 0.98]],
            "canvas": "expand",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![PortRef::Node { id: persp }],
        2,
        None,
    );

    // 3. ワープ（3×3 制御格子・keep）
    let mut warp_pts: Vec<[f64; 2]> = Vec::with_capacity(16);
    for r in 0..=3 {
        let v = r as f64 / 3.0;
        for c in 0..=3 {
            let u = c as f64 / 3.0;
            let du = if c == 1 || c == 2 {
                if (c + r) % 2 == 0 { 0.03 } else { -0.025 }
            } else {
                0.0
            };
            let dv = if r == 1 || r == 2 {
                if r == 1 { 0.025 } else { -0.02 }
            } else {
                0.0
            };
            warp_pts.push([u + du, v + dv]);
        }
    }
    let warp = add(
        "image.warp",
        1,
        json!({
            "cols": 3,
            "rows": 3,
            "points": warp_pts,
            "canvas": "keep",
            "outside": "transparent",
            "filter": "lanczos3"
        }),
        vec![PortRef::Node { id: tx }],
        3,
        None,
    );

    // 4. ゆがみ（push + twirlCw + reconstruct、最小入力 72×96 でも確実に有効画素へ掛かる範囲）
    let fp = |x: i64, y: i64| IPoint {
        x: x * FIXED_SCALE,
        y: y * FIXED_SCALE,
    };
    let liq_strokes = vec![
        LiquifyStroke {
            tool: LiquifyTool::Push,
            size: 24,
            hardness: 50,
            strength: 70,
            spacing: 15,
            points: FixedPointList(vec![fp(16, 20), fp(28, 24), fp(42, 30), fp(54, 34)]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        },
        LiquifyStroke {
            tool: LiquifyTool::TwirlCw,
            size: 20,
            hardness: 45,
            strength: 65,
            spacing: 15,
            points: FixedPointList(vec![fp(36, 42), fp(40, 44), fp(44, 46)]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        },
        LiquifyStroke {
            tool: LiquifyTool::Reconstruct,
            size: 18,
            hardness: 50,
            strength: 45,
            spacing: 15,
            points: FixedPointList(vec![fp(20, 22), fp(30, 26)]),
            carry_rem: 0,
            skip_first: false,
            prev_dab: None,
        },
    ];
    let liquify = add(
        "image.liquify",
        1,
        json!({
            "strokes": liq_strokes,
            "filter": "lanczos3",
            "edge": "clamp"
        }),
        vec![PortRef::Node { id: warp }],
        4,
        None,
    );
    let prev = PortRef::Node { id: liquify };

    // 5. 選択範囲内画素の自由変形 1 単位ダイヤモンド（Origin::Free な mask.color_range + 外殻 mix role=SelectionTransform）
    let m_id = add(
        "mask.color_range",
        1,
        json!({
            "color": [110, 140, 180],
            "tolerance": 42,
            "softness": 14,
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
    let t_id = add(
        "image.transform",
        1,
        json!({
            "corners": [[0.03, 0.02], [0.98, 0.04], [0.96, 0.97], [0.02, 0.96]],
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
        vec![PortRef::Node { id: e_id }, PortRef::Node { id: t_id }],
        10,
        None,
    );
    let out_id = add(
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

    g.outputs[0].from = PortRef::Node { id: out_id };
    Ok(g)
}

/// M24 変形入力の名前。
pub(crate) fn transform_input_name(i: usize) -> String {
    format!("transform-{i:04}.png")
}

/// M24 変形入力の PNG を書く（横長・縦長・異アスペクト比を含む異サイズ 5 通りを巡回し、シードを変えて内容を別にする）。
pub(crate) fn write_transform_inputs(src: &Path, n: usize, quick: bool) -> Result<(), String> {
    use kura_engine::testgen::InputGen;
    std::fs::create_dir_all(src).map_err(|e| e.to_string())?;
    let codecs = crate::app_codecs(src);
    let dims: [(u32, u32); 5] = if quick {
        [(96, 64), (72, 96), (112, 80), (88, 66), (80, 100)]
    } else {
        [(640, 480), (480, 640), (512, 320), (720, 405), (360, 480)]
    };
    let opts = json!({ "compression": "fast" });
    for i in 0..n {
        let (w, h) = dims[i % dims.len()];
        let v = InputGen::Photo {
            w,
            h,
            seed: 2400 + i as u64,
        }
        .generate()
        .map_err(|e| e.to_string())?;
        let (bytes, _) = codecs
            .encode_bytes(&v, "png", &opts, &NoMonitor)
            .map_err(|e| e.to_string())?;
        std::fs::write(src.join(transform_input_name(i)), bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// M25 図形＆レイヤー効果 DAG レシピの名前（M25 段 7）。
pub(crate) const TEXT_SHAPES_RECIPE_NAME: &str = "M25 図形＋3 次ベジェ＋レイヤー効果 4 種";

/// M25 図形＆レイヤー効果 DAG レシピ（異サイズ画像へ適用可能な全 `Origin::Free` 構成：
/// 角丸図形［線形グラデ＋`outside` ストローク］→ 4 効果同時 `layer.effects` → `layer.blend` に加え、
/// 3 次ベジェ複合パス［`evenOdd`＋円形グラデ＋破線］→ `layer.effects` → `layer.blend` を重ねる）。
pub(crate) fn text_shapes_recipe_doc() -> Result<Graph, String> {
    use kura_engine::doc::{InputId, LayerRole, Node, NodeId, NodeMeta, PortRef};
    use kura_engine::ops::layer::effects::{
        DropShadowEffect, InnerGlowEffect, LayerEffectsParams, OuterGlowEffect, StrokeEffect,
        StrokePosition, effects_pad,
    };

    let mut g = Graph::new_single();
    let mut add = |op: &str,
                   v: u16,
                   params: J,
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

    let in0 = PortRef::Input { id: InputId(0) };

    // 1. 角丸図形（線形グラデ＋outside ストローク）→ 4 種同時 layer.effects
    let s1 = add(
        "shape.render",
        1,
        json!({
            "shape": { "kind": "roundedRect", "width": 56.0, "height": 40.0, "radius": 8.0 },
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
                "width": 2.0,
                "align": "outside",
                "cap": "round",
                "join": "round"
            }
        }),
        vec![],
        1,
        Some(LayerRole::Shape),
    );
    let fx1_p = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Outside,
            width: 2,
            color: [28, 32, 46, 255],
            opacity: 96,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 3,
            offset_y: 4,
            blur: 4,
            spread: 1,
            color: [10, 14, 22, 255],
            opacity: 76,
        }),
        outer_glow: Some(OuterGlowEffect {
            enabled: true,
            blur: 4,
            spread: 1,
            color: [72, 196, 255, 255],
            opacity: 68,
        }),
        inner_glow: Some(InnerGlowEffect {
            enabled: true,
            blur: 3,
            choke: 1,
            color: [255, 240, 164, 255],
            opacity: 64,
        }),
        preview_pad: None,
    };
    let [p1l, p1t, _, _] = effects_pad(&fx1_p);
    let fx1 = add(
        "layer.effects",
        1,
        serde_json::to_value(&fx1_p).map_err(|e| e.to_string())?,
        vec![PortRef::Node { id: s1 }],
        2,
        None,
    );
    let b1 = add(
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "composite": "over",
            "opacity": 0.95,
            "offset": { "x": 10 - i64::from(p1l), "y": 8 - i64::from(p1t) }
        }),
        vec![in0, PortRef::Node { id: fx1 }],
        3,
        None,
    );

    // 2. 自由 3 次ベジェ複合パス（evenOdd＋円形グラデ＋破線）→ layer.effects
    let s2 = add(
        "shape.render",
        1,
        json!({
            "shape": {
                "kind": "path",
                "path": {
                    "fillRule": "evenOdd",
                    "subpaths": [
                        {
                            "closed": true,
                            "nodes": [
                                { "anchor": [22.0, 2.0], "handleIn": [-10.0, 0.0], "handleOut": [10.0, 0.0] },
                                { "anchor": [42.0, 22.0], "handleIn": [0.0, -10.0], "handleOut": [0.0, 10.0] },
                                { "anchor": [22.0, 42.0], "handleIn": [10.0, 0.0], "handleOut": [-10.0, 0.0] },
                                { "anchor": [2.0, 22.0], "handleIn": [0.0, 10.0], "handleOut": [0.0, -10.0] }
                            ]
                        },
                        {
                            "closed": true,
                            "nodes": [
                                { "anchor": [22.0, 12.0], "handleIn": [-5.0, 0.0], "handleOut": [5.0, 0.0] },
                                { "anchor": [32.0, 22.0], "handleIn": [0.0, -5.0], "handleOut": [0.0, 5.0] },
                                { "anchor": [22.0, 32.0], "handleIn": [5.0, 0.0], "handleOut": [-5.0, 0.0] },
                                { "anchor": [12.0, 22.0], "handleIn": [0.0, 5.0], "handleOut": [0.0, -5.0] }
                            ]
                        }
                    ]
                }
            },
            "fill": {
                "kind": "radialGradient",
                "center": [0.45, 0.45],
                "edge": [1.0, 0.5],
                "stops": [
                    { "offset": 0.0, "color": [96, 228, 240, 236] },
                    { "offset": 1.0, "color": [54, 120, 224, 236] }
                ]
            },
            "stroke": {
                "color": [255, 244, 200, 255],
                "width": 2.0,
                "align": "center",
                "cap": "round",
                "join": "round",
                "dash": [6.0, 3.0],
                "dashOffset": 1.5
            }
        }),
        vec![],
        4,
        Some(LayerRole::Shape),
    );
    let fx2_p = LayerEffectsParams {
        stroke: Some(StrokeEffect {
            enabled: true,
            position: StrokePosition::Center,
            width: 2,
            color: [24, 30, 44, 255],
            opacity: 88,
        }),
        drop_shadow: Some(DropShadowEffect {
            enabled: true,
            offset_x: 2,
            offset_y: 3,
            blur: 3,
            spread: 0,
            color: [12, 16, 28, 255],
            opacity: 72,
        }),
        outer_glow: None,
        inner_glow: None,
        preview_pad: None,
    };
    let [p2l, p2t, _, _] = effects_pad(&fx2_p);
    let fx2 = add(
        "layer.effects",
        1,
        serde_json::to_value(&fx2_p).map_err(|e| e.to_string())?,
        vec![PortRef::Node { id: s2 }],
        5,
        None,
    );
    let b2 = add(
        "layer.blend",
        2,
        json!({
            "mode": "normal",
            "composite": "over",
            "opacity": 1.0,
            "offset": { "x": 20 - i64::from(p2l), "y": 18 - i64::from(p2t) }
        }),
        vec![PortRef::Node { id: b1 }, PortRef::Node { id: fx2 }],
        6,
        None,
    );
    g.outputs[0].from = PortRef::Node { id: b2 };
    Ok(g)
}

/// M25 図形＆効果入力の名前。
pub(crate) fn text_shapes_input_name(i: usize) -> String {
    format!("text-shapes-{i:04}.png")
}

/// M25 図形＆効果入力の PNG を書く（異サイズ 5 通りを巡回し、シードを変えて内容を別にする）。
pub(crate) fn write_text_shapes_inputs(src: &Path, n: usize, quick: bool) -> Result<(), String> {
    use kura_engine::testgen::InputGen;
    std::fs::create_dir_all(src).map_err(|e| e.to_string())?;
    let codecs = crate::app_codecs(src);
    let dims: [(u32, u32); 5] = if quick {
        [(96, 64), (72, 96), (112, 80), (88, 66), (80, 100)]
    } else {
        [(640, 480), (480, 640), (512, 320), (720, 405), (360, 480)]
    };
    let opts = json!({ "compression": "fast" });
    for i in 0..n {
        let (w, h) = dims[i % dims.len()];
        let v = InputGen::Photo {
            w,
            h,
            seed: 2500 + i as u64,
        }
        .generate()
        .map_err(|e| e.to_string())?;
        let (bytes, _) = codecs
            .encode_bytes(&v, "png", &opts, &NoMonitor)
            .map_err(|e| e.to_string())?;
        std::fs::write(src.join(text_shapes_input_name(i)), bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 音声の入力の名前。
pub(crate) fn voice_name(i: usize) -> String {
    format!("voice-{i:04}.wav")
}

/// 音声の入力の WAV を書く（件ごとにシードと大きさの段をずらして、内容をすべて別にする）。`secs` 秒。
pub(crate) fn write_audio_inputs(src: &Path, n: usize, secs: u64) -> Result<(), String> {
    std::fs::create_dir_all(src).map_err(|e| e.to_string())?;
    for i in 0..n {
        let seed =
            0x9e37_79b9u32.wrapping_add(u32::try_from(i).unwrap_or(u32::MAX).wrapping_mul(7_919));
        crate::bench_edit::audio::write_wav_seeded(
            &src.join(voice_name(i)),
            AUDIO_RATE,
            secs * u64::from(AUDIO_RATE),
            seed,
            i as u64,
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct Opts {
    work: Option<PathBuf>,
    items: usize,
    bulk_threads: usize,
    threads: Vec<usize>,
    runs: usize,
    e4: usize,
    quick: bool,
    /// 入力を音声にし、レシピ「コンプ → リミッター」を適用する（M18 段 6）。
    audio: bool,
    /// 入力を合成写真 JPEG にし、M19 調整・効果・回転・自動補正のレシピを適用する（M19 段 8）。
    adjust: bool,
    /// 入力を異サイズ合成写真 PNG にし、M21 マスク調整＋塗り＋消しの DAG レシピを適用する（M21 段 7）。
    mask: bool,
    /// 入力を異サイズ・異アスペクト合成写真 PNG にし、M24 変形 4 操作＋選択範囲内変形レシピを適用する（M24 段 7）。
    transform: bool,
    /// 入力を異サイズ合成写真 PNG にし、M25 図形＋3 次ベジェ＋レイヤー効果 4 種レシピを適用する（M25 段 7）。
    text_shapes: bool,
    json: Option<PathBuf>,
    markdown: Option<PathBuf>,
    keep: bool,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        work: None,
        items: 1000,
        bulk_threads: 3,
        threads: Vec::new(),
        runs: 3,
        e4: 20,
        quick: false,
        audio: false,
        adjust: false,
        mask: false,
        transform: false,
        text_shapes: false,
        json: None,
        markdown: None,
        keep: false,
    };
    let number = |v: Option<&String>, name: &str| -> Result<usize, String> {
        v.and_then(|s| s.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .ok_or(format!("{name} には 1 以上の数を指定してください"))
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--work" => o.work = it.next().map(PathBuf::from),
            "--items" => o.items = number(it.next(), "--items")?,
            "--bulk-threads" => o.bulk_threads = number(it.next(), "--bulk-threads")?,
            "--threads" => o.threads = super::thread_list(it.next())?,
            "--runs" => o.runs = number(it.next(), "--runs")?,
            "--e4" => o.e4 = number(it.next(), "--e4")?,
            "--quick" => o.quick = true,
            "--audio" => o.audio = true,
            "--adjust" => o.adjust = true,
            "--mask" => o.mask = true,
            "--transform" => o.transform = true,
            "--text-shapes" => o.text_shapes = true,
            "--json" => o.json = it.next().map(PathBuf::from),
            "--markdown" => o.markdown = it.next().map(PathBuf::from),
            "--keep" => o.keep = true,
            other => return Err(format!("未知の引数 {other}\n{USAGE}")),
        }
    }
    if o.work.is_none() {
        return Err(USAGE.into());
    }
    let modes = usize::from(o.audio)
        + usize::from(o.adjust)
        + usize::from(o.mask)
        + usize::from(o.transform)
        + usize::from(o.text_shapes);
    if modes > 1 {
        return Err(format!(
            "--audio・--adjust・--mask・--transform・--text-shapes は同時に指定できません\n{USAGE}"
        ));
    }
    if o.quick {
        o.items = o.items.min(24);
        o.runs = o.runs.min(1);
        o.e4 = o.e4.min(3);
    }
    o.e4 = o.e4.min(o.items);
    Ok(o)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse(args)?;
    if cfg!(debug_assertions) && !opts.quick {
        return Err(
            "bench batch は release で回してください（cargo run --release -p kura-devtools -- bench batch）。\
             debug では --quick だけ回せます"
                .into(),
        );
    }
    let work = opts.work.clone().ok_or(USAGE)?;
    let root = super::fresh_dir(&work, "batch")?;
    let result = run_all(&opts, &root);
    if !opts.keep {
        let _ = std::fs::remove_dir_all(&root);
    }
    result
}

/// 入力の名前（取り込みのファイル名）。
pub(crate) fn sprite_name(i: usize) -> String {
    format!("sprite-{i:04}.png")
}

/// 入力の PNG を書く（M10 の NFR-14 と同じ画像と PNG の設定）。
pub(crate) fn write_inputs(src: &Path, n: usize) -> Result<(), String> {
    std::fs::create_dir_all(src).map_err(|e| e.to_string())?;
    let codecs = crate::app_codecs(src);
    for (i, g) in sprite_batch(n, 1).iter().enumerate() {
        let v = g.generate().map_err(|e| e.to_string())?;
        let (bytes, _) = codecs
            .encode_bytes(&v, "png", &bulk_png(), &NoMonitor)
            .map_err(|e| e.to_string())?;
        std::fs::write(src.join(sprite_name(i)), bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// レシピ「トリム・4 倍」をライブラリの表に入れる（アプリのレシピとして保存と同じ表・同じ形）。ID を返す。
pub(crate) fn insert_recipe(
    session: &LibrarySession,
    name: &str,
    graph: &Graph,
) -> Result<i64, String> {
    let recipe = Recipe::new(
        name.into(),
        String::new(),
        RecipeKind::Each,
        graph.clone(),
        Vec::new(),
    )
    .map_err(|e| format!("レシピを作れません: {e}"))?;
    let id = session
        .library()
        .db()
        .write(move |tx| recipes::insert(tx, &recipe, kura_core::time::now_ms()))
        .map_err(|e| format!("レシピを入れられません: {e}"))?;
    let runtime = session
        .engine()
        .ok_or("エンジンの部品がありません")?
        .runtime()
        .map_err(|e| e.to_string())?;
    let stored = recipes::get(session.library().db(), runtime, id).map_err(|e| e.to_string())?;
    if let Some(why) = stored.problem {
        return Err(format!("レシピを適用できません: {why}"));
    }
    Ok(id)
}

/// 一括 1 本の結果：投入してから終わりの通知まで（ナノ秒）、そのうち待ち行列の時間、後のジョブが動き終えるまで。
struct Timed {
    job_ns: u64,
    queue_ns: u64,
    follow_ns: u64,
}

/// 一括を 1 件投入して終わるまで待つ。どの行も saved でなければ失敗。
fn one_batch(
    session: &LibrarySession,
    rec: &Recorder,
    recipe: i64,
    items: &[i64],
    mode: BatchMode,
) -> Result<Timed, String> {
    let engine = session.engine().ok_or("エンジンの部品がありません")?;
    let t0 = Instant::now();
    let id = start_batch(
        session.library().db(),
        session.jobs(),
        engine,
        &BatchRequest {
            source: RecipeSource::Recipe(recipe),
            items: items.to_vec(),
            mode,
            include_drafts: false,
        },
    )
    .map_err(|e| format!("一括を投入できません: {e}"))?;
    let seen = rec.wait(id, JOB_WAIT)?;
    let (end, state, message, result) = seen.end.clone().ok_or("一括が終わりません")?;
    if state != JobState::Done {
        return Err(format!("一括が終わりません（{state:?}）: {message:?}"));
    }
    let saved = result
        .as_deref()
        .and_then(|r| serde_json::from_str::<J>(r).ok())
        .and_then(|j| j["counts"]["saved"].as_u64())
        .unwrap_or(0);
    if saved != items.len() as u64 {
        return Err(format!(
            "適用した行が {saved} / {} です: {result:?}",
            items.len()
        ));
    }
    let job_ns = end.duration_since(t0).as_nanos() as u64;
    let queue_ns = seen
        .running
        .map_or(0, |r| r.duration_since(t0).as_nanos() as u64);
    // 後のジョブ：最初に空になった時刻まで（settle の 2 回目の確認と眠りは時間に入れない）
    let t1 = Instant::now();
    if !session.jobs().wait_idle(JOB_WAIT) {
        return Err("後のジョブが動き終えません".into());
    }
    let follow_ns = t1.elapsed().as_nanos() as u64;
    super::settle(session)?;
    Ok(Timed {
        job_ns,
        queue_ns,
        follow_ns,
    })
}

/// ヘッドの内容（ファイルのハッシュ）。
fn head_hash(session: &LibrarySession, item: i64) -> Result<[u8; 32], String> {
    session
        .library()
        .db()
        .read(|c| versions::head(c, item))
        .map_err(|e| e.to_string())?
        .map(|h| h.hash)
        .ok_or(format!("アイテム {item} がありません"))
}

/// E4 で照合する入力の番号：等間隔に `e4` 件。偶数番（Rgba8）と奇数番（Indexed8。`sprite_batch` は番号の偶奇で画素の形式を
/// 替える）が交互になるようにする（パレットの PNG も照合する）。
pub(crate) fn e4_indices(items: usize, e4: usize) -> Vec<usize> {
    let step = (items / e4.max(1)).max(1);
    let mut out: Vec<usize> = (0..e4.min(items))
        .map(|k| ((k * step) / 2 * 2 + k % 2).min(items - 1))
        .collect();
    out.dedup();
    out
}

/// E4 の照合：`names` の元を新しいライブラリに入れ、エディタで同じ文書を保存して、ヘッドの内容が `expected`（一括の結果）と
/// 同じか。違う元の名前を返す。
fn editor_matches(
    root: &Path,
    src: &Path,
    graph: &Graph,
    threads: usize,
    names: &[String],
    expected: &BTreeMap<String, [u8; 32]>,
    keep: bool,
) -> Result<Vec<String>, String> {
    let picked = root.join("e4-src");
    std::fs::create_dir_all(&picked).map_err(|e| e.to_string())?;
    for name in names {
        std::fs::copy(src.join(name), picked.join(name)).map_err(|e| e.to_string())?;
    }
    let lib = root.join("e4.kuralib");
    let rec = Arc::new(Recorder::default());
    let session = LibrarySession::create(&lib, rec.sink(), super::services(3, threads))
        .map_err(|e| format!("ライブラリを作れません: {e}"))?;
    session.wait_ready();
    let items = super::import_all(&session, &picked)?;
    let env = EditorEnv::of(&session).map_err(|e| e.to_string())?;
    let mut mismatched = Vec::new();
    for name in names {
        let item = *items
            .get(name)
            .ok_or(format!("{name} が取り込まれていません"))?;
        let opened = editor::open(
            &env,
            &OpenRequest {
                item_id: item,
                viewport: Viewport::whole(),
                from_draft: false,
                flatten_layers: false,
            },
        )
        .map_err(|e| format!("{name} を開けません: {e}"))?;
        let out = editor::step(
            &env,
            &opened.session,
            vec![Step::Commit {
                edit: Edit::Replace {
                    graph: graph.clone(),
                },
                mode: CommitMode::Step,
            }],
            &Viewport::whole(),
        )
        .map_err(|e| format!("{name} に編集操作を入れられません: {e}"))?;
        if let Some(r) = out.rejected {
            return Err(format!(
                "{name} に編集操作を入れられません: {:?}",
                r.problem
            ));
        }
        let started = editor::save(&env, &opened.session, SaveMode::Overwrite, None)
            .map_err(|e| format!("{name} を保存できません: {e}"))?;
        let seen = rec.wait(started.job, JOB_WAIT)?;
        if seen.end.as_ref().map(|e| e.1) != Some(JobState::Done) {
            return Err(format!("{name} の保存が終わりません: {:?}", seen.end));
        }
        editor::close(env.engine, &opened.session);
        if Some(&head_hash(&session, item)?) != expected.get(name) {
            mismatched.push(name.clone());
        }
    }
    super::settle(&session)?;
    session.close();
    drop(session);
    // 食い違いを調べられるよう、--keep か食い違いがあれば残す
    if keep || !mismatched.is_empty() {
        emit(&format!("  E4 のライブラリ：{}", lib.display()));
    } else {
        let _ = std::fs::remove_dir_all(&lib);
        let _ = std::fs::remove_dir_all(&picked);
    }
    Ok(mismatched)
}

fn stats(ns: u64) -> Result<Stats, String> {
    Stats::from_samples(vec![ns]).ok_or("測った値がありません".into())
}

fn run_all(opts: &Opts, root: &Path) -> Result<(), String> {
    let src = root.join("src");
    emit(&format!(
        "bench batch：入力を作っています（{} 件、{}）",
        opts.items,
        src.display()
    ));
    let (kind, recipe_name, name_of): (&str, &str, fn(usize) -> String) = if opts.audio {
        // quick は 1 秒（debug でも回る長さ）
        write_audio_inputs(&src, opts.items, if opts.quick { 1 } else { AUDIO_SECS })?;
        ("wav", AUDIO_RECIPE_NAME, voice_name)
    } else if opts.adjust {
        write_adjust_inputs(&src, opts.items, opts.quick)?;
        ("jpg", ADJUST_RECIPE_NAME, photo_name)
    } else if opts.mask {
        write_mask_inputs(&src, opts.items, opts.quick)?;
        ("png", MASK_RECIPE_NAME, mask_input_name)
    } else if opts.transform {
        write_transform_inputs(&src, opts.items, opts.quick)?;
        ("png", TRANSFORM_RECIPE_NAME, transform_input_name)
    } else if opts.text_shapes {
        write_text_shapes_inputs(&src, opts.items, opts.quick)?;
        ("png", TEXT_SHAPES_RECIPE_NAME, text_shapes_input_name)
    } else {
        write_inputs(&src, opts.items)?;
        ("png", RECIPE_NAME, sprite_name)
    };
    let graph = if opts.audio {
        dyn_recipe_doc()?
    } else if opts.adjust {
        adjust_recipe_doc()?
    } else if opts.mask {
        mask_recipe_doc()?
    } else if opts.transform {
        transform_recipe_doc()?
    } else if opts.text_shapes {
        text_shapes_recipe_doc()?
    } else {
        bulk_doc().map_err(|e| e.to_string())?
    };
    // 音声・M19 調整・M21 マスク・M24 変形・M25 図形＆効果の一括の時間は記録だけ（目標なし）
    let goal = (!opts.audio && !opts.adjust && !opts.mask && !opts.transform && !opts.text_shapes)
        .then_some(NFR14_MS);
    let env = super::env_json(json!({
        "bench": "batch",
        "items": opts.items,
        "bulk_threads": opts.bulk_threads,
        "preview_threads": 3,
        "threads": opts.threads,
        "runs": opts.runs,
        "e4": opts.e4,
        "quick": opts.quick,
        "durability": "MacDurability（1 件ずつ fsync・32 件か 1 秒ごとに F_FULLFSYNC）",
        "recipe": recipe_name,
        "input": kind,
    }));
    emit(&format!("bench batch：{env}"));
    let set = super::thread_set(opts.bulk_threads, &opts.threads);
    let over_label = format!("上書き {kind}×{}", opts.items);
    let save_as_label = format!("別名 {kind}×{}", opts.items);
    let (over_case, save_as_case) = if opts.audio {
        ("batch-audio-overwrite", "batch-audio-save-as")
    } else if opts.adjust {
        ("batch-adjust-overwrite", "batch-adjust-save-as")
    } else if opts.mask {
        ("batch-mask-overwrite", "batch-mask-save-as")
    } else if opts.transform {
        ("batch-transform-overwrite", "batch-transform-save-as")
    } else if opts.text_shapes {
        ("batch-text-shapes-overwrite", "batch-text-shapes-save-as")
    } else {
        ("batch-overwrite", "batch-save-as")
    };
    let mut rows = Vec::new();
    let mut runs = Vec::new();
    let mut e4 = None;
    for run in 0..opts.runs {
        let before = loadavg();
        let started = Instant::now();
        emit(&format!(
            "== {} 回目（ロードアベレージ {before:?}）==",
            run + 1
        ));
        for &threads in &set {
            let judged = threads == opts.bulk_threads;
            let lib = root.join(format!("r{run}-t{threads}.kuralib"));
            let rec = Arc::new(Recorder::default());
            let session = LibrarySession::create(&lib, rec.sink(), super::services(3, threads))
                .map_err(|e| format!("ライブラリを作れません: {e}"))?;
            session.wait_ready();
            let result = (|| -> Result<(), String> {
                let items = super::import_all(&session, &src)?;
                let ids: Vec<i64> = (0..opts.items)
                    .map(|i| items.get(&name_of(i)).copied())
                    .collect::<Option<_>>()
                    .ok_or("取り込まれていない入力があります")?;
                let recipe = insert_recipe(&session, recipe_name, &graph)?;
                let warm = insert_recipe(&session, WARMUP_NAME, &warmup_doc(opts.audio)?)?;
                // 慣らし：反転の別名（元を変えない。出力は判定の上書きと重ならない。測らない）
                one_batch(
                    &session,
                    &rec,
                    warm,
                    &ids,
                    BatchMode::SaveAs {
                        name: DEFAULT_SAVE_AS_NAME.into(),
                    },
                )?;
                // 判定：上書き
                let load = load1();
                let over = one_batch(&session, &rec, recipe, &ids, BatchMode::Overwrite)?;
                emit(&format!(
                    "  {threads} スレッド：上書き {:.0} ms（待ち {:.0} ms・後のジョブ {:.0} ms）",
                    over.job_ns as f64 / 1e6,
                    over.queue_ns as f64 / 1e6,
                    over.follow_ns as f64 / 1e6,
                ));
                let mut row = Row::timed(
                    run,
                    14,
                    over_case,
                    &over_label,
                    "job",
                    "投入してから一括の終わり（Done）",
                    threads,
                    stats(over.job_ns)?,
                    goal,
                    judged && goal.is_some(),
                    load,
                );
                row.extra = json!({ "queue_ms": over.queue_ns as f64 / 1e6 });
                rows.push(row);
                rows.push(Row::timed(
                    run,
                    14,
                    over_case,
                    &over_label,
                    "follow",
                    "後のジョブ（サムネイル・解析）が動き終えるまで（参考）",
                    threads,
                    stats(over.follow_ns)?,
                    None,
                    false,
                    load,
                ));
                // E4：最後の回の判定のスレッドの数で
                if judged && run + 1 == opts.runs {
                    let names: Vec<String> = e4_indices(opts.items, opts.e4)
                        .into_iter()
                        .map(name_of)
                        .collect();
                    let expected = names
                        .iter()
                        .map(|n| {
                            let id = *items.get(n).ok_or("入力がありません")?;
                            Ok((n.clone(), head_hash(&session, id)?))
                        })
                        .collect::<Result<BTreeMap<_, _>, String>>()?;
                    let bad =
                        editor_matches(root, &src, &graph, threads, &names, &expected, opts.keep)?;
                    emit(&format!(
                        "  E4：エディタで保存した {} 件のうち、一括の結果とバイト列が違うもの {} 件",
                        names.len(),
                        bad.len()
                    ));
                    rows.push(Row::value(
                        run,
                        14,
                        "e4-editor",
                        &format!("E4 {kind}×{}", names.len()),
                        "mismatch",
                        "エディタで同じ編集操作を保存した結果とバイト列が違う件数（E4）",
                        threads,
                        bad.len() as f64,
                        "件",
                        if bad.is_empty() {
                            Verdict::Pass
                        } else {
                            Verdict::Fail
                        },
                        load1(),
                    ));
                    e4 = Some(bad);
                }
                Ok(())
            })();
            session.close();
            drop(session);
            if !opts.keep {
                let _ = std::fs::remove_dir_all(&lib);
            }
            result?;
            // 別名（記録）：同じレシピの別名は上書きの出力と同じ内容のコピーを作るので、新しいライブラリで
            let lib = root.join(format!("r{run}-t{threads}-saveas.kuralib"));
            let rec = Arc::new(Recorder::default());
            let session = LibrarySession::create(&lib, rec.sink(), super::services(3, threads))
                .map_err(|e| format!("ライブラリを作れません: {e}"))?;
            session.wait_ready();
            let result = (|| -> Result<(), String> {
                let items = super::import_all(&session, &src)?;
                let ids: Vec<i64> = (0..opts.items)
                    .map(|i| items.get(&name_of(i)).copied())
                    .collect::<Option<_>>()
                    .ok_or("取り込まれていない入力があります")?;
                let recipe = insert_recipe(&session, recipe_name, &graph)?;
                let warm = insert_recipe(&session, WARMUP_NAME, &warmup_doc(opts.audio)?)?;
                // 慣らし：反転の別名（元を変えず、コピーの内容は測る別名の出力と重ならない）
                one_batch(
                    &session,
                    &rec,
                    warm,
                    &ids,
                    BatchMode::SaveAs {
                        name: DEFAULT_SAVE_AS_NAME.into(),
                    },
                )?;
                let load = load1();
                let sa = one_batch(
                    &session,
                    &rec,
                    recipe,
                    &ids,
                    BatchMode::SaveAs {
                        name: DEFAULT_SAVE_AS_NAME.into(),
                    },
                )?;
                emit(&format!(
                    "  {threads} スレッド：別名 {:.0} ms（待ち {:.0} ms）",
                    sa.job_ns as f64 / 1e6,
                    sa.queue_ns as f64 / 1e6,
                ));
                rows.push(Row::timed(
                    run,
                    14,
                    save_as_case,
                    &save_as_label,
                    "job",
                    "投入してから一括の終わり（Done）",
                    threads,
                    stats(sa.job_ns)?,
                    goal,
                    false,
                    load,
                ));
                Ok(())
            })();
            session.close();
            drop(session);
            if !opts.keep {
                let _ = std::fs::remove_dir_all(&lib);
            }
            result?;
        }
        runs.push(json!({
            "run": run,
            "loadavg_before": before,
            "loadavg_after": loadavg(),
            "seconds": started.elapsed().as_secs_f64(),
        }));
    }
    let report = Report {
        title: if opts.audio {
            "bench batch --audio（音声の一括加工のジョブの通し：コンプ → リミッター。start_batch → Done の通知。E4 のアプリの経路）"
        } else if opts.adjust {
            "bench batch --adjust（M19 画像調整・効果・回転・自動補正の一括加工のジョブの通し。start_batch → Done の通知。E4 のアプリの経路）"
        } else if opts.mask {
            "bench batch --mask（M21 異サイズ画像への色域マスク付き調整＋塗り＋消し DAG レシピの一括加工のジョブの通し。E4 のアプリの経路）"
        } else if opts.transform {
            "bench batch --transform（M24 異サイズ・異アスペクト画像への変形 4 操作＋選択範囲内変形 DAG レシピの一括加工のジョブの通し。E4 のアプリの経路）"
        } else if opts.text_shapes {
            "bench batch --text-shapes（M25 異サイズ画像への図形＋3 次ベジェ＋レイヤー効果 4 種 DAG レシピの一括加工のジョブの通し。E4 のアプリの経路）"
        } else {
            "bench batch（一括加工のジョブの通し：start_batch → Done の通知。E4 のアプリの経路）"
        },
        env,
        runs,
        rows,
        judged_threads: opts.bulk_threads,
        thread_metrics: &["job"],
    };
    super::write_report(&report, opts.json.as_deref(), opts.markdown.as_deref())?;
    match e4 {
        Some(bad) if !bad.is_empty() => Err(format!(
            "E4：エディタで保存した結果と一括の結果のバイト列が違います: {bad:?}"
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    /// E4 の番号は等間隔で、偶数番（Rgba8）と奇数番（Indexed8）を交互に含む。
    #[test]
    fn e4_picks_both_pixel_formats() {
        for (items, e4) in [(1000, 20), (24, 3), (8, 3), (7, 7), (5, 20)] {
            let picked = e4_indices(items, e4);
            assert!(picked.iter().all(|&i| i < items), "{items} {e4} {picked:?}");
            assert!(picked.windows(2).all(|w| w[0] < w[1]), "{picked:?}");
            if picked.len() >= 2 {
                assert!(picked.iter().any(|i| i % 2 == 0), "{picked:?}");
                assert!(picked.iter().any(|i| i % 2 == 1), "{picked:?}");
            }
        }
        assert_eq!(e4_indices(1000, 20)[..4], [0, 51, 100, 151]);
    }

    #[test]
    fn arguments_are_parsed() {
        let o = parse(&args(
            "--work w --items 50 --bulk-threads 4 --threads 3,16 --runs 2 --e4 5 --keep",
        ))
        .unwrap();
        assert_eq!((o.items, o.bulk_threads, o.runs, o.e4), (50, 4, 2, 5));
        assert_eq!(o.threads, vec![3, 16]);
        assert!(o.keep && !o.quick);
        let q = parse(&args("--work w --quick")).unwrap();
        assert_eq!((q.items, q.runs, q.e4), (24, 1, 3));
        assert!(parse(&args("--items 3")).is_err());
        assert!(parse(&args("--work w --items 0")).is_err());
        assert!(parse(&args("--work w --bogus")).is_err());
        assert!(parse(&args("--work w --audio --adjust")).is_err());
        assert!(parse(&args("--work w --adjust --mask")).is_err());
        assert!(parse(&args("--work w --mask --transform")).is_err());
        assert!(parse(&args("--work w --transform --text-shapes")).is_err());
        assert!(parse(&args("--work w --adjust")).unwrap().adjust);
        assert!(parse(&args("--work w --mask")).unwrap().mask);
        assert!(parse(&args("--work w --transform")).unwrap().transform);
        assert!(parse(&args("--work w --text-shapes")).unwrap().text_shapes);
    }

    /// 極小の大きさで通しで回す（debug。取り込み・別名と上書きの一括・後のジョブ・エディタで保存した結果との照合）。
    #[test]
    fn quick_run_goes_through_the_batch_job_and_matches_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("r.json");
        let a = vec![
            "--work".to_string(),
            dir.path().join("w").display().to_string(),
            "--quick".into(),
            "--items".into(),
            "8".into(),
            "--json".into(),
            out.display().to_string(),
        ];
        run(&a).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let rows = j["rows"].as_array().unwrap();
        for case in ["batch-save-as", "batch-overwrite", "e4-editor"] {
            assert!(rows.iter().any(|r| r["case"] == case), "{case}");
        }
        let e4 = rows.iter().find(|r| r["case"] == "e4-editor").unwrap();
        assert_eq!(e4["verdict"], "pass", "{e4}");
        assert_eq!(std::fs::read_dir(dir.path().join("w")).unwrap().count(), 0);
    }

    /// 音声（M18 段 6）：1 秒の WAV 6 件にコンプ → リミッターの一括を通し、エディタで保存した結果とバイト列が同じ。時間は
    /// 記録だけ（判定しない）。
    #[test]
    fn quick_audio_run_applies_the_dynamics_recipe_and_matches_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("r.json");
        let a = vec![
            "--work".to_string(),
            dir.path().join("w").display().to_string(),
            "--quick".into(),
            "--audio".into(),
            "--items".into(),
            "6".into(),
            "--json".into(),
            out.display().to_string(),
        ];
        run(&a).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let rows = j["rows"].as_array().unwrap();
        for case in ["batch-audio-save-as", "batch-audio-overwrite", "e4-editor"] {
            assert!(rows.iter().any(|r| r["case"] == case), "{case}");
        }
        let e4 = rows.iter().find(|r| r["case"] == "e4-editor").unwrap();
        assert_eq!(e4["verdict"], "pass", "{e4}");
        let over = rows
            .iter()
            .find(|r| r["case"] == "batch-audio-overwrite" && r["metric"] == "job")
            .unwrap();
        assert_ne!(over["verdict"], "fail", "{over}");
    }

    /// 音声の入力は件ごとに内容が違う（取り込みで同じ内容にまとめられない）。
    #[test]
    fn audio_inputs_differ() {
        let dir = tempfile::tempdir().unwrap();
        write_audio_inputs(dir.path(), 3, 1).unwrap();
        let read = |i| std::fs::read(dir.path().join(voice_name(i))).unwrap();
        assert_ne!(read(0), read(1));
        assert_ne!(read(1), read(2));
        assert_eq!(read(0).len(), 44 + 48_000 * 4);
    }

    /// M19 画像調整（M19 段 8）：合成写真 JPEG 6 件に調整・効果・回転・自動補正レシピを一括適用し、
    /// エディタ保存とバイト一致（E4）する。時間は記録だけ（判定しない）。
    #[test]
    fn quick_adjust_run_applies_m19_recipe_and_matches_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("r.json");
        let a = vec![
            "--work".to_string(),
            dir.path().join("w").display().to_string(),
            "--quick".into(),
            "--adjust".into(),
            "--items".into(),
            "6".into(),
            "--json".into(),
            out.display().to_string(),
        ];
        run(&a).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let rows = j["rows"].as_array().unwrap();
        for case in [
            "batch-adjust-save-as",
            "batch-adjust-overwrite",
            "e4-editor",
        ] {
            assert!(rows.iter().any(|r| r["case"] == case), "{case}");
        }
        let e4 = rows.iter().find(|r| r["case"] == "e4-editor").unwrap();
        assert_eq!(e4["verdict"], "pass", "{e4}");
        let over = rows
            .iter()
            .find(|r| r["case"] == "batch-adjust-overwrite" && r["metric"] == "job")
            .unwrap();
        assert_ne!(over["verdict"], "fail", "{over}");
    }

    /// M21 マスク DAG レシピ（M21 段 7）：異サイズ合成写真 PNG 6 件に色域マスク付き調整＋塗り＋消しレシピを
    /// 一括適用し、エディタ保存とバイト一致（E4）する。時間は記録だけ（判定しない）。
    #[test]
    fn quick_mask_run_applies_m21_recipe_and_matches_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("r.json");
        let a = vec![
            "--work".to_string(),
            dir.path().join("w").display().to_string(),
            "--quick".into(),
            "--mask".into(),
            "--items".into(),
            "6".into(),
            "--json".into(),
            out.display().to_string(),
        ];
        run(&a).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let rows = j["rows"].as_array().unwrap();
        for case in ["batch-mask-save-as", "batch-mask-overwrite", "e4-editor"] {
            assert!(rows.iter().any(|r| r["case"] == case), "{case}");
        }
        let e4 = rows.iter().find(|r| r["case"] == "e4-editor").unwrap();
        assert_eq!(e4["verdict"], "pass", "{e4}");
        let over = rows
            .iter()
            .find(|r| r["case"] == "batch-mask-overwrite" && r["metric"] == "job")
            .unwrap();
        assert_ne!(over["verdict"], "fail", "{over}");
    }

    /// M24 変形 DAG レシピ（M24 段 7）：異サイズ・異アスペクト合成写真 PNG 6 件に
    /// 遠近の補正＋自由変形＋ワープ＋ゆがみ＋選択範囲内変形レシピを一括適用し、
    /// エディタ保存とバイト一致（E4）する。時間は記録だけ（判定しない）。
    #[test]
    fn quick_transform_run_applies_m24_recipe_and_matches_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("r.json");
        let a = vec![
            "--work".to_string(),
            dir.path().join("w").display().to_string(),
            "--quick".into(),
            "--transform".into(),
            "--items".into(),
            "6".into(),
            "--json".into(),
            out.display().to_string(),
        ];
        run(&a).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let rows = j["rows"].as_array().unwrap();
        for case in [
            "batch-transform-save-as",
            "batch-transform-overwrite",
            "e4-editor",
        ] {
            assert!(rows.iter().any(|r| r["case"] == case), "{case}");
        }
        let e4 = rows.iter().find(|r| r["case"] == "e4-editor").unwrap();
        assert_eq!(e4["verdict"], "pass", "{e4}");
        let over = rows
            .iter()
            .find(|r| r["case"] == "batch-transform-overwrite" && r["metric"] == "job")
            .unwrap();
        assert_ne!(over["verdict"], "fail", "{over}");
    }

    /// M25 図形＆レイヤー効果 DAG レシピ（M25 段 7）：異サイズ 5 通り合成写真 PNG 6 件に
    /// 角丸図形＋3 次ベジェ複合パス＋4 種レイヤー効果レシピを一括適用し、
    /// エディタ保存とバイト一致（E4）する。時間は記録だけ（判定しない）。
    #[test]
    fn quick_text_shapes_run_applies_m25_recipe_and_matches_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("r.json");
        let a = vec![
            "--work".to_string(),
            dir.path().join("w").display().to_string(),
            "--quick".into(),
            "--text-shapes".into(),
            "--items".into(),
            "6".into(),
            "--json".into(),
            out.display().to_string(),
        ];
        run(&a).unwrap();
        let j: J = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        let rows = j["rows"].as_array().unwrap();
        for case in [
            "batch-text-shapes-save-as",
            "batch-text-shapes-overwrite",
            "e4-editor",
        ] {
            assert!(rows.iter().any(|r| r["case"] == case), "{case}");
        }
        let e4 = rows.iter().find(|r| r["case"] == "e4-editor").unwrap();
        assert_eq!(e4["verdict"], "pass", "{e4}");
        let over = rows
            .iter()
            .find(|r| r["case"] == "batch-text-shapes-overwrite" && r["metric"] == "job")
            .unwrap();
        assert_ne!(over["verdict"], "fail", "{over}");
    }
}
