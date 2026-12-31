//! E53（docs/editing.md §7.2・§17）：引数の記述のフラグ（`ParamSpec.origin`・`binds`）の付け忘れを機械で監視する。
//!
//! 登録表のすべてのバージョン（旧バージョン・退役したバージョンを含む）の記述について、引数の種類から決まるフラグと、結び付けられる出どころと
//! 引数の種類の組（レシピの結び付けの表。M14 段 1 の設計 §3.2）を確認する。結び付けを置く引数は下の表に 1 行ずつ書く。

// テストの補助関数は #[test] の外にあるので、テストと同じく unwrap などを許す（clippy.toml の allow-*-in-tests が届かない）
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use kura_engine::op::{BindKind, Origin, ParamKind, ParamSpec, Unit};
use kura_engine::render::Engine;

/// 種類だけでは決まらない例外（理由つき）：`meta.anchor_pivot` の `offset` は 9 点の基準からのずれで、元の座標ではない。
const FREE_POINTS: &[(&str, &str)] = &[("meta.anchor_pivot", "offset")];

/// 結び付けを置く引数（操作, 引数, 出どころの種類）。増やすときはここに 1 行足す。
const BOUND: &[(&str, &str, &[BindKind])] = &[
    ("audio.fade", "fadeIn", &[BindKind::Time]),
    ("audio.fade", "fadeOut", &[BindKind::Time]),
    (
        "audio.loop_crossfade",
        "loop",
        &[BindKind::Loop, BindKind::Time],
    ),
    ("audio.set_loop", "loop", &[BindKind::Loop, BindKind::Time]),
    ("audio.trim", "end", &[BindKind::Time]),
    ("audio.trim", "start", &[BindKind::Time]),
    ("meta.set_grid", "grid", &[BindKind::Grid]),
    ("meta.set_pivot", "pivot", &[BindKind::Pivot]),
    ("sprite.split_grid", "durationMs", &[BindKind::FrameMs]),
    ("sprite.split_grid", "grid", &[BindKind::Grid]),
];

/// 引数の種類から決まるフラグ（None は「Ratio でなければよい」）。
fn expected_origin(op: &str, spec: &ParamSpec) -> Option<Origin> {
    match spec.kind {
        ParamKind::Rect
        | ParamKind::Size
        | ParamKind::FrameRange
        | ParamKind::Strokes
        | ParamKind::PaletteEntries
        | ParamKind::Grid
        | ParamKind::FixedRect
        | ParamKind::FixedPath
        | ParamKind::MaskStrokes
        | ParamKind::LiquifyStrokes
        | ParamKind::PreviewPad
        | ParamKind::BandRegions => Some(Origin::Source),
        ParamKind::Int { .. } if spec.unit == Unit::Samples => Some(Origin::Source),
        ParamKind::Point if FREE_POINTS.contains(&(op, spec.key)) => Some(Origin::Free),
        ParamKind::Point => Some(Origin::Source),
        ParamKind::Length | ParamKind::Margin | ParamKind::CanvasLength => Some(Origin::Ratio),
        // 値の高さ・曲線の点（0〜1 の値どうしのコピー）・ミキサーの行（%）・正規化 4 隅（M24 段 1）・正規化ワープ格子（M24 段 2）・
        // 文字組版／ベクター塗り・縁取り・可変軸（M25 段 1）は元画像の画素座標でない
        ParamKind::Levels
        | ParamKind::Curve
        | ParamKind::MixerRow
        | ParamKind::Quad
        | ParamKind::WarpGrid
        | ParamKind::Text { .. }
        | ParamKind::IntList { .. }
        | ParamKind::FontVariations
        | ParamKind::VectorFill
        | ParamKind::TextStroke
        | ParamKind::ShapeSpec
        | ParamKind::VectorStroke
        | ParamKind::LayerEffectSpec => Some(Origin::Free),
        _ => None,
    }
}

/// 出どころの種類と引数の種類の組（設計 §3.2 の表）。
fn binds_fit(kind: BindKind, spec: &ParamSpec) -> bool {
    match kind {
        BindKind::Grid => matches!(spec.kind, ParamKind::Grid),
        BindKind::Pivot => matches!(spec.kind, ParamKind::Point),
        BindKind::Loop => matches!(spec.kind, ParamKind::FrameRange),
        BindKind::FrameMs => matches!(spec.kind, ParamKind::Int { .. }) && spec.unit == Unit::Ms,
        BindKind::Time => {
            (matches!(spec.kind, ParamKind::Int { .. }) && spec.unit == Unit::Samples)
                || matches!(spec.kind, ParamKind::FrameRange)
        }
    }
}

