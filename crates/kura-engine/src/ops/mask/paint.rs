//! `mask.paint` v1：ブラシで `Gray8` / `Gray16` マスクに足し引きする（M21 段 1。docs/editing.md §21.2）。
//!
//! - 入力は `Gray8` または `Gray16` の 1 枚画像のみ（新規筆マスクは `mask.shape(kind = "empty", ref = base) → mask.paint`
//!   で構成し、メインチェーン画像を直接繋がないことで `full_set` 汚染を防ぐ）。
//! - `paint::stroke`（ブレゼンハム線＋ブラシスタンプ和集合）・`ChunkedList`・`AppendItems`・`parse_appended`・
//!   `infer_appended`・`apply_appended`・`MAX_PAINT_WORK`・`work_bytes` を `paint.actions` と共有する。
//! - 減算などで全バイト 0 に戻ったタイルは自動で `Tile::Zero` へ再圧縮する。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::geom::IRect;
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
    unreadable_params,
};
use crate::ops::mask::expect_mask_shape;
use crate::ops::paint::actions::MAX_PAINT_WORK;
use crate::ops::util::{bad_param, image_of};
use crate::paint::mask::{Mask, mask_bytes};
use crate::paint::stroke::{
    Brush, BrushShape, footprint_len, path_len_bound, stroke_bounds, stroke_mask,
};
use crate::paint::{ChunkedList, PointList};
use crate::render::preview::Preview;
use crate::render::region::{Area, Reach, Rects, Tiles};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{Image, PixelFormat, TILE, Value};

/// マスクブラシの足し引き。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskPaintMode {
    Add,
    Subtract,
}

fn default_mask_value() -> u8 {
    255
}

/// マスクブラシの 1 ストローク動作。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaskPaintAction {
    pub mode: MaskPaintMode,
    /// 加減する強さ（8 ビット値 `0..=255`、既定 `255`。`Gray16` 時は `× 257`）。
    #[serde(default = "default_mask_value")]
    pub value: u8,
    pub brush: Brush,
    pub points: PointList,
}

impl MaskPaintAction {
    /// 引数の検証。
    pub fn check(&self) -> Result<(), String> {
        if self.brush.size == 0 {
            return Err("ブラシの大きさは 1 以上にします".into());
        }
        if self.points.0.is_empty() {
            return Err("ストロークに点がありません".into());
        }
        Ok(())
    }

    /// 計算コストの見積もり（`PaintAction::Stroke::work` と同式）。
    pub fn work(&self, w: u64, h: u64) -> u64 {
        let stamp = path_len_bound(&self.points.0).saturating_mul(footprint_len(self.brush));
        let clip = IRect::new(
            0,
            0,
            u32::try_from(w).unwrap_or(u32::MAX),
            u32::try_from(h).unwrap_or(u32::MAX),
        );
        let area = stroke_bounds(&self.points.0, self.brush, clip)
            .map_or(0, |r| u64::from(r.w) * u64::from(r.h));
        let tiles = w.div_ceil(256).saturating_mul(h.div_ceil(256));
        stamp.saturating_add(area / 64).saturating_add(tiles)
    }

    /// 動作 1 つの作業領域見積もり（`PaintAction::Stroke::work_bytes` と同式）。
    pub fn work_bytes(&self, w: u64, h: u64) -> u64 {
        const POINT: u64 = 16;
        mask_bytes(w, h)
            .saturating_add(footprint_len(self.brush).saturating_mul(POINT))
            .saturating_add((self.points.0.len() as u64).saturating_mul(POINT))
    }
}

/// 64 要素チャンク共有のマスクブラシ動作列。
pub type MaskActionList = ChunkedList<MaskPaintAction>;

/// 引数。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaskPaintParams {
    /// マスクブラシの動作の列（64 要素チャンク共有、JSON では配列）。
    #[serde(default)]
    pub actions: MaskActionList,
}

impl OpParams for MaskPaintParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec("actions", ParamKind::MaskStrokes, Unit::None, json!([])).source()],
        }
    }
}

/// ブラシでマスクに足し引きする。
pub struct MaskPaint;

const INPUTS: &[PortSpec] = &[PortSpec::required("mask", &[ValueKind::Image])];

