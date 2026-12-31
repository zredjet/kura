//! プレビューのレベル（docs/editing.md §12。段 10。E32）：[`choose_level`]・[`downscale`]・[`Engine::plan_level`]。
//!
//! - レベル k（0〜[`MAX_LEVEL`]）の値は、等倍の大きさを各軸 ⌈n/2^k⌉（[`level_size`]）にした近似。縮め方は `imaging::resample` の
//!   box（線形光・乗算済み。形式は `smooth_format`）で、等倍からレベルごとに直接作る（[`downscale`]）。縮める処理は
//!   `Reach::Resample` なので、等倍の値の変わったタイルから、縮め直すレベルのタイルが求まる（[`rescale_tiles`]・[`downscale_changed`]）。
//! - レベルの計画（[`Engine::plan_level`]）：複数入力・0 入力・分岐・合流・ダイヤモンドを含む任意の画像 DAG を 2 パスで計画する
//!   （M20 段 3。docs/editing.md §20.3）：
//!   1. **パス 1（`full_set` の決定）**：到達可能なノードから、`Preview::FullOnly`・解析を申告する `Preview::ScaledFullAnalysis` の
//!      解析入力ポート（`need_ports`）・等倍で保持すべき `Indexed8`／非画像出力ノードとその全祖先を `full_set`（レベル 0）に入れる。
//!   2. **パス 2（共有継ぎ目挿入とレベル k 構築）**：`full_set` のノードは等倍のまま共有し、`full_set`（および文書の入力）からレベル k
//!      領域へ渡る境界ポートごとに共有の `Downscale` 継ぎ目ノード（[`SEAM_NODE`] から降順で予約帯 `MAX_USER_NODE_ID` 超過に割り当て）を
//!      高々 1 つだけ挿入して後ろをレベルの形で推論し直す。`ScaledFullAnalysis` の `need_ports` は元の等倍ポートをそのまま指す。
//! - レベル 0 に落とす（[`LevelFallback`]）：量子化しない 1 枚の画像出力 1 つでない（複数出力・量子化・フレームの列・音声）、
//!   最終出力またはレベル k 領域の出力が `Indexed8`（ただし `full_set` 境界にある `Indexed8` スタンプブランチは `Downscale` で `Rgba8` に
//!   展開して合成に参加させる）、後ろのノードがレベルの値で解析を申告した（`Scaled` の申告、または `ScaledFullAnalysis` の非等倍ポート
//!   参照）、レベルの形で推論が通らない（`Skip` 以外）。大きさが内容で決まる値（trim の出力）は、上限の大きさで推論してレベルにする。
//! - 継ぎ目の値（レベルの入力）は派生の指紋（[`level_fingerprint`]：`Fingerprint::derive("level", 継ぎ目の指紋, [レベル, 規則])`）で
//!   キャッシュに入る（ほかの項目と同じく数え、使った順で追い出す。`register_external` は使わない：外の値にすると、継ぎ目が
//!   変わるたびに呼び出し側が古い縮小を外す（`unregister_external`）計算コストが要り、外し忘れると数えたまま残る）。継ぎ目までのノードの
//!   指紋はレベル 0（ノードのレベル。`PlannedNode::level`）なので、等倍の計画と同じ項目にヒットする。
//! - レベルの値は近似で、保存・一括・スポイト・解析・ダイジェストに使わない：`render`・`render_with_solver` とダイジェストを取る
//!   `render_cached` と `spoit` はレベルの計画を拒否し、範囲の描画の結果は由来 `Origin::Scaled`、レベルの計画の後ろで解析を申告できるのは
//!   等倍の継ぎ目ポートを参照する `Preview::ScaledFullAnalysis` に限る。ダイジェストを取らない `render_cached` のレベルの出力は `Value` のまま返るので、保存の経路に渡さないのは
//!   呼び出し側の規約（保存・一括は `render` を通す。docs/editing.md §12.7）。同じ文書・入力・レベルなら、スレッドの数によらず
//!   同じ値。バージョンをまたいで保つ規約はしない（ゴールデンに入れず、縮め方を変えても操作のバージョンは上げない）。
//! - メタデータ：継ぎ目の縮小は格子・ピボット・スライスをレベルの座標に写像し（割り切れない格子は消す）、`Preview::Skip` の操作
//!   （meta.*）は画素を描かずに、メタデータをレベルの座標で書く（レベルで書けなければ外す）。レベルの警告は保証しない（等倍の
//!   計画・描画の警告が正。継ぎ目の縮小は警告を出さない）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::cache::{Fingerprint, is_shape_only_empty_port};
use super::region::{Area, FrameTiles, Reach, Rects, Tiles, base_image, exact_image_size, pick_of};
use super::{Engine, NodeParts, Plan, PlannedNode, dfs_order, release_schedule};
use crate::digest::{Digest, Hasher};
use crate::doc::{NodeId, PortRef};
use crate::error::{EngineError, Issues};
use crate::geom::{IPoint, IRect, Ratio, Size, div_round_half_even};
use crate::imaging::resample::{
    Filter, resize_smooth, resize_smooth_picked, smooth_format, smooth_work,
};
use crate::mapping::{SpaceMap, TimeMap, map_image_meta_for};
use crate::monitor::Monitor;
use crate::op::{
    AnyParams, Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op,
    OpParams, ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, spec,
};
use crate::shape::{Dim, Shape, ValueKind};
use crate::value::{Image, PixelFormat, Raster, TILE, Value};

/// レベルの上限（レベル k の大きさは各軸 ⌈n/2^k⌉。24MP の 1/8 で 750×500）。
pub const MAX_LEVEL: u8 = 3;

/// 継ぎ目の縮小のノードの開始 ID（複数継ぎ目は `SEAM_NODE.0 - k` で降順に割り当てる。
/// ユーザーノードは `doc::MAX_USER_NODE_ID` 未満に制限されるため衝突しない）。
pub const SEAM_NODE: NodeId = NodeId(u32::MAX);

/// 合成継ぎ目ノードに予約する ID の最大個数（`SEAM_NODE.0 - k > doc::MAX_USER_NODE_ID` を満たす）。
const MAX_SEAMS: u32 = 0x10000;

/// 継ぎ目の縮小の操作の ID（登録表には入れない。レベルの計画の中にだけある）。
pub const DOWNSCALE_ID: &str = "kura.preview.downscale";

/// プレビューのレベルでの操作の扱い（`Op::preview`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preview {
    /// 等倍でしか描けない（既定）。このノードと全祖先を `full_set`（等倍）へ入れ、レベル k 領域との境界に共有 `Downscale` を挟む。
    FullOnly,
    /// 引数をレベルに縮めて（`Op::preview_params`）、レベルの値で描ける。レベルの形で推論が通らなければ、計画をレベル 0 に落とす。
    Scaled,
    /// 申告した解析（解像度独立なもの。`image.histogram` など）は等倍の上流値で解き（等倍指紋でキャッシュを共有）、
    /// 操作の適用はレベルの値で行う（M19 段 5・M20 段 3。docs/editing.md §12.7・§19.3・§20.3）。
    /// パス 1 で解析入力ポートとその祖先を `full_set` に入れ、境界の共有 `Downscale` を通したレベル k の値へ適用する。
    ScaledFullAnalysis,
    /// 画素は描かない（入力の画素をそのまま通す）。メタデータは `Op::preview_params` でレベルの座標に写像して書く。レベルの形で推論が
    /// 通らなければ、このノードを外したものとして描く（メタデータはレベルでは書かない）。
    Skip,
}