#[test]
fn param_origins_and_binds_follow_the_kinds() {
    let engine = Engine::new().unwrap();
    let mut failures = Vec::new();
    let mut seen_bound: Vec<(String, String)> = Vec::new();
    let mut checked = 0;
    for op in engine.registry().all() {
        let id = op.id();
        for spec in op.schema().params {
            checked += 1;
            let at = format!("{id} v{} の {}", op.version(), spec.key);
            match expected_origin(id, &spec) {
                Some(want) if spec.origin != want => {
                    failures.push(format!(
                        "{at}：origin は {want:?} のはずが {:?}",
                        spec.origin
                    ));
                }
                None if spec.origin == Origin::Ratio => {
                    failures.push(format!("{at}：この種類の引数は ratio にしません"));
                }
                _ => {}
            }
            for (i, kind) in spec.binds.iter().enumerate() {
                if !binds_fit(*kind, &spec) {
                    failures.push(format!(
                        "{at}：{kind:?} はこの種類の引数に結び付けられません"
                    ));
                }
                if spec.binds[..i].contains(kind) {
                    failures.push(format!("{at}：{kind:?} が 2 つあります"));
                }
            }
            let listed = BOUND.iter().find(|(o, k, _)| *o == id && *k == spec.key);
            match listed {
                Some((_, _, want)) if spec.binds != *want => {
                    failures.push(format!("{at}：binds は {want:?} のはずが {:?}", spec.binds));
                }
                None if !spec.binds.is_empty() => {
                    failures.push(format!(
                        "{at}：結び付けを置くなら BOUND の表に足す（{:?}）",
                        spec.binds
                    ));
                }
                _ => {}
            }
            if listed.is_some() {
                seen_bound.push((id.to_string(), spec.key.to_string()));
            }
        }
    }
    // 表の行はどれも登録表にある（消した引数の行を残さない）
    for (op, key, _) in BOUND {
        if !seen_bound.iter().any(|(o, k)| o == op && k == key) {
            failures.push(format!("BOUND の {op} の {key} が登録表にありません"));
        }
    }
    assert!(checked > 30, "{checked}");
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// フラグの確認自体が働くこと：種類ごとの規則の表を、手動で作った記述に適用する。
#[test]
fn the_rules_catch_missing_marks() {
    use kura_engine::op::spec;
    use serde_json::json;
    let rect = spec("rect", ParamKind::Rect, Unit::Px, json!({}));
    assert_eq!(expected_origin("x", &rect), Some(Origin::Source));
    let size = spec("size", ParamKind::Size, Unit::Px, json!(null));
    assert_eq!(expected_origin("x", &size), Some(Origin::Source));
    let samples = spec(
        "start",
        ParamKind::Int {
            min: 0,
            max: 1,
            step: 1,
        },
        Unit::Samples,
        json!(0),
    );
    assert_eq!(expected_origin("x", &samples), Some(Origin::Source));
    let ms = spec(
        "durationMs",
        ParamKind::Int {
            min: 1,
            max: 2,
            step: 1,
        },
        Unit::Ms,
        json!(1),
    );
    assert_eq!(expected_origin("x", &ms), None);
    assert!(binds_fit(BindKind::FrameMs, &ms));
    assert!(!binds_fit(BindKind::Time, &ms));
    assert!(binds_fit(BindKind::Time, &samples));
    let point = spec("offset", ParamKind::Point, Unit::Px, json!(null));
    assert_eq!(
        expected_origin("meta.anchor_pivot", &point),
        Some(Origin::Free)
    );
    assert_eq!(
        expected_origin("meta.set_pivot", &point),
        Some(Origin::Source)
    );
    assert!(binds_fit(BindKind::Pivot, &point));
    assert!(!binds_fit(BindKind::Grid, &point));
    let range = spec("loop", ParamKind::FrameRange, Unit::Samples, json!(null));
    assert!(binds_fit(BindKind::Loop, &range) && binds_fit(BindKind::Time, &range));
    let margin = spec("top", ParamKind::Margin, Unit::Px, json!({"px": 0}));
    assert_eq!(expected_origin("x", &margin), Some(Origin::Ratio));
}