fn check_actions<'a>(
    w: u64,
    h: u64,
    actions: impl Iterator<Item = (usize, &'a MaskPaintAction)>,
    mut work: u64,
) -> Result<u64, Issues> {
    for (i, a) in actions {
        a.check()
            .map_err(|m| bad_param("actions", format!("動作 {i}：{m}")))?;
        work = work.saturating_add(a.work(w, h));
        if work > MAX_PAINT_WORK {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::TooLarge,
                    format!(
                        "描画の計算コストが大きすぎます（動作 {i} まで。点が遠すぎるか、ブラシが多すぎます）"
                    ),
                )
                .param("actions"),
            ));
        }
    }
    Ok(work)
}

fn paint_mask_tile(
    is_16: bool,
    mode: MaskPaintMode,
    value: u8,
    mask: &Mask,
    tr: IRect,
    tile: &mut [u8],
) -> Result<(), EngineError> {
    let bpp = if is_16 { 2 } else { 1 };
    let stride = tr.w as usize * bpp;
    let val16 = u16::from(value) * 257;
    for r in 0..i64::from(tr.h) {
        mask.for_each_in_row(tr.y + r, tr.x, tr.right(), |x| {
            let off = r as usize * stride + (x - tr.x) as usize * bpp;
            if is_16 {
                let cur = u16::from_le_bytes([tile[off], tile[off + 1]]);
                let next = match mode {
                    MaskPaintMode::Add => cur.saturating_add(val16),
                    MaskPaintMode::Subtract => cur.saturating_sub(val16),
                };
                let bytes = next.to_le_bytes();
                tile[off] = bytes[0];
                tile[off + 1] = bytes[1];
            } else {
                tile[off] = match mode {
                    MaskPaintMode::Add => tile[off].saturating_add(value),
                    MaskPaintMode::Subtract => tile[off].saturating_sub(value),
                };
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn apply_mask_actions<'a>(
    input: &Value,
    actions: impl Iterator<Item = &'a MaskPaintAction>,
    mon: &dyn Monitor,
) -> Result<Value, EngineError> {
    const PARALLEL_TILES: usize = 8;
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    let img = image_of(input, MaskPaint::ID)?;
    let fmt = img.px.format();
    if !matches!(fmt, PixelFormat::Gray8 | PixelFormat::Gray16) {
        return Err(EngineError::Internal(
            "mask.paint には Gray8 / Gray16 のマスク画像が要ります".into(),
        ));
    }
    let is_16 = fmt == PixelFormat::Gray16;
    let mut px = img.px.clone();
    let clip = IRect::new(0, 0, px.width(), px.height());

    for action in actions {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        if action.value == 0 {
            continue;
        }
        let Some(mask) = stroke_mask(&action.points.0, action.brush, false, clip, mon)? else {
            continue;
        };
        let mut touched = Vec::new();
        for ty in 0..px.tiles_y() {
            for tx in 0..px.tiles_x() {
                let tr = px.tile_rect(tx, ty);
                if mask.any_in(tr) {
                    // 減算時に元のタイルがすでに Zero なら触らない（実体化を避ける）
                    if action.mode == MaskPaintMode::Subtract && px.is_zero_tile(tx, ty) {
                        continue;
                    }
                    touched.push((tx, ty, tr));
                }
            }
        }
        if touched.is_empty() {
            continue;
        }
        if touched.len() > PARALLEL_TILES {
            let mut pick = Tiles::none(px.width(), px.height(), TILE);
            for &(tx, ty, _) in &touched {
                pick.insert(tx, ty);
            }
            let mode = action.mode;
            let value = action.value;
            px.update_tiles(
                mon,
                |tr| pick.contains((tr.x as u32) / TILE, (tr.y as u32) / TILE),
                |tr, tile| paint_mask_tile(is_16, mode, value, &mask, tr, tile),
            )?;
        } else {
            for (tx, ty, tr) in touched {
                if mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                paint_mask_tile(
                    is_16,
                    action.mode,
                    action.value,
                    &mask,
                    tr,
                    px.try_tile_mut(tx, ty)?,
                )?;
                px.compact_tile(tx, ty);
            }
        }
    }

    Ok(Value::Image(Arc::new(Image {
        px,
        meta: img.meta.clone(),
    })))
}

fn canvas_clip(inputs: &[Shape]) -> Option<IRect> {
    let Shape::Image { w, h, .. } = inputs.first()? else {
        return None;
    };
    Some(IRect::new(
        0,
        0,
        u32::try_from(w.max()).unwrap_or(u32::MAX),
        u32::try_from(h.max()).unwrap_or(u32::MAX),
    ))
}

fn action_area(act: &MaskPaintAction, clip: Option<IRect>) -> Area {
    let Some(clip) = clip else {
        return Area::All;
    };
    match stroke_bounds(&act.points.0, act.brush, clip) {
        Some(r) => Area::frame(0, Rects::one(r)),
        None => Area::Empty,
    }
}

impl Op for MaskPaint {
    const ID: &'static str = "mask.paint";
    const VERSION: u16 = 1;
    type Params = MaskPaintParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Exact,
            // `apply_appended` の恒等メタデータ契約（.claude/rules/engine.md:24）のため Map + Identity
            meta: MetaAccess::Map,
        }
    }

    fn infer(p: &MaskPaintParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        expect_mask_shape(inputs[0], "mask")?;
        let Shape::Image { w, h, .. } = inputs[0] else {
            return Err(Issues::none());
        };
        let work = check_actions(w.max(), h.max(), p.actions.iter().enumerate(), 0)?;
        Ok(Inferred {
            shape: inputs[0],
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: work.max(1),
        })
    }

    fn work_bytes(p: &MaskPaintParams, _inputs: &[Shape], out: &Shape) -> Work {
        let Shape::Image { w, h, .. } = *out else {
            return Work::ZERO;
        };
        Work::shared(
            p.actions
                .iter()
                .map(|a| a.work_bytes(w.max(), h.max()))
                .max()
                .unwrap_or(0),
        )
    }

    fn apply(
        p: &MaskPaintParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        Ok(Applied::value(apply_mask_actions(
            inputs[0],
            p.actions.iter(),
            cx.mon,
        )?))
    }

    fn apply_appended(
        prev: &MaskPaintParams,
        prev_out: &Value,
        p: &MaskPaintParams,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        let from = p.actions.appended_since(&prev.actions)?;
        Some(
            cx.check()
                .and_then(|()| apply_mask_actions(prev_out, p.actions.iter_from(from), cx.mon))
                .map(Applied::value),
        )
    }

    fn parse_appended(
        prev: &MaskPaintParams,
        field: &str,
        items: &[&serde_json::Value],
    ) -> Option<Result<MaskPaintParams, Issues>> {
        if field != "actions" {
            return None;
        }
        let mut actions = prev.actions.clone();
        for item in items {
            match serde_json::from_value::<MaskPaintAction>((*item).clone()) {
                Ok(a) => actions.push(a),
                Err(e) => return Some(Err(unreadable_params(Self::ID, &e))),
            }
        }
        Some(Ok(MaskPaintParams { actions }))
    }

    fn infer_appended(
        prev: &MaskPaintParams,
        prev_inferred: &Inferred,
        p: &MaskPaintParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Option<Result<Inferred, Issues>> {
        let from = p.actions.appended_since(&prev.actions)?;
        if inputs.first() != Some(&prev_inferred.shape) || prev_inferred.cost > MAX_PAINT_WORK {
            return None;
        }
        // `prev_inferred.cost` は空のとき 1 に下止めされているため、空からの追記は 0 起点で合わせる
        let base_work = if prev.actions.is_empty() {
            0
        } else {
            prev_inferred.cost
        };
        Some((|| {
            expect_inputs(inputs, &Self::signature())?;
            expect_mask_shape(inputs[0], "mask")?;
            let Shape::Image { w, h, .. } = inputs[0] else {
                return Err(Issues::none());
            };
            let added = p
                .actions
                .iter_from(from)
                .enumerate()
                .map(|(k, a)| (from + k, a));
            let work = check_actions(w.max(), h.max(), added, base_work)?;
            Ok(Inferred {
                shape: inputs[0],
                space: SpaceMap::Identity,
                time: TimeMap::Identity,
                cost: work.max(1),
            })
        })())
    }

    fn preview(_p: &MaskPaintParams) -> Preview {
        Preview::FullOnly
    }

    fn reach(_p: &MaskPaintParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn param_change(old: &MaskPaintParams, new: &MaskPaintParams, inputs: &[Shape]) -> Area {
        let clip = canvas_clip(inputs);
        let (a, b) = (&old.actions, &new.actions);
        let head = b.appended_since(a).unwrap_or_else(|| {
            (0..a.len().min(b.len()))
                .take_while(|&i| a.get(i) == b.get(i))
                .count()
        });
        let (a_left, b_left) = (a.len() - head, b.len() - head);
        let tail = (1..=a_left.min(b_left))
            .take_while(|&k| a.get(a.len() - k) == b.get(b.len() - k))
            .count();
        let mut area = Area::Empty;
        for act in (head..a.len() - tail)
            .filter_map(|i| a.get(i))
            .chain((head..b.len() - tail).filter_map(|i| b.get(i)))
        {
            area.union_with(&action_area(act, clip));
        }
        area
    }

    fn effect(p: &MaskPaintParams, inputs: &[Shape]) -> Area {
        let clip = canvas_clip(inputs);
        p.actions.iter().fold(Area::Empty, |mut area, act| {
            area.union_with(&action_area(act, clip));
            area
        })
    }

    fn examples() -> Vec<Example<MaskPaintParams>> {
        use crate::geom::IPoint;
        let pts =
            |v: &[(i64, i64)]| PointList(v.iter().map(|(x, y)| IPoint { x: *x, y: *y }).collect());
        vec![
            Example {
                name: "add-and-subtract-gray8-across-tiles",
                params: MaskPaintParams {
                    actions: MaskActionList::from(vec![
                        MaskPaintAction {
                            mode: MaskPaintMode::Add,
                            value: 180,
                            brush: Brush {
                                shape: BrushShape::Circle,
                                size: 9,
                            },
                            points: pts(&[(10, 10), (260, 40), (280, 270)]),
                        },
                        MaskPaintAction {
                            mode: MaskPaintMode::Add,
                            value: 120,
                            brush: Brush {
                                shape: BrushShape::Square,
                                size: 5,
                            },
                            points: pts(&[(10, 10), (100, 100)]),
                        },
                        MaskPaintAction {
                            mode: MaskPaintMode::Subtract,
                            value: 100,
                            brush: Brush {
                                shape: BrushShape::Circle,
                                size: 7,
                            },
                            points: pts(&[(255, 35), (275, 260)]),
                        },
                    ]),
                },
                inputs: vec![InputGen::Noise {
                    w: 300,
                    h: 280,
                    fmt: PixelFormat::Gray8,
                    seed: 311,
                }],
            },
            Example {
                name: "add-subtract-gray16",
                params: MaskPaintParams {
                    actions: MaskActionList::from(vec![
                        MaskPaintAction {
                            mode: MaskPaintMode::Add,
                            value: 200,
                            brush: Brush {
                                shape: BrushShape::Circle,
                                size: 5,
                            },
                            points: pts(&[(2, 2), (18, 12)]),
                        },
                        MaskPaintAction {
                            mode: MaskPaintMode::Subtract,
                            value: 80,
                            brush: Brush {
                                shape: BrushShape::Square,
                                size: 3,
                            },
                            points: pts(&[(6, 4), (14, 10)]),
                        },
                    ]),
                },
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 18,
                    fmt: PixelFormat::Gray16,
                    seed: 312,
                }],
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::IPoint;
    use crate::limits::Limits;
    use crate::monitor::NoMonitor;
    use crate::value::{ImageMeta, Raster};

    /// 全例のすべての切れ目で `parse_appended` / `infer_appended` / `apply_appended` が全体と一致する（.claude/rules/engine.md:24）。
    #[test]
    fn appended_matches_full_at_every_cut() {
        let limits = Limits::default();
        let icx = InferCx { limits: &limits };
        for ex in MaskPaint::examples() {
            let input = ex.inputs[0].generate().unwrap();
            let shape = input.shape();
            let full_json = serde_json::to_value(&ex.params).unwrap();
            let full_items = full_json["actions"].as_array().unwrap();
            let full_inferred = MaskPaint::infer(&ex.params, &[shape], &icx).unwrap();
            let mut acx_full = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
            let full_out = MaskPaint::apply(&ex.params, &[&input], &mut acx_full)
                .unwrap()
                .value;

            for cut in 0..=full_items.len() {
                let prefix_params = MaskPaintParams {
                    actions: MaskActionList::from(
                        ex.params
                            .actions
                            .iter()
                            .take(cut)
                            .cloned()
                            .collect::<Vec<_>>(),
                    ),
                };
                let tail: Vec<&serde_json::Value> = full_items[cut..].iter().collect();
                let parsed = MaskPaint::parse_appended(&prefix_params, "actions", &tail)
                    .unwrap()
                    .unwrap();
                assert_eq!(parsed, ex.params, "{} cut={cut}", ex.name);

                let pref_inf = MaskPaint::infer(&prefix_params, &[shape], &icx).unwrap();
                let app_inf =
                    MaskPaint::infer_appended(&prefix_params, &pref_inf, &parsed, &[shape], &icx)
                        .unwrap()
                        .unwrap();
                assert_eq!(app_inf, full_inferred, "{} cut={cut}", ex.name);

                let mut acx_pref = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
                let pref_out = MaskPaint::apply(&prefix_params, &[&input], &mut acx_pref)
                    .unwrap()
                    .value;
                let mut acx_app = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
                let app_out =
                    MaskPaint::apply_appended(&prefix_params, &pref_out, &parsed, &mut acx_app)
                        .unwrap()
                        .unwrap()
                        .value;
                assert_eq!(
                    app_out.digest().unwrap(),
                    full_out.digest().unwrap(),
                    "{} cut={cut}",
                    ex.name
                );
            }
        }
    }

    /// 9 タイル超の並列更新経路でも減算ゼロ復帰が `Tile::Zero` になること、`MAX_PAINT_WORK` 超過が `TooLarge` で拒否されること。
    #[test]
    fn parallel_tiles_compact_to_zero_and_work_limit_enforced() {
        let limits = Limits::default();
        let icx = InferCx { limits: &limits };
        let blank = Value::Image(Arc::new(Image {
            px: Raster::zeroed(800, 800, PixelFormat::Gray8, None).unwrap(),
            meta: ImageMeta::default(),
        }));
        let stroke_pts = PointList(vec![
            IPoint { x: 10, y: 10 },
            IPoint { x: 780, y: 780 },
            IPoint { x: 10, y: 780 },
            IPoint { x: 780, y: 10 },
        ]);
        let add = MaskPaintAction {
            mode: MaskPaintMode::Add,
            value: 255,
            brush: Brush {
                shape: BrushShape::Square,
                size: 15,
            },
            points: stroke_pts.clone(),
        };
        let sub = MaskPaintAction {
            mode: MaskPaintMode::Subtract,
            value: 255,
            brush: Brush {
                shape: BrushShape::Square,
                size: 15,
            },
            points: stroke_pts,
        };
        let p = MaskPaintParams {
            actions: MaskActionList::from(vec![add, sub]),
        };
        let mut cx = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
        let out = MaskPaint::apply(&p, &[&blank], &mut cx).unwrap().value;
        let Value::Image(img) = out else { panic!() };
        for ty in 0..img.px.tiles_y() {
            for tx in 0..img.px.tiles_x() {
                assert!(img.px.is_zero_tile(tx, ty), "({tx},{ty})");
            }
        }

        // MAX_PAINT_WORK 超過（巨大筆 × 遠い点）
        let huge = MaskPaintParams {
            actions: MaskActionList::from(vec![MaskPaintAction {
                mode: MaskPaintMode::Add,
                value: 255,
                brush: Brush {
                    shape: BrushShape::Square,
                    size: 255,
                },
                points: PointList(vec![IPoint { x: 0, y: 0 }, IPoint { x: 100_000, y: 0 }]),
            }]),
        };
        let err = MaskPaint::infer(&huge, &[blank.shape()], &icx).unwrap_err();
        assert_eq!(err.0[0].code, IssueCode::TooLarge);
    }
}