/// レベル `level` の長さ：⌈n / 2^level⌉（n ≥ 1 なら 1 以上）。
pub fn level_size(n: u64, level: u8) -> u64 {
    let d = 1u64.checked_shl(u32::from(level)).unwrap_or(u64::MAX);
    n.div_ceil(d)
}

/// 引数の長さ（画素）をレベル `level` に縮める：⌈n / 2^level⌉（n ≥ 1 なら 1 以上）。
pub fn scale_len(n: u32, level: u8) -> u32 {
    u32::try_from(level_size(u64::from(n), level)).unwrap_or(u32::MAX)
}

/// 座標をレベルに縮める（床）。
fn floor_shift(v: i64, level: u8) -> i64 {
    v >> u32::from(level.min(62))
}

/// 座標をレベルに縮める（天井）：⌈v / 2^level⌉ = ⌊(v + 2^level − 1) / 2^level⌋。
fn ceil_shift(v: i64, level: u8) -> i64 {
    let k = u32::from(level.min(62));
    v.saturating_add((1i64 << k) - 1) >> k
}

/// 矩形をレベル `level` に縮める：始まりは床、終わりは天井（元の矩形を覆う。幅・高さが 1 以上なら 1 以上のまま）。
pub fn scale_rect(r: IRect, level: u8) -> IRect {
    let (x0, y0) = (floor_shift(r.x, level), floor_shift(r.y, level));
    let (x1, y1) = (ceil_shift(r.right(), level), ceil_shift(r.bottom(), level));
    let len = |a: i64, b: i64, orig: u32| -> u32 {
        if orig == 0 {
            return 0;
        }
        u32::try_from(b.saturating_sub(a))
            .unwrap_or(u32::MAX)
            .max(1)
    };
    IRect::new(x0, y0, len(x0, x1, r.w), len(y0, y1, r.h))
}

/// 矩形を大きさ `w × h` の画像の中に収める（幅・高さは 1 以上。`w`・`h` が 0 ならそのまま）。入力の中に収める必要のある操作
/// （crop）の `preview_params` が使う（レベルの入力に収める規約。docs/editing.md §7.1）。
pub fn clamp_rect(r: IRect, w: u32, h: u32) -> IRect {
    if w == 0 || h == 0 {
        return r;
    }
    let (w, h) = (i64::from(w), i64::from(h));
    let x0 = r.x.clamp(0, w - 1);
    let y0 = r.y.clamp(0, h - 1);
    let x1 = r.right().clamp(x0 + 1, w);
    let y1 = r.bottom().clamp(y0 + 1, h);
    IRect::new(
        x0,
        y0,
        u32::try_from(x1 - x0).unwrap_or(1),
        u32::try_from(y1 - y0).unwrap_or(1),
    )
}

/// 点をレベル `level` に縮める（x / 2^level を偶数への丸めで）。
pub fn scale_point(p: IPoint, level: u8) -> IPoint {
    let d = 1i128 << u32::from(level.min(62));
    let s = |v: i64| div_round_half_even(i128::from(v), d).unwrap_or(floor_shift(v, level));
    IPoint {
        x: s(p.x),
        y: s(p.y),
    }
}

/// 1 枚の画像の形の大きさの上限（大きさが決まっていなければ取りうる最大。画像でなければ None）。レベルの入力に収める
/// `preview_params` が使う。
pub fn image_bounds(s: &Shape) -> Option<(u32, u32)> {
    match *s {
        Shape::Image { w, h, .. } => Some((
            u32::try_from(w.max()).unwrap_or(u32::MAX),
            u32::try_from(h.max()).unwrap_or(u32::MAX),
        )),
        _ => None,
    }
}

/// 長さをレベル `level` に割り切れるときだけ縮める（2^level で割り切れなければ None）。格子をレベルの座標に写像するのに使う
/// （`mapping::map_grid` の倍率の写像方法と同じく、割り切れない格子は写像しない）。
pub fn scale_exact(n: u32, level: u8) -> Option<u32> {
    let d = 1u32.checked_shl(u32::from(level))?;
    n.is_multiple_of(d).then_some(n / d)
}

/// 形をレベル `level` に縮める（画像・フレームの列の大きさを各軸 [`level_size`] に。音声はそのまま）。
pub fn level_shape(s: &Shape, level: u8) -> Shape {
    let dim = |d: Dim| match d {
        Dim::Exact(n) => Dim::Exact(level_size(n, level)),
        Dim::AtMost(n) => Dim::AtMost(level_size(n, level)),
    };
    match *s {
        Shape::Image { w, h, fmt } => Shape::Image {
            w: dim(w),
            h: dim(h),
            fmt,
        },
        Shape::Frames {
            count,
            w,
            h,
            fmt,
            full,
        } => Shape::Frames {
            count,
            w: dim(w),
            h: dim(h),
            fmt,
            full,
        },
        Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => *s,
    }
}

/// レベルの選び方の手がかり（呼び出し側が渡す。エンジンは内容を見て判定しない）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LevelHint {
    /// ドット絵として扱う（M11 の判定。等倍で描く）。
    pub pixel_art: bool,
}

/// レベルを選ぶ（純粋な関数）：`full` は等倍の出力の形、`need` は表示に要る装置の画素（CSS px × DPR × 拡大率）。ドット絵の指定・
/// Indexed8・フレームの列・音声・大きさの決まっていない形は 0。ほかは、各軸が `need` を下回らない最も粗いレベル（上限
/// [`MAX_LEVEL`]）。方針（ドラッグ中は粗いレベル、止まったら細かいレベルかレベル 0 の範囲）は呼び出し側が持つ。
pub fn choose_level(full: &Shape, need: Size, hint: LevelHint) -> u8 {
    if hint.pixel_art {
        return 0;
    }
    let Shape::Image {
        w: Dim::Exact(w),
        h: Dim::Exact(h),
        fmt,
    } = *full
    else {
        return 0;
    };
    if fmt == PixelFormat::Indexed8 {
        return 0;
    }
    (0..=MAX_LEVEL)
        .rev()
        .find(|k| level_size(w, *k) >= u64::from(need.w) && level_size(h, *k) >= u64::from(need.h))
        .unwrap_or(0)
}

/// 等倍の画素をレベル `level` に縮める（`resize_smooth` の box・線形光。大きさは各軸 ⌈n/2^level⌉、形式は `smooth_format`）。
/// `region` があれば、そのタイル（レベルの値のタイル）だけを描き、ほかは前のレベルの値のタイルを共有するか無効なタイルにする
/// （描いたタイルは全体を縮めたものと同じ値。同じ閉包）。
pub fn downscale(
    px: &Raster,
    level: u8,
    mon: &dyn Monitor,
    region: Option<(&Tiles, Option<&Raster>)>,
) -> Result<Raster, EngineError> {
    let (w, h) = level_dims(px.width(), px.height(), level);
    match region {
        None => resize_smooth(px, w, h, Filter::Box, mon),
        Some((pick, base)) => resize_smooth_picked(px, w, h, Filter::Box, mon, pick, base),
    }
}

/// レベルの大きさ（各軸 ⌈n/2^level⌉）。
fn level_dims(w: u32, h: u32, level: u8) -> (u32, u32) {
    (scale_len(w, level), scale_len(h, level))
}

/// 等倍の値が `prev` から `next` に変わったとき、縮め直すレベル `level` のタイル（値のタイル [`TILE`]）。内容の変わりうる等倍の
/// タイルは、タイルの実体の同一性（`Raster::shares_tile`）で求め、`Reach::Resample` でレベルへ写像する。大きさ・形式・パレットが
/// 違えば None（全体を縮め直す）。
pub fn rescale_tiles(prev: &Raster, next: &Raster, level: u8) -> Option<Tiles> {
    if prev.width() != next.width()
        || prev.height() != next.height()
        || prev.format() != next.format()
        || prev.palette() != next.palette()
    {
        return None;
    }
    let in_size = Size {
        w: next.width(),
        h: next.height(),
    };
    let (lw, lh) = level_dims(in_size.w, in_size.h, level);
    let mut changed = Rects::new();
    for ty in 0..next.tiles_y() {
        for tx in 0..next.tiles_x() {
            if !next.shares_tile(prev, tx, ty) || prev.is_hole(tx, ty) || next.is_hole(tx, ty) {
                changed.push(next.tile_rect(tx, ty));
            }
        }
    }
    let reach = Reach::Resample {
        filter: Filter::Box,
        in_size,
        out_size: Size { w: lw, h: lh },
    };
    let area = reach.forward(&Area::frame(0, changed));
    Some(match area.frame_rects(0) {
        Some(r) => Tiles::covering(lw, lh, TILE, &r, IPoint { x: 0, y: 0 }),
        None if area.is_empty() => Tiles::none(lw, lh, TILE),
        None => Tiles::all(lw, lh, TILE),
    })
}

/// 等倍の値が `prev_full` から `next_full` に変わったとき、前のレベルの値 `prev_level`（`prev_full` を縮めたもの）から、変わった
/// タイルだけを縮め直す（[`rescale_tiles`]。ほかのタイルは `prev_level` と共有する）。値は `downscale(next_full)` と同じ。
/// 形が違えば全体を縮め直す。
pub fn downscale_changed(
    prev_full: &Raster,
    prev_level: &Raster,
    next_full: &Raster,
    level: u8,
    mon: &dyn Monitor,
) -> Result<Raster, EngineError> {
    let (lw, lh) = level_dims(next_full.width(), next_full.height(), level);
    let same_level = prev_level.width() == lw
        && prev_level.height() == lh
        && prev_level.format() == smooth_format(next_full.format())
        && prev_level.palette().is_none();
    match rescale_tiles(prev_full, next_full, level) {
        Some(pick) if same_level => {
            downscale(next_full, level, mon, Some((&pick, Some(prev_level))))
        }
        _ => downscale(next_full, level, mon, None),
    }
}

/// 継ぎ目の縮小の値の指紋（レベルの入力。`Fingerprint::derive("level", 継ぎ目の指紋, [レベル, 規則])`）。規則はメタデータの写像方法を選ぶ。
pub fn level_fingerprint(seam: Fingerprint, level: u8, rules: u32) -> Fingerprint {
    let mut args = vec![level];
    args.extend_from_slice(&rules.to_le_bytes());
    Fingerprint::derive("level", seam, &args)
}

/// 継ぎ目の縮小のノードのキー（レベルごとに決まる。指紋は [`level_fingerprint`] で求める）。
pub(crate) fn seam_key(level: u8) -> Digest {
    Hasher::new("kura-preview-seam-v1").u8(level).finish()
}

/// 継ぎ目の縮小の引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DownscaleParams {
    pub(crate) level: u8,
}

impl OpParams for DownscaleParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "level",
                ParamKind::Int {
                    min: 0,
                    max: i64::from(MAX_LEVEL),
                    step: 1,
                },
                Unit::None,
                json!(1),
            )],
        }
    }
}

/// 継ぎ目の縮小（レベルの計画の中にだけ置く操作。登録表には入れない）：等倍の画像をレベルに縮め、メタデータをレベルの座標に写像する
/// （写像できない格子・はみ出した点は消す。レベルの警告は保証しないので出さない）。
pub(crate) struct Downscale;

/// 縮小の写像方法（入力からレベルの大きさへの倍率）。
fn downscale_space(w: u32, h: u32, lw: u32, lh: u32) -> SpaceMap {
    SpaceMap::Scale {
        sx: Ratio { num: lw, den: w },
        sy: Ratio { num: lh, den: h },
        out: Size { w: lw, h: lh },
    }
}

/// 縮小の本体（全体か、`region` のタイルだけ）。
fn downscale_value(
    p: &DownscaleParams,
    inputs: &[&Value],
    cx: &mut ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Applied, EngineError> {
    cx.check()?;
    let Some(Value::Image(img)) = inputs.first() else {
        return Err(EngineError::Internal(
            "継ぎ目の縮小の入力が画像ではありません".into(),
        ));
    };
    let (w, h) = (img.px.width(), img.px.height());
    let (lw, lh) = level_dims(w, h, p.level);
    let px = match region {
        None => downscale(&img.px, p.level, cx.mon, None)?,
        Some((tiles, base)) => {
            let pick = pick_of(tiles, 0, lw, lh);
            downscale(&img.px, p.level, cx.mon, Some((&pick, base_image(base)?)))?
        }
    };
    let space = downscale_space(w, h, lw, lh);
    // レベルの警告は保証しない（等倍の計画・描画の警告が正）ので、写像したときの警告は出さない
    let (meta, _warnings) = map_image_meta_for(cx.rules, &img.meta, Size { w, h }, &space)?;
    Ok(Applied {
        value: Value::Image(Arc::new(Image { px, meta })),
        space: Some(space),
        time: None,
        state: None,
    })
}

impl Op for Downscale {
    const ID: &'static str = DOWNSCALE_ID;
    const VERSION: u16 = 1;
    type Params = DownscaleParams;

    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "image",
                accepts: &[ValueKind::Image],
                optional: false,
            }],
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Write,
        }
    }

    fn infer(p: &DownscaleParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        let Some(Shape::Image { w, h, fmt }) = inputs.first().copied() else {
            return Err(Issues::one(crate::error::Issue::error(
                crate::error::IssueCode::BadInput,
                "継ぎ目の縮小は 1 枚の画像にだけ適用できます",
            )));
        };
        let dim = |d: Dim| match d {
            Dim::Exact(n) => Dim::Exact(level_size(n, p.level)),
            Dim::AtMost(n) => Dim::AtMost(level_size(n, p.level)),
        };
        // 大きさが内容で決まる値（trim の出力）は、写像方法を実行で決める
        let space = match exact_image_size(&inputs[0]) {
            Some(size) => {
                let (lw, lh) = level_dims(size.w, size.h, p.level);
                downscale_space(size.w, size.h, lw, lh)
            }
            None => SpaceMap::Unknown,
        };
        Ok(Inferred {
            shape: Shape::Image {
                w: dim(w),
                h: dim(h),
                fmt: smooth_format(fmt),
            },
            space,
            time: TimeMap::Identity,
            cost: w.max().saturating_mul(h.max()),
        })
    }

    fn apply(
        p: &DownscaleParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        downscale_value(p, inputs, cx, None)
    }

    fn work_bytes(p: &DownscaleParams, inputs: &[Shape], _out: &Shape) -> Work {
        let Some((size, fmt)) = inputs
            .first()
            .and_then(|s| Some((exact_image_size(s)?, image_format(s)?)))
        else {
            return Work::ZERO;
        };
        let (lw, lh) = level_dims(size.w, size.h, p.level);
        let (shared, per_task) = smooth_work(
            u64::from(size.w),
            u64::from(size.h),
            fmt.bytes_per_pixel() as u64,
            u64::from(lw),
            u64::from(lh),
            Filter::Box,
        );
        Work { shared, per_task }
    }

    fn examples() -> Vec<Example<DownscaleParams>> {
        // 登録表に入れないので、適合テスト・ゴールデンの例は持たない（preview.rs のテストで照合する）
        Vec::new()
    }

    const REGION: bool = true;

    fn reach(p: &DownscaleParams, inputs: &[Shape]) -> Reach {
        match inputs.first().and_then(exact_image_size) {
            Some(in_size) => {
                let (lw, lh) = level_dims(in_size.w, in_size.h, p.level);
                Reach::Resample {
                    filter: Filter::Box,
                    in_size,
                    out_size: Size { w: lw, h: lh },
                }
            }
            None => Reach::Global,
        }
    }

    fn apply_region(
        p: &DownscaleParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(downscale_value(p, inputs, cx, Some((tiles, base))))
    }
}

/// 画像の形の形式。
fn image_format(s: &Shape) -> Option<PixelFormat> {
    match *s {
        Shape::Image { fmt, .. } => Some(fmt),
        _ => None,
    }
}

/// レベルの計画にできず、レベル 0（等倍の計画）に落ちた理由。
#[derive(Debug, Clone, PartialEq)]
pub enum LevelFallback {
    /// 出力・継ぎ目・後ろの値が量子化なしの 1 枚の画像 1 つでない（複数出力・量子化・フレームの列・音声）。
    NotImage(NodeId),
    /// 最終出力またはレベル k 領域の値が Indexed8（パレットの番号の意味を等倍と同じに保つ）。
    Indexed(NodeId),
    /// 後ろのノードが解析を申告した（レベルの値は解析に使わない）。
    Analysis(NodeId),
    /// レベルの形で推論が通らない Scaled / ScaledFullAnalysis の操作、または継ぎ目数上限超過
    /// （今の登録表の操作では届かない。`palette.replace` は中間ブランチなら `full_set`・最終出力なら
    /// [`LevelFallback::Indexed`] に入る）。
    Infer { node: NodeId, issues: Issues },
}

/// レベルの計画（[`Engine::plan_level`] の結果）。
#[derive(Clone)]
pub struct LevelPlan {
    /// 計画（レベルは `plan.level()`。レベル 0 に落ちたら等倍の計画のコピー）。
    pub plan: Plan,
    /// 単一継ぎ目互換の補助：継ぎ目が 1 つだけで、その元がノード（`PortRef::Node`）ならその ID。
    /// 入力をそのまま縮める・継ぎ目が 0 個・複数継ぎ目・レベル 0 は `None`（全継ぎ目は [`Self::seams`] を参照）。
    pub seam: Option<NodeId>,
    /// 挿入したすべての `Downscale` 継ぎ目（`(等倍側の元ポート, 合成された Downscale ノード ID)`、挿入順）。
    /// レベル 0（およびレベル 0 に落ちた計画）は空。
    pub seams: Vec<(PortRef, NodeId)>,
    /// レベル 0 に落ちた理由（落ちなければ None。レベル 0 を求めたときも None）。
    pub fallback: Option<LevelFallback>,
}

impl std::fmt::Debug for LevelPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LevelPlan")
            .field("level", &self.plan.level())
            .field("seam", &self.seam)
            .field("seams", &self.seams)
            .field("fallback", &self.fallback)
            .finish()
    }
}

/// パス 2 で境界出力ポートごとの共有 `Downscale` 継ぎ目と、`full_set` 側 `Reach::Empty` ポート用の
/// 0 入力 `image.blank` ダミーキャリアを組み立てる補助（M20 段 3・M21 段 1）。
struct SeamBuilder<'a> {
    level: u8,
    limits: &'a crate::limits::Limits,
    cx: InferCx<'a>,
    downscale_op: Arc<dyn crate::op::DynOp>,
    downscale_params: Arc<AnyParams>,
    downscale_key: Digest,
    blank_op: Arc<dyn crate::op::DynOp>,
    next_reserved: u32,
    nodes: Vec<Arc<PlannedNode>>,
    seam_map: BTreeMap<PortRef, (NodeId, Shape)>,
    seams: Vec<(PortRef, NodeId)>,
    blank_carriers: BTreeMap<(u32, u32, PixelFormat), NodeId>,
}

impl<'a> SeamBuilder<'a> {
    fn new(level: u8, limits: &'a crate::limits::Limits, cap: usize) -> Self {
        Self {
            level,
            limits,
            cx: InferCx { limits },
            downscale_op: crate::op::entry::<Downscale>(),
            downscale_params: Arc::new(DownscaleParams { level }),
            downscale_key: seam_key(level),
            blank_op: crate::op::entry::<crate::ops::image::blank::Blank>(),
            next_reserved: 0,
            nodes: Vec::with_capacity(cap),
            seam_map: BTreeMap::new(),
            seams: Vec::new(),
            blank_carriers: BTreeMap::new(),
        }
    }

    fn alloc_reserved_id(&mut self) -> Result<NodeId, LevelFallback> {
        if self.next_reserved >= MAX_SEAMS {
            return Err(LevelFallback::Infer {
                node: SEAM_NODE,
                issues: Issues::one(crate::error::Issue::error(
                    crate::error::IssueCode::TooLarge,
                    "プレビューのレベルの継ぎ目が多すぎます",
                )),
            });
        }
        let id = NodeId(SEAM_NODE.0 - self.next_reserved);
        self.next_reserved += 1;
        Ok(id)
    }

    /// 等倍ポート `src`（形 `src_shape`）の共有 `Downscale` 継ぎ目を返す（未作成なら生成して `nodes` へ追加する）。
    /// `Indexed8` は `Downscale`（`smooth_format`）が `Rgba8` へ展開するため境界通過を許す。
    fn ensure_seam(
        &mut self,
        src: PortRef,
        src_shape: Shape,
    ) -> Result<Result<(NodeId, Shape), LevelFallback>, EngineError> {
        if let Some(&existing) = self.seam_map.get(&src) {
            return Ok(Ok(existing));
        }
        let src_blame = match src {
            PortRef::Node { id } => id,
            PortRef::Input { .. } => SEAM_NODE,
        };
        if !matches!(src_shape, Shape::Image { .. }) {
            return Ok(Err(LevelFallback::NotImage(src_blame)));
        }
        let seam_id = match self.alloc_reserved_id() {
            Ok(id) => id,
            Err(f) => return Ok(Err(f)),
        };
        let inferred =
            match self
                .downscale_op
                .infer(self.downscale_params.as_ref(), &[src_shape], &self.cx)
            {
                Ok(i) => i,
                Err(issues) => {
                    return Ok(Err(LevelFallback::Infer {
                        node: seam_id,
                        issues,
                    }));
                }
            };
        if let Err(why) = self.limits.check(&inferred.shape) {
            return Ok(Err(LevelFallback::Infer {
                node: seam_id,
                issues: Issues::one(crate::error::Issue::error(
                    crate::error::IssueCode::TooLarge,
                    why,
                )),
            }));
        }
        let seam_shape = inferred.shape;
        self.nodes.push(Arc::new(PlannedNode {
            id: seam_id,
            op: self.downscale_op.clone(),
            params: self.downscale_params.clone(),
            key: self.downscale_key,
            inputs: vec![src],
            seed: 0,
            enabled: true,
            lifted: false,
            inferred,
            needs: Vec::new(),
            need_ports: Vec::new(),
            level: self.level,
        }));
        self.seam_map.insert(src, (seam_id, seam_shape));
        self.seams.push((src, seam_id));
        Ok(Ok((seam_id, seam_shape)))
    }

    /// `full_set` 内ノードの `Reach::Empty` ポートが縮小側ノードを指すときの 0 入力 `image.blank` ダミーキャリアを返す
    /// （全タイル `Tile::Zero`・ヒープ 0 B。同一 `(w, h, fmt)` は共有する。M21 段 1）。
    fn ensure_blank_carrier(
        &mut self,
        w: u32,
        h: u32,
        fmt: PixelFormat,
    ) -> Result<Result<NodeId, LevelFallback>, EngineError> {
        let cache_key = (w, h, fmt);
        if let Some(&id) = self.blank_carriers.get(&cache_key) {
            return Ok(Ok(id));
        }
        let carrier_id = match self.alloc_reserved_id() {
            Ok(id) => id,
            Err(f) => return Ok(Err(f)),
        };
        let color = if fmt.has_alpha() {
            [0, 0, 0, 0]
        } else {
            [0, 0, 0, 255]
        };
        let params = crate::ops::image::blank::BlankParams {
            width: w,
            height: h,
            format: fmt,
            color,
        };
        let params_json = self.blank_op.params_json(&params)?;
        let params_fp = crate::op::params_digest(&self.blank_op.schema(), &params_json)?;
        let key = crate::op::node_key(
            crate::ops::image::blank::Blank::ID,
            crate::ops::image::blank::Blank::VERSION,
            &params_fp,
            0,
            true,
        );
        let inferred = match self.blank_op.infer(&params, &[], &self.cx) {
            Ok(i) => i,
            Err(issues) => {
                return Ok(Err(LevelFallback::Infer {
                    node: carrier_id,
                    issues,
                }));
            }
        };
        if let Err(why) = self.limits.check(&inferred.shape) {
            return Ok(Err(LevelFallback::Infer {
                node: carrier_id,
                issues: Issues::one(crate::error::Issue::error(
                    crate::error::IssueCode::TooLarge,
                    why,
                )),
            }));
        }
        self.nodes.push(Arc::new(PlannedNode {
            id: carrier_id,
            op: self.blank_op.clone(),
            params: Arc::new(params),
            key,
            inputs: Vec::new(),
            seed: 0,
            enabled: true,
            lifted: false,
            inferred,
            needs: Vec::new(),
            need_ports: Vec::new(),
            level: 0,
        }));
        self.blank_carriers.insert(cache_key, carrier_id);
        Ok(Ok(carrier_id))
    }
}

impl Engine {
    /// 等倍の計画 `plan` から、レベル `level`（0〜[`MAX_LEVEL`]）のプレビューの計画を作る（描かない。モジュールの説明の規則）。
    /// レベルの計画にできなければレベル 0 に落とす（`fallback` に理由）。別のエンジンの計画・レベルの計画は `Internal`・`Unsupported`。
    pub fn plan_level(&self, plan: &Plan, level: u8) -> Result<LevelPlan, EngineError> {
        if plan.engine != self.token {
            return Err(EngineError::Internal(
                "別のエンジンで作った計画です（キャッシュの指紋が登録表に縛られないため）".into(),
            ));
        }
        if plan.level != 0 {
            return Err(EngineError::Unsupported(
                "レベルの計画は等倍の計画から作ります".into(),
            ));
        }
        if level > MAX_LEVEL {
            return Err(EngineError::Unsupported(format!(
                "レベルは 0〜{MAX_LEVEL} です（{level}）"
            )));
        }
        if level == 0 {
            return Ok(LevelPlan {
                plan: plan.clone(),
                seam: None,
                seams: Vec::new(),
                fallback: None,
            });
        }
        match self.level_plan(plan, level)? {
            Ok(lp) => Ok(lp),
            Err(fallback) => Ok(LevelPlan {
                plan: plan.clone(),
                seam: None,
                seams: Vec::new(),
                fallback: Some(fallback),
            }),
        }
    }

    /// 分岐 DAG から 2 パスでレベルの計画を組む（レベル 0 に落ちるなら理由を返す）。
    fn level_plan(
        &self,
        plan: &Plan,
        level: u8,
    ) -> Result<Result<LevelPlan, LevelFallback>, EngineError> {
        // 量子化しない 1 枚の画像出力 1 つだけを対象とする（複数出力・量子化・フレームの列・音声は NotImage）
        let [(out_id, out_from, out_full_shape, quantize)] = plan.outputs.as_slice() else {
            return Ok(Err(LevelFallback::NotImage(SEAM_NODE)));
        };
        if quantize.is_some() {
            return Ok(Err(LevelFallback::NotImage(SEAM_NODE)));
        }
        let out_blame = match *out_from {
            PortRef::Node { id } => id,
            PortRef::Input { .. } => SEAM_NODE,
        };
        match out_full_shape {
            Shape::Frames { .. } | Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
                return Ok(Err(LevelFallback::NotImage(out_blame)));
            }
            Shape::Image { .. } => {}
        }

        // 出力から到達可能なノードのみを対象にする（無効ノードの全入力も辿り fingerprints の参照整合を保つ）
        let node_map: BTreeMap<NodeId, &Arc<PlannedNode>> =
            plan.nodes.iter().map(|n| (n.id, n)).collect();
        let mut reachable: BTreeSet<NodeId> = BTreeSet::new();
        let mut stack: Vec<NodeId> = Vec::new();
        if let PortRef::Node { id } = *out_from {
            stack.push(id);
        }
        while let Some(id) = stack.pop() {
            if !reachable.insert(id) {
                continue;
            }
            if let Some(n) = node_map.get(&id) {
                for r in n.inputs.iter().chain(&n.need_ports) {
                    if let PortRef::Node { id: prev } = *r {
                        stack.push(prev);
                    }
                }
            }
        }

        // 最終出力が Indexed8 のときはパレット番号の意味を保つためレベル 0 に落とす
        if matches!(
            out_full_shape,
            Shape::Image {
                fmt: PixelFormat::Indexed8,
                ..
            }
        ) {
            let mut blame = out_blame;
            for n in &plan.nodes {
                if !reachable.contains(&n.id) || !n.enabled {
                    continue;
                }
                if matches!(
                    n.inferred.shape,
                    Shape::Image {
                        fmt: PixelFormat::Indexed8,
                        ..
                    }
                ) && n.op.preview(n.params.as_ref())? == Preview::FullOnly
                {
                    blame = n.id;
                }
            }
            return Ok(Err(LevelFallback::Indexed(blame)));
        }

        // パス 1：等倍必須ノード集合 full_set を決定（シードを蒔き、逆位相順 1 走査で全祖先へ閉じる）
        let mut full_set: BTreeSet<NodeId> = BTreeSet::new();
        for n in &plan.nodes {
            if !reachable.contains(&n.id) {
                continue;
            }
            // 中間の非画像・Indexed8 出力ノード（例：Indexed8 スタンプブランチの palette.replace）は等倍のまま評価し、
            // 非 Indexed8 消費先との境界で Downscale（Indexed8 → Rgba8）へ通す
            let must_full_shape = matches!(
                n.inferred.shape,
                Shape::Frames { .. }
                    | Shape::Audio { .. }
                    | Shape::Font { .. }
                    | Shape::Lut { .. }
                    | Shape::Image {
                        fmt: PixelFormat::Indexed8,
                        ..
                    }
            );
            if must_full_shape {
                full_set.insert(n.id);
                continue;
            }
            if !n.enabled {
                continue;
            }
            match n.op.preview(n.params.as_ref())? {
                Preview::FullOnly => {
                    full_set.insert(n.id);
                }
                Preview::ScaledFullAnalysis if !n.needs.is_empty() => {
                    for r in &n.need_ports {
                        if let PortRef::Node { id } = *r {
                            full_set.insert(id);
                        }
                    }
                }
                Preview::Scaled | Preview::ScaledFullAnalysis | Preview::Skip => {}
            }
        }
        let full_port_shape = |r: &PortRef| -> Result<Shape, EngineError> {
            match r {
                PortRef::Input { id } => plan
                    .inputs
                    .get(id)
                    .copied()
                    .ok_or_else(|| EngineError::Internal("計画の入力の形がありません".into())),
                PortRef::Node { id } => node_map
                    .get(id)
                    .map(|n| n.inferred.shape)
                    .ok_or_else(|| EngineError::Internal("計画のノードの形がありません".into())),
            }
        };
        for n in plan.nodes.iter().rev() {
            if !full_set.contains(&n.id) {
                continue;
            }
            if n.enabled {
                let in_shapes: Vec<Shape> = n
                    .inputs
                    .iter()
                    .map(&full_port_shape)
                    .collect::<Result<_, _>>()?;
                for (k, r) in n.inputs.iter().enumerate() {
                    if is_shape_only_empty_port(n, &in_shapes, k)? {
                        continue;
                    }
                    if let PortRef::Node { id } = *r {
                        full_set.insert(id);
                    }
                }
            } else {
                for r in &n.inputs {
                    if let PortRef::Node { id } = *r {
                        full_set.insert(id);
                    }
                }
            }
            for r in &n.need_ports {
                if let PortRef::Node { id } = *r {
                    full_set.insert(id);
                }
            }
        }
        let is_full_port = |r: &PortRef| -> bool {
            match r {
                PortRef::Input { .. } => true,
                PortRef::Node { id } => full_set.contains(id),
            }
        };

        // パス 2：位相順に full_set は等倍のまま共有（Reach::Empty の縮小側参照だけ 0 入力 image.blank ダミーキャリアへ
        // 差し替え）、境界ポートごとに共有 Downscale を高々 1 つ挿入しレベル k を組む
        let mut builder = SeamBuilder::new(level, &self.limits, reachable.len() + 2);
        let mut scaled_shapes: BTreeMap<NodeId, Shape> = BTreeMap::new();

        for n in &plan.nodes {
            if !reachable.contains(&n.id) {
                continue;
            }
            if full_set.contains(&n.id) {
                let needs_carrier = n.enabled && n.inputs.iter().any(|src| !is_full_port(src));
                if !needs_carrier {
                    builder.nodes.push(Arc::clone(n));
                    continue;
                }
                let mut cloned = (**n).clone();
                for (k, src) in n.inputs.iter().enumerate() {
                    if is_full_port(src) {
                        continue;
                    }
                    let Shape::Image {
                        w: Dim::Exact(w),
                        h: Dim::Exact(h),
                        fmt,
                    } = full_port_shape(src)?
                    else {
                        return Err(EngineError::Internal(
                            "等倍ノードの Reach::Empty 入力が確定寸法の画像ではありません".into(),
                        ));
                    };
                    let (Ok(w), Ok(h)) = (u32::try_from(w), u32::try_from(h)) else {
                        return Err(EngineError::Internal(
                            "等倍ダミーキャリアの寸法が u32 を超えました".into(),
                        ));
                    };
                    let carrier_id = match builder.ensure_blank_carrier(w, h, fmt)? {
                        Ok(id) => id,
                        Err(f) => return Ok(Err(f)),
                    };
                    cloned.inputs[k] = PortRef::Node { id: carrier_id };
                }
                builder.nodes.push(Arc::new(cloned));
                continue;
            }
            let mut mapped_inputs = Vec::with_capacity(n.inputs.len());
            let mut in_shapes = Vec::with_capacity(n.inputs.len());
            let mut full_shapes = Vec::with_capacity(n.inputs.len());
            for src in &n.inputs {
                let f_shape = full_port_shape(src)?;
                full_shapes.push(f_shape);
                if is_full_port(src) {
                    if matches!(f_shape, Shape::Font { .. } | Shape::Lut { .. }) {
                        // フォント・3D LUT 入力は無縮小素通し（Downscale 継ぎ目を挟まず Preview::Scaled ノードへ直接渡す）
                        mapped_inputs.push(*src);
                        in_shapes.push(f_shape);
                    } else {
                        let (seam_id, seam_shape) = match builder.ensure_seam(*src, f_shape)? {
                            Ok(pair) => pair,
                            Err(f) => return Ok(Err(f)),
                        };
                        mapped_inputs.push(PortRef::Node { id: seam_id });
                        in_shapes.push(seam_shape);
                    }
                } else if let PortRef::Node { id } = *src {
                    let s_shape = *scaled_shapes.get(&id).ok_or_else(|| {
                        EngineError::Internal("レベルの計画の入力ノードの形がありません".into())
                    })?;
                    mapped_inputs.push(*src);
                    in_shapes.push(s_shape);
                }
            }
            let node = match self.level_node(
                n,
                level,
                &mapped_inputs,
                &in_shapes,
                &full_shapes,
                &full_set,
                &builder.cx,
            )? {
                Ok(node) => node,
                Err(f) => return Ok(Err(f)),
            };
            if let Err(f) = level_value(&node.inferred.shape, n.id) {
                return Ok(Err(f));
            }
            scaled_shapes.insert(n.id, node.inferred.shape);
            builder.nodes.push(Arc::new(node));
        }

        let (final_out_port, final_out_shape) = if is_full_port(out_from) {
            let f_shape = full_port_shape(out_from)?;
            let (seam_id, seam_shape) = match builder.ensure_seam(*out_from, f_shape)? {
                Ok(pair) => pair,
                Err(f) => return Ok(Err(f)),
            };
            (PortRef::Node { id: seam_id }, seam_shape)
        } else if let PortRef::Node { id } = *out_from {
            let s_shape = *scaled_shapes.get(&id).ok_or_else(|| {
                EngineError::Internal("レベルの計画の出力ノードの形がありません".into())
            })?;
            (*out_from, s_shape)
        } else {
            return Err(EngineError::Internal(
                "出力ポートの解決に失敗しました".into(),
            ));
        };

        // ダミーキャリア差し替えで出力から未到達になった縮小側ノード・未使用継ぎ目を落とす
        let built_map: BTreeMap<NodeId, &Arc<PlannedNode>> =
            builder.nodes.iter().map(|n| (n.id, n)).collect();
        let mut live: BTreeSet<NodeId> = BTreeSet::new();
        let mut live_stack: Vec<NodeId> = Vec::new();
        if let PortRef::Node { id } = final_out_port {
            live_stack.push(id);
        }
        while let Some(id) = live_stack.pop() {
            if !live.insert(id) {
                continue;
            }
            if let Some(n) = built_map.get(&id) {
                for r in n.inputs.iter().chain(&n.need_ports) {
                    if let PortRef::Node { id: prev } = *r {
                        live_stack.push(prev);
                    }
                }
            }
        }
        builder.nodes.retain(|n| live.contains(&n.id));
        builder.seams.retain(|(_, id)| live.contains(id));

        let seam = match builder.seams.as_slice() {
            [(PortRef::Node { id }, _)] => Some(*id),
            _ => None,
        };
        let outputs = vec![(*out_id, final_out_port, final_out_shape, None)];
        let nodes = dfs_order(builder.nodes, &outputs);
        let release = release_schedule(&nodes, &outputs);
        Ok(Ok(LevelPlan {
            plan: Plan {
                rules: plan.rules,
                inputs: plan.inputs.clone(),
                input_files: plan.input_files.clone(),
                nodes,
                outputs,
                primary: plan.primary,
                release,
                level,
                engine: self.token,
                // レベルの計画は差分の計画の土台にしない（compile_snapshot はレベル 0 の計画だけを使う）
                source: None,
                working_color_space: plan.working_color_space,
            },
            seam,
            seams: builder.seams,
            fallback: None,
        }))
    }

    /// レベル k 領域のノード 1 つをレベルの形で作り直す：外したノードは入力 0 の形をそのまま通し、Scaled は引数を縮めて推論し直す
    /// （通らなければレベル 0 に落ちる）。Skip は同じく作り直し、通らなければ外したものにする。解析を申告するなら原則レベル 0 に落ちるが、
    /// `ScaledFullAnalysis` で解析対象の元ポートがすべて等倍（入力または `full_set` 内）なら、その等倍ポートを `need_ports` に結ぶ。
    #[allow(clippy::too_many_arguments)]
    fn level_node(
        &self,
        n: &PlannedNode,
        level: u8,
        mapped_inputs: &[PortRef],
        in_shapes: &[Shape],
        full_shapes: &[Shape],
        full_set: &BTreeSet<NodeId>,
        cx: &InferCx<'_>,
    ) -> Result<Result<PlannedNode, LevelFallback>, EngineError> {
        let pass = || -> Result<PlannedNode, EngineError> {
            let shape = in_shapes
                .first()
                .copied()
                .ok_or_else(|| EngineError::Internal("外したノードに入力がありません".into()))?;
            Ok(PlannedNode {
                id: n.id,
                op: n.op.clone(),
                params: n.params.clone(),
                key: n.key,
                inputs: mapped_inputs.to_vec(),
                seed: n.seed,
                enabled: false,
                lifted: false,
                inferred: Inferred {
                    shape,
                    space: SpaceMap::Identity,
                    time: TimeMap::Identity,
                    cost: 0,
                },
                needs: Vec::new(),
                need_ports: Vec::new(),
                level,
            })
        };
        if !n.enabled {
            return Ok(Ok(pass()?));
        }
        let mode = n.op.preview(n.params.as_ref())?;
        let need_shapes = if mode == Preview::ScaledFullAnalysis {
            full_shapes
        } else {
            in_shapes
        };
        let params: Arc<AnyParams> =
            Arc::from(n.op.preview_params(n.params.as_ref(), level, in_shapes, full_shapes)?);
        let planned = self
            .infer_node(n.id, n.op.as_ref(), params.as_ref(), in_shapes, cx)
            .and_then(|(lifted, inferred)| {
                self.finish_node_with_need_shapes(
                    NodeParts {
                        id: n.id,
                        op: n.op.clone(),
                        params,
                        // キーは等倍の文書のもの（レベルの引数はキー・レベル・入力の形から決まり、指紋にレベルが入る）
                        key: n.key,
                        inputs: mapped_inputs.to_vec(),
                        seed: n.seed,
                        enabled: true,
                    },
                    lifted,
                    inferred,
                    in_shapes,
                    need_shapes,
                )
            });
        match planned {
            Ok(mut node) => {
                if !node.needs.is_empty() {
                    if mode == Preview::ScaledFullAnalysis {
                        let mut need_ports = Vec::with_capacity(node.needs.len());
                        for need in &node.needs {
                            let Some(&orig_port) = n.inputs.get(need.input) else {
                                return Ok(Err(LevelFallback::Analysis(n.id)));
                            };
                            let is_full = match orig_port {
                                PortRef::Input { .. } => true,
                                PortRef::Node { id } => full_set.contains(&id),
                            };
                            if !is_full {
                                return Ok(Err(LevelFallback::Analysis(n.id)));
                            }
                            need_ports.push(orig_port);
                        }
                        node.need_ports = need_ports;
                    } else {
                        return Ok(Err(LevelFallback::Analysis(n.id)));
                    }
                }
                node.level = level;
                Ok(Ok(node))
            }
            Err(_) if mode == Preview::Skip => Ok(Ok(pass()?)),
            Err(issues) => Ok(Err(LevelFallback::Infer { node: n.id, issues })),
        }
    }
}

impl Engine {
    /// 継ぎ目の縮小の差分（`render_cached` の外れの経路）：前回の継ぎ目の縮小（`NodeCache::last`）と同じレベル・規則で、前回の継ぎ目の
    /// 値と縮めた値がキャッシュ（`Exact`）にあれば、等倍の値の変わったタイルだけを縮め直す（[`downscale_changed`]。値は全体を
    /// 縮め直したものとビット単位で同じ）。使えなければ None（全体を縮める）。`verify` なら全体を縮め直して照合する。
    pub(super) fn render_rescaled(
        &self,
        plan: &Plan,
        node: &PlannedNode,
        ins: &[Value],
        cache: &super::cache::NodeCache,
        verify: bool,
        mon: &dyn Monitor,
    ) -> Result<Option<super::NodeRun>, EngineError> {
        let Some(last) = cache.last(node.id) else {
            return Ok(None);
        };
        if last.op.id() != DOWNSCALE_ID || last.level != node.level || last.rules != plan.rules {
            return Ok(None);
        }
        let (Some(prev_in), Some(prev_out)) = (
            last.inputs.first().and_then(|fp| cache.exact_value(fp)),
            cache.exact_value(&last.output),
        ) else {
            return Ok(None);
        };
        let (Some(Value::Image(cur)), Value::Image(prev_in), Value::Image(prev_out)) =
            (ins.first(), &prev_in, &prev_out)
        else {
            return Ok(None);
        };
        let px = downscale_changed(&prev_in.px, &prev_out.px, &cur.px, node.level, mon)?;
        let (w, h) = (cur.px.width(), cur.px.height());
        let space = downscale_space(w, h, px.width(), px.height());
        let (meta, _warnings) = map_image_meta_for(plan.rules, &cur.meta, Size { w, h }, &space)?;
        let value = Value::Image(Arc::new(Image { px, meta }));
        if verify {
            let mut cx = ApplyCx::new(mon, &self.limits, 0, plan.rules);
            let refs: Vec<&Value> = ins.iter().collect();
            let fresh = node
                .op
                .apply(node.params.as_ref(), &refs, &mut cx)
                .map_err(|e| e.at(node.id))?;
            if fresh.value.digest()? != value.digest()? {
                return Err(EngineError::Internal(
                    "継ぎ目の縮小の差分が、全体を縮め直したものと違います".into(),
                )
                .at(node.id));
            }
        }
        Ok(Some(super::NodeRun {
            value,
            state: None,
            apply_warnings: Vec::new(),
            map_warnings: Vec::new(),
        }))
    }
}

/// レベルで描ける値か（1 枚の画像で Indexed8 でない）。
fn level_value(shape: &Shape, node: NodeId) -> Result<(), LevelFallback> {
    match shape {
        Shape::Image { fmt, .. } if *fmt == PixelFormat::Indexed8 => {
            Err(LevelFallback::Indexed(node))
        }
        Shape::Image { .. } => Ok(()),
        Shape::Frames { .. } | Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
            Err(LevelFallback::NotImage(node))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;
    use crate::testgen::InputGen;
    use crate::value::{Grid, ImageMeta};
    use rand_chacha::rand_core::Rng;

    #[test]
    fn lengths_and_rects_scale_with_floor_and_ceiling() {
        assert_eq!(level_size(0, 2), 0);
        assert_eq!(level_size(1, 3), 1);
        assert_eq!(level_size(6000, 2), 1500);
        assert_eq!(level_size(6001, 2), 1501);
        assert_eq!(level_size(7, 0), 7);
        assert_eq!(level_size(5, 70), 1);
        assert_eq!(scale_len(3, 1), 2);
        assert_eq!(
            scale_rect(IRect::new(-5, 3, 10, 1), 1),
            IRect::new(-3, 1, 6, 1)
        );
        assert_eq!(
            scale_rect(IRect::new(4, 4, 8, 8), 2),
            IRect::new(1, 1, 2, 2)
        );
        assert_eq!(scale_rect(IRect::new(0, 0, 0, 3), 1).w, 0);
        // 縮めた矩形を 2^k 倍すると元を覆い、幅・高さは ⌈n/2^k⌉ + 1 以下
        let mut r = crate::determinism::rng(10);
        for _ in 0..2_000 {
            let k = (r.next_u32() % 4) as u8;
            let x = i64::from(r.next_u32() % 2_000) - 1_000;
            let y = i64::from(r.next_u32() % 2_000) - 1_000;
            let (w, h) = (1 + r.next_u32() % 900, 1 + r.next_u32() % 900);
            let o = IRect::new(x, y, w, h);
            let s = scale_rect(o, k);
            let d = 1i64 << k;
            assert!(s.x * d <= o.x && s.y * d <= o.y, "{o:?} {s:?} {k}");
            assert!(s.right() * d >= o.right() && s.bottom() * d >= o.bottom());
            assert!(s.w <= scale_len(w, k) + 1 && s.h <= scale_len(h, k) + 1);
            assert!(s.w >= 1 && s.h >= 1);
            let c = clamp_rect(s, 1 + r.next_u32() % 300, 1 + r.next_u32() % 300);
            assert!(c.w >= 1 && c.h >= 1 && c.x >= 0 && c.y >= 0);
        }
        assert_eq!(
            clamp_rect(IRect::new(-4, 9, 30, 3), 10, 10),
            IRect::new(0, 9, 10, 1)
        );
        assert_eq!(
            clamp_rect(IRect::new(20, 20, 5, 5), 10, 10),
            IRect::new(9, 9, 1, 1)
        );
        assert_eq!(scale_point(IPoint { x: 6, y: 2 }, 2), IPoint { x: 2, y: 0 });
        assert_eq!(
            scale_point(IPoint { x: 10, y: 14 }, 2),
            IPoint { x: 2, y: 4 }
        );
        assert_eq!(scale_exact(12, 2), Some(3));
        assert_eq!(scale_exact(6, 2), None);
    }

    fn noise(w: u32, h: u32, fmt: PixelFormat, seed: u64) -> Raster {
        match (InputGen::Noise { w, h, fmt, seed }).generate().unwrap() {
            Value::Image(img) => img.px.clone(),
            _ => panic!("画像ではありません"),
        }
    }

    /// 等倍の値の一部のタイルが変わったとき、変わったタイルだけを縮め直した値は、全体を縮め直した値とビット単位で同じで、
    /// 変わらないタイルは前のレベルの値と共有する。形が違えば全体を縮め直す。
    #[test]
    fn downscale_changed_equals_full() {
        for (fmt, level) in [
            (PixelFormat::Rgba8, 1u8),
            (PixelFormat::Rgb8, 2),
            (PixelFormat::GrayA16, 3),
        ] {
            let prev = noise(1_100, 700, fmt, 3);
            let prev_level = downscale(&prev, level, &NoMonitor, None).unwrap();
            let mut next = prev.clone();
            assert_eq!(
                rescale_tiles(&prev, &next, level).map(|t| t.count()),
                Some(0)
            );
            for (tx, ty) in [(0, 0), (2, 1), (4, 2)] {
                for b in next.tile_mut(tx, ty).iter_mut().step_by(7) {
                    *b = b.wrapping_add(91);
                }
            }
            let got = downscale_changed(&prev, &prev_level, &next, level, &NoMonitor).unwrap();
            let want = downscale(&next, level, &NoMonitor, None).unwrap();
            assert_eq!(got.to_rows().unwrap(), want.to_rows().unwrap(), "{fmt:?}");
            let pick = rescale_tiles(&prev, &next, level).unwrap();
            assert!(pick.count() > 0, "{fmt:?} {level}");
            let mut shared = 0;
            for ty in 0..got.tiles_y() {
                for tx in 0..got.tiles_x() {
                    if !pick.contains(tx, ty) {
                        assert!(got.shares_tile(&prev_level, tx, ty));
                        shared += 1;
                    }
                }
            }
            // レベル 2・3 の 1100×700 はレベルのタイルが 2 枚なので、どれも変わったタイルに掛かる
            assert!(shared > 0 || level >= 2, "{fmt:?} {level}");
        }
        // 形が違えば全体
        let a = noise(300, 200, PixelFormat::Rgba8, 1);
        let b = noise(301, 200, PixelFormat::Rgba8, 1);
        assert!(rescale_tiles(&a, &b, 1).is_none());
        let a_level = downscale(&a, 1, &NoMonitor, None).unwrap();
        let got = downscale_changed(&a, &a_level, &b, 1, &NoMonitor).unwrap();
        let want = downscale(&b, 1, &NoMonitor, None).unwrap();
        assert_eq!(got.to_rows().unwrap(), want.to_rows().unwrap());
    }

    /// 継ぎ目の縮小はメタデータをレベルの座標に写像する（割り切れない格子は消す）。警告は出さない。
    #[test]
    fn downscale_maps_metadata() {
        let px = noise(64, 48, PixelFormat::Rgba8, 2);
        let meta = ImageMeta {
            grid: Some(Grid {
                cell_w: 16,
                cell_h: 8,
                offset_x: 0,
                offset_y: 8,
                gap_x: 0,
                gap_y: 0,
            }),
            pivot: Some(IPoint { x: 31, y: 47 }),
            ..ImageMeta::default()
        };
        let v = Value::Image(Arc::new(Image {
            px: px.clone(),
            meta: meta.clone(),
        }));
        let limits = crate::limits::Limits::default();
        let mut cx = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
        let out = Downscale::apply(&DownscaleParams { level: 2 }, &[&v], &mut cx).unwrap();
        let Value::Image(img) = &out.value else {
            panic!("画像ではありません");
        };
        assert_eq!((img.px.width(), img.px.height()), (16, 12));
        assert_eq!(
            img.meta.grid,
            Some(Grid {
                cell_w: 4,
                cell_h: 2,
                offset_x: 0,
                offset_y: 2,
                gap_x: 0,
                gap_y: 0,
            })
        );
        assert_eq!(img.meta.pivot, Some(IPoint { x: 8, y: 12 }));
        assert!(cx.warnings.is_empty());
        // 割り切れない格子は消す（警告なし）
        let odd = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta {
                grid: Some(Grid {
                    cell_w: 6,
                    cell_h: 8,
                    offset_x: 0,
                    offset_y: 0,
                    gap_x: 0,
                    gap_y: 0,
                }),
                ..meta
            },
        }));
        let out = Downscale::apply(&DownscaleParams { level: 2 }, &[&odd], &mut cx).unwrap();
        let Value::Image(img) = &out.value else {
            panic!("画像ではありません");
        };
        assert_eq!(img.meta.grid, None);
        assert!(cx.warnings.is_empty());
    }

    #[test]
    fn level_fingerprints_differ_by_seam_level_and_rules() {
        let fp = |b: u8| Fingerprint(Digest([b; 32]));
        let base = level_fingerprint(fp(1), 2, 1);
        assert_eq!(base, level_fingerprint(fp(1), 2, 1));
        assert_ne!(base, level_fingerprint(fp(2), 2, 1));
        assert_ne!(base, level_fingerprint(fp(1), 1, 1));
        assert_ne!(base, level_fingerprint(fp(1), 2, 2));
        assert_ne!(base, fp(1));
        assert_ne!(seam_key(1), seam_key(2));
    }
}
