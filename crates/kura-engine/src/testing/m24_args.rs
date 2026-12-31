//! ファズの対象 `m24_args`（M24 段 7。`fuzz/` の cargo-fuzz と `tests/fuzz_smoke.rs` の `m24_args`）：
//! M24 で導入した変形 4 操作（`image.transform` v1・`image.perspective` v1・`image.warp` v1・`image.liquify` v1）と
//! 選択範囲内画素の自由変形 1 単位ダイヤモンド（外殻 `mix`・`LayerRole::SelectionTransform`）および
//! `SpaceMap::Reset` メタデータ破棄契約を、構造化バイト列と生 JSON の両面から網羅検査する。
//!
//! 検査項目：
//! - 全 4 操作 × 全 9 画素形式（`260×260` 複数タイル境界・`Tile::Zero`・`enabled = false`・隠し引数を含む）
//! - 独立の凍結範囲検査（[`out_of_frozen_range`]：無効化ノード・浮動小数整数 `8.0` 正規化・`prevDab` 座標範囲・
//!   隠し引数 `previewBounds`/`previewLevel`/`scaleLevel`/`size` を正しく扱う）
//! - `render` 再現性・出力形一致・`render_area`（複数タイル穴開き矩形）1 ビット一致・`plan_level(1)/(2)` 健全性
//! - `image.liquify` の 0 ダブ微小チャンクを含むストリーミング分割 E21 1 ビット一致、および小容量／0 容量
//!   `NodeCache` で `OpState`（`SparseDispField`）が退避・破棄された場合の `render_cached == render` フォールバック一致
//! - `SelectionTransform` ダイヤモンド（外殻 `mix`）および `SpaceMap::Reset` 時の素材設定メタデータ破棄確認

use std::collections::BTreeMap;
use std::sync::Arc;

use rand_chacha::rand_core::Rng;
use serde_json::{Value as J, json};

use crate::determinism;
use crate::digest::Digest;
use crate::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, LayerRole, Node,
    NodeId, NodeMeta, OutputId, OutputSpec, PortRef, RULES, SCHEMA,
};
use crate::error::EngineError;
use crate::geom::{FIXED_SCALE, IPoint, IRect, coord_ok, fixed_coord_ok};
use crate::imaging::warp::{UNIT_QUAD, is_mask_format};
use crate::limits::Limits;
use crate::monitor::NoMonitor;
use crate::ops::image::liquify::{LiquifyStroke, LiquifyTool, liquify_dab_step};
use crate::ops::image::perspective::{PERSPECTIVE_QUAD_MAX, PERSPECTIVE_QUAD_MIN};
use crate::ops::image::transform::{TRANSFORM_COORD_MAX, TRANSFORM_COORD_MIN};
use crate::ops::image::warp::{
    WARP_COORD_MAX, WARP_COORD_MIN, WARP_GRID_MAX, WARP_GRID_MIN, WarpPreset, uniform_warp_grid,
    warp_preset_grid,
};
use crate::paint::{
    FixedPointList, MAX_PATH_VERTICES, MAX_SOFT_BRUSH_SIZE, MAX_SOFT_BRUSH_SPACING,
};
use crate::render::area::AreaRequest;
use crate::render::cache::{FingerprintedInput, NodeCache, RenderOptions};
use crate::render::preview::MAX_LEVEL;
use crate::render::region::Area;
use crate::render::{Engine, InputValue};
use crate::value::{Grid, Image, ImageMeta, Palette, PixelFormat, Raster, Slice, Value};

/// 見出しのバイト数。
pub const M24_ARGS_HEADER: usize = 12;

/// ファズで使うエンジンの上限（`260×260` 複数タイル境界および `expand` 拡張出力を収める）。
pub const FUZZ_MAX_DIM: u64 = 512;
const FUZZ_MAX_PIXELS: u64 = 512 * 512;

/// 全 9 画素形式。
const ALL_FORMATS: [PixelFormat; 9] = [
    PixelFormat::Rgb8,
    PixelFormat::Rgba8,
    PixelFormat::Rgb16,
    PixelFormat::Rgba16,
    PixelFormat::Gray8,
    PixelFormat::GrayA8,
    PixelFormat::Gray16,
    PixelFormat::GrayA16,
    PixelFormat::Indexed8,
];

/// 補間フィルタ JSON 名 3 種。
const FILTERS: [&str; 3] = ["nearest", "bilinear", "lanczos3"];

/// ゆがみツール JSON 名 6 種。
const LIQUIFY_TOOLS: [&str; 6] = [
    "push",
    "twirlCw",
    "twirlCcw",
    "pinch",
    "bloat",
    "reconstruct",
];

/// `m24_args` の検査系統 5 種。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum M24Case {
    /// `image.transform` v1（自由変形・4 隅凸検証・消失線・`expand`/`keep`・`outside` 3 種・`previewBounds`）。
    Transform,
    /// `image.perspective` v1（遠近の補正・`sliders`/`quad`・`crop`/`keep`/`expand`・隠し引数 `size`）。
    Perspective,
    /// `image.warp` v1（制御格子ワープ・`1..=8` 格子・プリセット・折り返し・`previewBounds`/`previewLevel`）。
    Warp,
    /// `image.liquify` v1（ゆがみ 6 ツール・0 ダブ微小チャンク分割 E21・`OpState` キャッシュ退避フォールバック・`scaleLevel`）。
    Liquify,
    /// `SelectionTransform` 外殻 `mix` ダイヤモンドおよび `SpaceMap::Reset` メタデータ破棄契約。
    SelectionAndMeta,
}

impl M24Case {
    /// 全 5 系統。
    pub const ALL: [Self; 5] = [
        Self::Transform,
        Self::Perspective,
        Self::Warp,
        Self::Liquify,
        Self::SelectionAndMeta,
    ];

    /// 番号から系統を選ぶ。
    pub fn from_byte(b: u8) -> Self {
        Self::ALL[usize::from(b) % Self::ALL.len()]
    }

    /// 種生成用の番号。
    pub fn code(self) -> u8 {
        match self {
            Self::Transform => 0,
            Self::Perspective => 1,
            Self::Warp => 2,
            Self::Liquify => 3,
            Self::SelectionAndMeta => 4,
        }
    }

    /// 診断用ラベル。
    pub fn name(self) -> &'static str {
        match self {
            Self::Transform => "image.transform/v1",
            Self::Perspective => "image.perspective/v1",
            Self::Warp => "image.warp/v1",
            Self::Liquify => "image.liquify/v1",
            Self::SelectionAndMeta => "m24/selection-and-meta",
        }
    }
}

/// 入力先頭 12 バイトの見出し。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct M24ArgsHead {
    /// 検査系統（[`M24Case::from_byte`]）。
    pub case: u8,
    /// 入力画像の画素形式（全 9 形式）。
    pub fmt: u8,
    /// 幅（1〜24 px。複数タイル境界時は 260）。
    pub w: u8,
    /// 高さ（1〜24 px。複数タイル境界時は 260）。
    pub h: u8,
    /// 絵柄種別（0: 乱数、1: 全ゼロ `Tile::Zero`、2: 市松、3: バンドグラデ）。
    pub pattern: u8,
    /// 乱数種。
    pub seed: u8,
    /// 切り出し矩形の選択。
    pub region: u8,
    /// フラグ（bit 0: `enabled = false`、bit 1: 補助切替、bit 2: `(flags & 0x74) == 0x04` で `260×260` 複数タイル境界、
    /// bit 3: `image.liquify` の 0 ダブ微小チャンク分割 E21 ＆小容量キャッシュ `OpState` 退避フォールバック検査）。
    pub flags: u8,
    /// 補助バイト 0（モード・ツールなど）。
    pub aux0: u8,
    /// 補助バイト 1（キャンバス・外側・フィルタなど）。
    pub aux1: u8,
    /// 補助バイト 2（隠し引数・格子数など）。
    pub aux2: u8,
    /// 補助バイト 3（境界・異常注入など）。
    pub aux3: u8,
}

impl M24ArgsHead {
    /// 先頭 12 バイトから読む（足りないバイトは 0）。
    pub fn read(data: &[u8]) -> Self {
        let g = |i: usize| data.get(i).copied().unwrap_or(0);
        Self {
            case: g(0),
            fmt: g(1),
            w: g(2),
            h: g(3),
            pattern: g(4),
            seed: g(5),
            region: g(6),
            flags: g(7),
            aux0: g(8),
            aux1: g(9),
            aux2: g(10),
            aux3: g(11),
        }
    }

    /// 12 バイトへ詰める（種生成用）。
    pub fn bytes(self) -> [u8; M24_ARGS_HEADER] {
        [
            self.case,
            self.fmt,
            self.w,
            self.h,
            self.pattern,
            self.seed,
            self.region,
            self.flags,
            self.aux0,
            self.aux1,
            self.aux2,
            self.aux3,
        ]
    }

    /// 検査系統。
    pub fn case(self) -> M24Case {
        M24Case::from_byte(self.case)
    }

    fn pixel_format(self) -> PixelFormat {
        ALL_FORMATS[usize::from(self.fmt) % ALL_FORMATS.len()]
    }

    fn dims(self) -> (u32, u32) {
        if (self.flags & 0x74) == 0x04 {
            return (260, 260);
        }
        (1 + u32::from(self.w % 24), 1 + u32::from(self.h % 24))
    }
}

/// 検査結果（シードの網羅テストで `Passed` / `Refused` の両側到達を確認する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M24Outcome {
    /// 受理され、全不変条件・決定性・範囲描画・プレビューレベル・キャッシュ退避を通過した。
    Passed,
    /// 仕様どおり検証エラー（`Invalid` / `Unsupported` / `Limit` / `TooLarge` 等）で拒否された。
    Refused,
}

fn fuzz_engine() -> Result<Engine, EngineError> {
    Engine::with_limits(Limits {
        max_dim: FUZZ_MAX_DIM,
        max_pixels: FUZZ_MAX_PIXELS,
        ..Limits::default()
    })
}

/// 入力画素の生成（乱数・全ゼロ `Tile::Zero`・市松・バンドグラデ）。
fn make_image(
    fmt: PixelFormat,
    w: u32,
    h: u32,
    pattern: u8,
    seed: u8,
    with_meta: bool,
) -> Result<Value, EngineError> {
    let mut rng = determinism::rng(u64::from(seed) ^ (u64::from(w) << 16) ^ (u64::from(h) << 32));
    let palette = if fmt == PixelFormat::Indexed8 {
        let mut colors = Vec::with_capacity(16);
        colors.push([0, 0, 0, 0]);
        for i in 1..16u8 {
            colors.push([
                i.wrapping_mul(17),
                255u8.wrapping_sub(i.wrapping_mul(13)),
                i.wrapping_mul(31),
                if i % 4 == 0 { 160 } else { 255 },
            ]);
        }
        Some(Palette { colors })
    } else {
        None
    };

    let bpp = fmt.bytes_per_pixel();
    let total = (w as usize).saturating_mul(h as usize).saturating_mul(bpp);
    let mut raw = vec![0u8; total];
    let pat = pattern % 4;
    if pat != 1 {
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = (y * w as usize + x) * bpp;
                let dst = &mut raw[off..off + bpp];
                match pat {
                    0 => {
                        for b in dst.iter_mut() {
                            *b = (rng.next_u32() & 0xff) as u8;
                        }
                        if fmt == PixelFormat::Indexed8 {
                            dst[0] %= 16;
                        }
                    }
                    2 => {
                        let hi = ((x / 3 + y / 3) & 1) == 0;
                        if fmt == PixelFormat::Indexed8 {
                            dst[0] = if hi { 12 } else { 3 };
                        } else {
                            dst.fill(if hi { 220 } else { 40 });
                        }
                    }
                    _ => {
                        let gx = ((x * 255) / (w as usize).max(1)) as u8;
                        let gy = ((y * 255) / (h as usize).max(1)) as u8;
                        match fmt {
                            PixelFormat::Indexed8 => dst[0] = ((x + y) % 16) as u8,
                            PixelFormat::Rgb8 => {
                                dst[0] = gx;
                                dst[1] = gy;
                                dst[2] = gx ^ gy;
                            }
                            PixelFormat::Rgba8 => {
                                dst[0] = gx;
                                dst[1] = gy;
                                dst[2] = gx ^ gy;
                                dst[3] = if (x + y) % 7 == 0 { 140 } else { 255 };
                            }
                            PixelFormat::Gray8 => dst[0] = gx,
                            PixelFormat::GrayA8 => {
                                dst[0] = gx;
                                dst[1] = 220;
                            }
                            _ => {
                                let lo = gx;
                                let hi = gy;
                                for (k, b) in dst.iter_mut().enumerate() {
                                    *b = if k % 2 == 0 { lo } else { hi };
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let px = if pat == 1 {
        Raster::zeroed(w, h, fmt, palette)?
    } else {
        Raster::from_rows(w, h, fmt, palette, &raw)?
    };
    let meta = if with_meta {
        ImageMeta {
            grid: Some(Grid {
                cell_w: 8,
                cell_h: 8,
                offset_x: 0,
                offset_y: 0,
                gap_x: 0,
                gap_y: 0,
            }),
            pivot: Some(IPoint {
                x: i64::from(w / 2),
                y: i64::from(h / 2),
            }),
            slices: vec![Slice {
                name: "s0".into(),
                rect: IRect::new(0, 0, w.clamp(1, 8), h.clamp(1, 8)),
                center: None,
                pivot: None,
            }],
            ..ImageMeta::default()
        }
    } else {
        ImageMeta::default()
    };
    Ok(Value::Image(Arc::new(Image { px, meta })))
}

fn single_op_graph(op: &str, params: J, enabled: bool) -> Graph {
    let id = NodeId(1);
    Graph {
        schema: SCHEMA,
        rules: RULES,
        inputs: vec![InputSlot {
            id: InputId(0),
            role: InputRole::Primary,
            decode: DecodeOptions::default(),
        }],
        nodes: vec![Node {
            id,
            op: op.to_string(),
            v: 1,
            params,
            inputs: vec![PortRef::Input { id: InputId(0) }],
            seed: 0,
            enabled,
            meta: None,
        }],
        outputs: vec![OutputSpec {
            id: OutputId(0),
            from: PortRef::Node { id },
            format: FormatChoice::Keep,
            quantize: None,
            expand: Expand::One,
        }],
        next_id: 2,
        working_color_space: None,
    }
}

fn is_refusable_error(e: &EngineError) -> bool {
    matches!(
        e,
        EngineError::Invalid(_)
            | EngineError::Unsupported(_)
            | EngineError::Limit(_)
            | EngineError::Canceled
    )
}

/// 正規化 JSON の整数相当浮動小数（例：`8.0`）も整数として読む（`canonical_params` と整合）。
fn json_u64(v: Option<&J>) -> Option<u64> {
    let v = v?;
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && (0.0..=9_007_199_254_740_992.0).contains(&f)
        && f.trunc() == f
    {
        return Some(f as u64);
    }
    None
}

fn json_i64(v: Option<&J>) -> Option<i64> {
    let v = v?;
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && (-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&f)
        && f.trunc() == f
    {
        return Some(f as i64);
    }
    None
}

fn json_f64(v: Option<&J>) -> Option<f64> {
    let f = v?.as_f64()?;
    f.is_finite().then_some(f)
}

fn check_quad_json(v: &J, min_c: f64, max_c: f64, name: &str) -> Option<String> {
    let Some(arr) = v.as_array() else {
        return Some(format!("{name} が配列ではない"));
    };
    if arr.len() != 4 {
        return Some(format!("{name} の頂点数が 4 ではない"));
    }
    let mut q = [[0.0f64; 2]; 4];
    for (k, pt) in arr.iter().enumerate() {
        let Some(pair) = pt.as_array() else {
            return Some(format!("{name}[{k}] が配列ではない"));
        };
        if pair.len() != 2 {
            return Some(format!("{name}[{k}] の長さが 2 ではない"));
        }
        let Some(x) = json_f64(pair.first()) else {
            return Some(format!("{name}[{k}][0] が有限数ではない"));
        };
        let Some(y) = json_f64(pair.get(1)) else {
            return Some(format!("{name}[{k}][1] が有限数ではない"));
        };
        if !(min_c..=max_c).contains(&x) || !(min_c..=max_c).contains(&y) {
            return Some(format!("{name}[{k}] が [{min_c}, {max_c}] 外"));
        }
        q[k] = [x, y];
    }
    let mut edges = [[0.0f64; 2]; 4];
    for k in 0..4 {
        let dx = q[(k + 1) % 4][0] - q[k][0];
        let dy = q[(k + 1) % 4][1] - q[k][1];
        let len_sq = dx * dx + dy * dy;
        if !len_sq.is_finite() || len_sq < 1e-8 {
            return Some(format!("{name} の辺 {k} が 1e-4 未満"));
        }
        edges[k] = [dx, dy];
    }
    let mut all_pos = true;
    let mut all_neg = true;
    for k in 0..4 {
        let e0 = edges[k];
        let e1 = edges[(k + 1) % 4];
        let cross = e0[0] * e1[1] - e0[1] * e1[0];
        if !cross.is_finite() {
            return Some(format!("{name} の外積が非有限"));
        }
        if cross <= 1e-7 {
            all_pos = false;
        }
        if cross >= -1e-7 {
            all_neg = false;
        }
    }
    if !all_pos && !all_neg {
        return Some(format!("{name} が厳密凸ではない"));
    }
    None
}

fn check_preview_bounds_json(v: &J, max_dim: u64) -> Option<String> {
    if v.is_null() {
        return None;
    }
    let Some(obj) = v.as_object() else {
        return Some("previewBounds がオブジェクトまたは null ではない".into());
    };
    for key in obj.keys() {
        if !matches!(key.as_str(), "x" | "y" | "w" | "h") {
            return Some(format!("previewBounds に未知キー {key}"));
        }
    }
    let Some(x) = json_i64(obj.get("x")) else {
        return Some("previewBounds.x が整数ではない".into());
    };
    let Some(y) = json_i64(obj.get("y")) else {
        return Some("previewBounds.y が整数ではない".into());
    };
    let Some(w) = json_u64(obj.get("w")) else {
        return Some("previewBounds.w が非負整数ではない".into());
    };
    let Some(h) = json_u64(obj.get("h")) else {
        return Some("previewBounds.h が非負整数ではない".into());
    };
    if w == 0
        || h == 0
        || w > max_dim
        || h > max_dim
        || w > u64::from(u32::MAX)
        || h > u64::from(u32::MAX)
    {
        return Some(format!("previewBounds 寸法 ({w}x{h}) が範囲外"));
    }
    let max_d = i64::try_from(max_dim).unwrap_or(i64::MAX);
    let min_xy = -4i64.saturating_mul(max_d);
    let max_xy = 5i64.saturating_mul(max_d);
    if !coord_ok(x)
        || !coord_ok(y)
        || x < min_xy
        || x > max_xy
        || y < min_xy
        || y > max_xy
        || x.checked_add(w as i64).is_none()
        || y.checked_add(h as i64).is_none()
    {
        return Some(format!("previewBounds 座標 ({x},{y}) が範囲外"));
    }
    None
}

fn check_size_json(v: &J, max_dim: u64) -> Option<String> {
    if v.is_null() {
        return None;
    }
    let Some(obj) = v.as_object() else {
        return Some("size がオブジェクトまたは null ではない".into());
    };
    for key in obj.keys() {
        if !matches!(key.as_str(), "w" | "h") {
            return Some(format!("size に未知キー {key}"));
        }
    }
    let Some(w) = json_u64(obj.get("w")) else {
        return Some("size.w が非負整数ではない".into());
    };
    let Some(h) = json_u64(obj.get("h")) else {
        return Some("size.h が非負整数ではない".into());
    };
    if w == 0
        || h == 0
        || w > max_dim
        || h > max_dim
        || w > u64::from(u32::MAX)
        || h > u64::from(u32::MAX)
    {
        return Some(format!("size ({w}x{h}) が 1..={max_dim} 外"));
    }
    None
}

/// 凍結した M24 変形 4 操作パラメータ仕様の独立検査（`docs/editing.md §24.1–§24.4`）。
///
/// エンジンが受理した引数に対して本関数が `Some(reason)` を返した場合、仕様と実装の乖離として
/// ファズを即座に `EngineError::Internal` で失敗させる。
///
/// - `Op::infer` 内の引数・形式（`outside == "mask"`）・隠し引数（`previewBounds`/`previewLevel`/`scaleLevel`/`size`）
///   および `cx.limits` 検査は無効化ノード（`enabled == false`）でもすべて実行される（無効化ノードでスキップされるのは
///   `finish_node_with_need_shapes` の `expand` 出力形に対する `limits.check` のみ）。
/// - `canonical_params` で正規化される浮動小数表記の整数（例：`8.0`）を整数と同等に受理する。
pub fn out_of_frozen_range(op: &str, fmt: PixelFormat, max_dim: u64, params: &J) -> Option<String> {
    let Some(obj) = params.as_object() else {
        return Some(format!("{op} の引数がオブジェクトではない"));
    };
    match op {
        "image.transform" => {
            for k in obj.keys() {
                if !matches!(
                    k.as_str(),
                    "corners" | "canvas" | "outside" | "filter" | "previewBounds"
                ) {
                    return Some(format!("image.transform に未知キー {k}"));
                }
            }
            if let Some(c) = obj.get("corners")
                && let Some(err) =
                    check_quad_json(c, TRANSFORM_COORD_MIN, TRANSFORM_COORD_MAX, "corners")
            {
                return Some(err);
            }
            if let Some(cv) = obj.get("canvas")
                && !matches!(cv.as_str(), Some("expand" | "keep"))
            {
                return Some(format!("image.transform の不正 canvas: {cv}"));
            }
            let outside = match obj.get("outside") {
                None => "transparent",
                Some(v) => match v.as_str() {
                    Some(s @ ("transparent" | "clamp" | "mask")) => s,
                    _ => return Some(format!("image.transform の不正 outside: {v}")),
                },
            };
            if outside == "mask" && !is_mask_format(fmt) {
                return Some(format!(
                    "image.transform outside=mask が非マスク形式 {fmt:?} で通った"
                ));
            }
            if let Some(fl) = obj.get("filter")
                && !fl.as_str().is_some_and(|s| FILTERS.contains(&s))
            {
                return Some(format!("image.transform の不正 filter: {fl}"));
            }
            if let Some(pb) = obj.get("previewBounds")
                && let Some(err) = check_preview_bounds_json(pb, max_dim)
            {
                return Some(err);
            }
            None
        }
        "image.perspective" => {
            for k in obj.keys() {
                if !matches!(
                    k.as_str(),
                    "mode"
                        | "vertical"
                        | "horizontal"
                        | "aspect"
                        | "quad"
                        | "canvas"
                        | "filter"
                        | "size"
                ) {
                    return Some(format!("image.perspective に未知キー {k}"));
                }
            }
            if let Some(m) = obj.get("mode")
                && !matches!(m.as_str(), Some("sliders" | "quad"))
            {
                return Some(format!("image.perspective の不正 mode: {m}"));
            }
            for key in ["vertical", "horizontal", "aspect"] {
                if let Some(v) = obj.get(key) {
                    let Some(f) = json_f64(Some(v)) else {
                        return Some(format!("image.perspective.{key} が有限数ではない"));
                    };
                    if !(-100.0..=100.0).contains(&f) {
                        return Some(format!("image.perspective.{key}={f} が -100..=100 外"));
                    }
                }
            }
            if let Some(q) = obj.get("quad")
                && let Some(err) =
                    check_quad_json(q, PERSPECTIVE_QUAD_MIN, PERSPECTIVE_QUAD_MAX, "quad")
            {
                return Some(err);
            }
            if let Some(cv) = obj.get("canvas")
                && !matches!(cv.as_str(), Some("crop" | "keep" | "expand"))
            {
                return Some(format!("image.perspective の不正 canvas: {cv}"));
            }
            if let Some(fl) = obj.get("filter")
                && !fl.as_str().is_some_and(|s| FILTERS.contains(&s))
            {
                return Some(format!("image.perspective の不正 filter: {fl}"));
            }
            if let Some(sz) = obj.get("size")
                && let Some(err) = check_size_json(sz, max_dim)
            {
                return Some(err);
            }
            None
        }
        "image.warp" => {
            for k in obj.keys() {
                if !matches!(
                    k.as_str(),
                    "cols"
                        | "rows"
                        | "points"
                        | "canvas"
                        | "outside"
                        | "filter"
                        | "previewBounds"
                        | "previewLevel"
                ) {
                    return Some(format!("image.warp に未知キー {k}"));
                }
            }
            let cols = match obj.get("cols") {
                None => 3u64,
                Some(v) => match json_u64(Some(v)) {
                    Some(c)
                        if (u64::from(WARP_GRID_MIN)..=u64::from(WARP_GRID_MAX)).contains(&c) =>
                    {
                        c
                    }
                    _ => return Some(format!("image.warp の不正 cols: {v}")),
                },
            };
            let rows = match obj.get("rows") {
                None => 3u64,
                Some(v) => match json_u64(Some(v)) {
                    Some(r)
                        if (u64::from(WARP_GRID_MIN)..=u64::from(WARP_GRID_MAX)).contains(&r) =>
                    {
                        r
                    }
                    _ => return Some(format!("image.warp の不正 rows: {v}")),
                },
            };
            let want_len = ((cols + 1) * (rows + 1)) as usize;
            if let Some(pts) = obj.get("points") {
                let Some(arr) = pts.as_array() else {
                    return Some("image.warp.points が配列ではない".into());
                };
                if arr.len() != want_len {
                    return Some(format!(
                        "image.warp.points 長 {} != (cols+1)*(rows+1)={want_len}",
                        arr.len()
                    ));
                }
                for (i, pt) in arr.iter().enumerate() {
                    let Some(pair) = pt.as_array() else {
                        return Some(format!("image.warp.points[{i}] が配列ではない"));
                    };
                    if pair.len() != 2 {
                        return Some(format!("image.warp.points[{i}] の長さが 2 ではない"));
                    }
                    let Some(x) = json_f64(pair.first()) else {
                        return Some(format!("image.warp.points[{i}][0] が有限数ではない"));
                    };
                    let Some(y) = json_f64(pair.get(1)) else {
                        return Some(format!("image.warp.points[{i}][1] が有限数ではない"));
                    };
                    if !(WARP_COORD_MIN..=WARP_COORD_MAX).contains(&x)
                        || !(WARP_COORD_MIN..=WARP_COORD_MAX).contains(&y)
                    {
                        return Some(format!(
                            "image.warp.points[{i}]=({x},{y}) が [{WARP_COORD_MIN},{WARP_COORD_MAX}] 外"
                        ));
                    }
                }
            } else if want_len != 16 {
                // 既定の points は 3×3 用 16 点なので、cols/rows が 3×3 以外なら不一致
                return Some(format!(
                    "image.warp.points 省略時の既定長 16 != (cols+1)*(rows+1)={want_len}"
                ));
            }
            if let Some(cv) = obj.get("canvas")
                && !matches!(cv.as_str(), Some("expand" | "keep"))
            {
                return Some(format!("image.warp の不正 canvas: {cv}"));
            }
            let outside = match obj.get("outside") {
                None => "transparent",
                Some(v) => match v.as_str() {
                    Some(s @ ("transparent" | "clamp" | "mask")) => s,
                    _ => return Some(format!("image.warp の不正 outside: {v}")),
                },
            };
            if outside == "mask" && !is_mask_format(fmt) {
                return Some(format!(
                    "image.warp outside=mask が非マスク形式 {fmt:?} で通った"
                ));
            }
            if let Some(fl) = obj.get("filter")
                && !fl.as_str().is_some_and(|s| FILTERS.contains(&s))
            {
                return Some(format!("image.warp の不正 filter: {fl}"));
            }
            if let Some(pb) = obj.get("previewBounds")
                && let Some(err) = check_preview_bounds_json(pb, max_dim)
            {
                return Some(err);
            }
            if let Some(pl) = obj.get("previewLevel") {
                match json_u64(Some(pl)) {
                    Some(lv) if lv <= u64::from(MAX_LEVEL) => {}
                    _ => return Some(format!("image.warp の不正 previewLevel: {pl}")),
                }
            }
            None
        }
        "image.liquify" => {
            for k in obj.keys() {
                if !matches!(k.as_str(), "strokes" | "filter" | "edge" | "scaleLevel") {
                    return Some(format!("image.liquify に未知キー {k}"));
                }
            }
            if let Some(fl) = obj.get("filter")
                && !fl.as_str().is_some_and(|s| FILTERS.contains(&s))
            {
                return Some(format!("image.liquify の不正 filter: {fl}"));
            }
            if let Some(ed) = obj.get("edge")
                && !matches!(ed.as_str(), Some("clamp" | "transparent"))
            {
                return Some(format!("image.liquify の不正 edge: {ed}"));
            }
            if let Some(sl) = obj.get("scaleLevel") {
                match json_u64(Some(sl)) {
                    Some(lv) if lv <= u64::from(MAX_LEVEL) => {}
                    _ => return Some(format!("image.liquify の不正 scaleLevel: {sl}")),
                }
            }
            if let Some(strokes_v) = obj.get("strokes") {
                let Some(strokes) = strokes_v.as_array() else {
                    return Some("image.liquify.strokes が配列ではない".into());
                };
                for (idx, sv) in strokes.iter().enumerate() {
                    let Some(so) = sv.as_object() else {
                        return Some(format!("strokes[{idx}] がオブジェクトではない"));
                    };
                    for k in so.keys() {
                        if !matches!(
                            k.as_str(),
                            "tool"
                                | "size"
                                | "hardness"
                                | "strength"
                                | "spacing"
                                | "points"
                                | "carryRem"
                                | "skipFirst"
                                | "prevDab"
                        ) {
                            return Some(format!("strokes[{idx}] に未知キー {k}"));
                        }
                    }
                    let Some(tool) = so.get("tool").and_then(J::as_str) else {
                        return Some(format!("strokes[{idx}].tool が文字列ではない"));
                    };
                    if !LIQUIFY_TOOLS.contains(&tool) {
                        return Some(format!("strokes[{idx}].tool={tool} が未知"));
                    }
                    let Some(size) = json_u64(so.get("size")) else {
                        return Some(format!("strokes[{idx}].size が非負整数ではない"));
                    };
                    if size == 0 || size > u64::from(MAX_SOFT_BRUSH_SIZE) {
                        return Some(format!("strokes[{idx}].size={size} が 1..=512 外"));
                    }
                    let Some(hardness) = json_u64(so.get("hardness")) else {
                        return Some(format!("strokes[{idx}].hardness が非負整数ではない"));
                    };
                    if hardness > 100 {
                        return Some(format!("strokes[{idx}].hardness={hardness} が 0..=100 外"));
                    }
                    let Some(strength) = json_u64(so.get("strength")) else {
                        return Some(format!("strokes[{idx}].strength が非負整数ではない"));
                    };
                    if strength == 0 || strength > 100 {
                        return Some(format!("strokes[{idx}].strength={strength} が 1..=100 外"));
                    }
                    let spacing = match so.get("spacing") {
                        None => 15u64,
                        Some(v) => match json_u64(Some(v)) {
                            Some(sp) if sp >= 1 && sp <= u64::from(MAX_SOFT_BRUSH_SPACING) => sp,
                            _ => return Some(format!("strokes[{idx}].spacing が 1..=500 外")),
                        },
                    };
                    let Some(pts_str) = so.get("points").and_then(J::as_str) else {
                        return Some(format!("strokes[{idx}].points が文字列ではない"));
                    };
                    let pts = match FixedPointList::unpack(pts_str) {
                        Ok(p) => p,
                        Err(e) => return Some(format!("strokes[{idx}].points 不正: {e}")),
                    };
                    if pts.0.is_empty() || pts.0.len() > MAX_PATH_VERTICES {
                        return Some(format!("strokes[{idx}].points 長 {} が範囲外", pts.0.len()));
                    }
                    let skip_first = match so.get("skipFirst") {
                        None => false,
                        Some(v) => match v.as_bool() {
                            Some(b) => b,
                            None => {
                                return Some(format!("strokes[{idx}].skipFirst が bool ではない"));
                            }
                        },
                    };
                    let carry_rem = match so.get("carryRem") {
                        None => 0u64,
                        Some(v) => match json_u64(Some(v)) {
                            Some(c) => c,
                            None => {
                                return Some(format!("strokes[{idx}].carryRem が非負整数ではない"));
                            }
                        },
                    };
                    let prev_dab_v = so.get("prevDab").filter(|v| !v.is_null());
                    if !skip_first {
                        if carry_rem != 0 {
                            return Some(format!(
                                "strokes[{idx}] skipFirst=false で carryRem={carry_rem} != 0"
                            ));
                        }
                        if prev_dab_v.is_some() {
                            return Some(format!(
                                "strokes[{idx}] skipFirst=false で prevDab が指定された"
                            ));
                        }
                    } else {
                        let step = liquify_dab_step(size as u16, spacing as u16);
                        if carry_rem >= step {
                            return Some(format!(
                                "strokes[{idx}] carryRem={carry_rem} >= step={step}"
                            ));
                        }
                        if tool == "push" {
                            let Some(po) = prev_dab_v.and_then(J::as_object) else {
                                return Some(format!(
                                    "strokes[{idx}] push skipFirst=true に prevDab がない"
                                ));
                            };
                            for k in po.keys() {
                                if !matches!(k.as_str(), "x" | "y") {
                                    return Some(format!("strokes[{idx}].prevDab に未知キー {k}"));
                                }
                            }
                            let Some(px) = json_i64(po.get("x")) else {
                                return Some(format!("strokes[{idx}].prevDab.x が整数ではない"));
                            };
                            let Some(py) = json_i64(po.get("y")) else {
                                return Some(format!("strokes[{idx}].prevDab.y が整数ではない"));
                            };
                            if !fixed_coord_ok(px) || !fixed_coord_ok(py) {
                                return Some(format!(
                                    "strokes[{idx}].prevDab=({px},{py}) が FIXED_COORD_LIMIT 外"
                                ));
                            }
                        } else if prev_dab_v.is_some() {
                            return Some(format!(
                                "strokes[{idx}] 非 push ({tool}) で prevDab が指定された"
                            ));
                        }
                    }
                }
            }
            None
        }
        other => Some(format!("未知操作 {other}")),
    }
}

/// 共通の描画・決定性・範囲描画（`render_area`）・キャッシュ（`render_cached`）・`plan_level(1)/(2)` 検査。
fn verify_single_op(
    engine: &Engine,
    op: &str,
    head: &M24ArgsHead,
    fmt: PixelFormat,
    val: Value,
    params: J,
) -> Result<M24Outcome, EngineError> {
    let enabled = (head.flags & 1) == 0;
    let graph = single_op_graph(op, params.clone(), enabled);
    let shapes = BTreeMap::from([(InputId(0), val.shape())]);
    let plan = match engine.compile(&graph, &shapes) {
        Ok(p) => p,
        Err(_issues) => return Ok(M24Outcome::Refused),
    };
    if let Some(reason) = out_of_frozen_range(op, fmt, FUZZ_MAX_DIM, &params) {
        return Err(EngineError::Internal(format!(
            "凍結範囲外の引数が受理されました: {reason} (op={op}, enabled={enabled}, fmt={fmt:?}, params={params})"
        )));
    }

    let src = Digest([head.seed; 32]);
    let inputs = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val.clone(),
            source: src,
        },
    )]);
    let r1 = match engine.render(&plan, &inputs, &NoMonitor) {
        Ok(r) => r,
        Err(e) if is_refusable_error(&e) => return Ok(M24Outcome::Refused),
        Err(e) => return Err(e),
    };
    let d1 = r1.outputs[0].value.digest()?;
    let r2 = engine.render(&plan, &inputs, &NoMonitor)?;
    let d2 = r2.outputs[0].value.digest()?;
    if d1 != d2 || r1.warnings != r2.warnings {
        return Err(EngineError::Internal(format!(
            "{op}: 同一入力の再描画でダイジェストまたは警告が一致しません"
        )));
    }
    if r1.outputs[0].value.shape() != plan.output_shapes()[0].1 {
        return Err(EngineError::Internal(format!(
            "{op}: 出力の形が plan.output_shapes() と一致しません"
        )));
    }

    // キャッシュ経路（verify_hits）の 1 ビット一致
    let fp_inputs = BTreeMap::from([(InputId(0), FingerprintedInput::new(val.clone(), src)?)]);
    let mut cache = NodeCache::new(32 << 20);
    let opts = RenderOptions {
        digests: true,
        focus: Some(NodeId(1)),
        verify_hits: true,
    };
    let rc1 = engine.render_cached(&plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    if rc1.outputs[0].digest != Some(d1) {
        return Err(EngineError::Internal(format!(
            "{op}: render_cached 初回が全量 render と一致しません"
        )));
    }
    let rc2 = engine.render_cached(&plan, &fp_inputs, &mut cache, &opts, &NoMonitor)?;
    if rc2.outputs[0].digest != Some(d1) {
        return Err(EngineError::Internal(format!(
            "{op}: render_cached キャッシュヒットが全量 render と一致しません"
        )));
    }

    // 範囲描画（E31）：部分矩形が全量描画の切り出しと 1 ビット一致すること
    if let Value::Image(full_im) = &r1.outputs[0].value {
        let ow = full_im.px.width();
        let oh = full_im.px.height();
        let rx = if ow > 256 && (head.region & 1) == 0 {
            248u32.min(ow.saturating_sub(1))
        } else {
            u32::from(head.region) % ow.max(1)
        };
        let ry = if oh > 256 && (head.region & 2) == 0 {
            248u32.min(oh.saturating_sub(1))
        } else {
            u32::from(head.region / 3) % oh.max(1)
        };
        let rw = (ow - rx).min(1 + u32::from(head.region % 24));
        let rh = (oh - ry).min(1 + u32::from((head.region / 5) % 24));
        let rect = IRect::new(i64::from(rx), i64::from(ry), rw, rh);
        let req = AreaRequest {
            output: OutputId(0),
            area: Area::rect(0, rect),
        };
        let mut area_cache = NodeCache::new(32 << 20);
        let ra = engine.render_area(&plan, &fp_inputs, &mut area_cache, &req, None, &NoMonitor)?;
        if op != "image.liquify" && ra.stats.fallbacks != 0 {
            return Err(EngineError::Internal(format!(
                "{op}: REGION = true 操作なのに render_area で fallbacks={} が発生しました",
                ra.stats.fallbacks
            )));
        }
        let bpp = full_im.px.format().bytes_per_pixel();
        let mut full_buf = vec![0u8; rw as usize * rh as usize * bpp];
        let mut area_buf = vec![0u8; rw as usize * rh as usize * bpp];
        full_im.px.read_rect(rect, &mut full_buf)?;
        ra.value.read_rect(0, rect, &mut area_buf)?;
        if full_buf != area_buf {
            return Err(EngineError::Internal(format!(
                "{op}: render_area({rect:?}) と全量 render の切り出し画素が一致しません"
            )));
        }

        // 複数タイル（260×260）かつ REGION = true の 3 操作では、上流に REGION = true の adjust.exposure を
        // 挟んで実際に穴あきタイルを持つ PartialValue 上で render_area を検証し、Reach::{Transform,Warp} の
        // ホール読み出しバグをファズで直接捕捉する。
        if op != "image.liquify"
            && enabled
            && (head.flags & 0x74) == 0x04
            && fmt != PixelFormat::Indexed8
        {
            let mut g_chain = Graph::new_single();
            let exp_id = g_chain.push_linear("adjust.exposure", 1, json!({ "ev": 0.25 }), 0)?;
            let op_id = NodeId(g_chain.next_id);
            g_chain.next_id += 1;
            g_chain.nodes.push(Node {
                id: op_id,
                op: op.to_string(),
                v: 1,
                params: params.clone(),
                inputs: vec![PortRef::Node { id: exp_id }],
                seed: 0,
                enabled: true,
                meta: None,
            });
            g_chain.outputs[0].from = PortRef::Node { id: op_id };
            if let Ok(chain_plan) = engine.compile(&g_chain, &shapes)
                && let Ok(chain_full) = engine.render(&chain_plan, &inputs, &NoMonitor)
                && let Value::Image(chain_im) = &chain_full.outputs[0].value
            {
                let mut chain_cache = NodeCache::new(32 << 20);
                let ra_chain = engine.render_area(
                    &chain_plan,
                    &fp_inputs,
                    &mut chain_cache,
                    &req,
                    None,
                    &NoMonitor,
                )?;
                if ra_chain.stats.fallbacks != 0 {
                    return Err(EngineError::Internal(format!(
                        "{op}: 上流穴あきチェーンの render_area で fallbacks={} が発生しました",
                        ra_chain.stats.fallbacks
                    )));
                }
                let mut c_full = vec![0u8; rw as usize * rh as usize * bpp];
                let mut c_area = vec![0u8; rw as usize * rh as usize * bpp];
                chain_im.px.read_rect(rect, &mut c_full)?;
                ra_chain.value.read_rect(0, rect, &mut c_area)?;
                if c_full != c_area {
                    return Err(EngineError::Internal(format!(
                        "{op}: 上流穴あきチェーンの render_area({rect:?}) が全量 render と一致しません"
                    )));
                }
            }
        }
    }

    // 縮小プレビューレベル 1・レベル 2（plan_level）がパニックせず通ること（出力が制限を超える縮小は拒否許容）
    for lv in [1u8, 2u8] {
        let lp = match engine.plan_level(&plan, lv) {
            Ok(lp) => lp,
            Err(e) if is_refusable_error(&e) => continue,
            Err(e) => return Err(e),
        };
        let mut lvl_cache = NodeCache::new(32 << 20);
        let res = engine.render_cached(
            &lp.plan,
            &fp_inputs,
            &mut lvl_cache,
            &RenderOptions {
                digests: false,
                focus: Some(NodeId(1)),
                verify_hits: false,
            },
            &NoMonitor,
        );
        match res {
            Ok(_) => {}
            Err(e) if is_refusable_error(&e) => {}
            Err(e) => return Err(e),
        }
    }

    Ok(M24Outcome::Passed)
}

/// バイト列から固定小数点 1 座標を読む（`[-0.5, 1.5]` 正規化範囲付近を中心に境界も突く）。
fn coord_from_byte(b: u8, span: f64, lo: f64) -> f64 {
    lo + (f64::from(b) / 255.0) * span
}

fn build_transform_params(head: &M24ArgsHead, w: u32, h: u32, body: &[u8]) -> J {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let corners: [[f64; 2]; 4] = match head.aux0 % 7 {
        // 恒等
        0 => UNIT_QUAD,
        // 緩やかな射影凸四角形
        1 => {
            let dx = (f64::from(at(0)) - 128.0) / 512.0;
            let dy = (f64::from(at(1)) - 128.0) / 512.0;
            [
                [-0.08 + dx, 0.04 + dy],
                [1.06 - dx * 0.5, -0.05 + dy],
                [0.98 + dx * 0.4, 1.07 - dy * 0.5],
                [0.03 - dx * 0.3, 0.96 + dy * 0.4],
            ]
        }
        // 鏡像反転（左右または上下反転の凸四角形）
        2 => [[1.02, -0.02], [-0.03, 0.03], [0.02, 1.04], [0.99, 0.97]],
        // 強い台形・消失線近傍
        3 => {
            let top_in = 0.25 + (f64::from(at(0) % 40) / 100.0);
            [
                [top_in, 0.15],
                [1.0 - top_in * 0.5, 0.10],
                [1.15, 1.05],
                [-0.15, 0.98],
            ]
        }
        // 凹四角形（拒否対象）
        4 => [[0.0, 0.0], [1.0, 0.0], [0.25, 0.25], [0.0, 1.0]],
        // 自己交差（ちょうちょ型・拒否対象）
        5 => [[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0]],
        // 任意座標（範囲外含む）
        _ => [
            [
                coord_from_byte(at(0), 11.0, -5.0),
                coord_from_byte(at(1), 11.0, -5.0),
            ],
            [
                coord_from_byte(at(2), 11.0, -5.0),
                coord_from_byte(at(3), 11.0, -5.0),
            ],
            [
                coord_from_byte(at(4), 11.0, -5.0),
                coord_from_byte(at(5), 11.0, -5.0),
            ],
            [
                coord_from_byte(at(6), 11.0, -5.0),
                coord_from_byte(at(7), 11.0, -5.0),
            ],
        ],
    };
    let canvas = if (head.aux1 & 1) == 0 {
        "expand"
    } else {
        "keep"
    };
    let outside = match (head.aux1 >> 1) % 3 {
        0 => "transparent",
        1 => "clamp",
        _ => "mask",
    };
    let filter = FILTERS[usize::from(head.aux1 >> 3) % FILTERS.len()];
    let preview_bounds = match head.aux2 % 5 {
        0..=2 => J::Null,
        3 => {
            json!({ "x": -2, "y": -1, "w": (w + 4).min(FUZZ_MAX_DIM as u32), "h": (h + 3).min(FUZZ_MAX_DIM as u32) })
        }
        _ => {
            // 境界／不正 previewBounds（w=0 または max_dim 超過）
            if (head.aux3 & 1) == 0 {
                json!({ "x": 0, "y": 0, "w": 0, "h": 4 })
            } else {
                json!({ "x": 0, "y": 0, "w": FUZZ_MAX_DIM + 1, "h": 4 })
            }
        }
    };
    json!({
        "corners": corners,
        "canvas": canvas,
        "outside": outside,
        "filter": filter,
        "previewBounds": preview_bounds,
    })
}

fn build_perspective_params(head: &M24ArgsHead, w: u32, h: u32, body: &[u8]) -> J {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let mode = if (head.aux0 & 1) == 0 {
        "sliders"
    } else {
        "quad"
    };
    let (vertical, horizontal, aspect) = match (head.aux0 >> 1) % 5 {
        0 => (0.0, 0.0, 0.0),
        1 => (
            (f64::from(at(0)) - 128.0) * 0.75,
            (f64::from(at(1)) - 128.0) * 0.75,
            (f64::from(at(2)) - 128.0) * 0.6,
        ),
        2 => (100.0, -100.0, 100.0),
        3 => (-100.0, 100.0, -100.0),
        _ => (125.0, 0.0, 0.0), // 範囲外（拒否対象）
    };
    let quad: [[f64; 2]; 4] = match (head.aux0 >> 4) % 5 {
        0 => UNIT_QUAD,
        1 => [
            [0.08 + f64::from(at(3) % 20) / 200.0, 0.06],
            [0.92 - f64::from(at(4) % 20) / 200.0, 0.09],
            [0.96, 0.94],
            [0.04, 0.91],
        ],
        2 => [[-0.15, 0.05], [1.12, -0.08], [1.05, 1.15], [-0.08, 0.96]],
        3 => [[0.0, 0.0], [1.0, 0.0], [0.3, 0.25], [0.0, 1.0]], // 凹（拒否対象）
        _ => [[-1.5, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], // 範囲外（拒否対象）
    };
    let canvas = match head.aux1 % 3 {
        0 => "crop",
        1 => "keep",
        _ => "expand",
    };
    let filter = FILTERS[usize::from(head.aux1 >> 2) % FILTERS.len()];
    let size = match head.aux2 % 4 {
        0 | 1 => J::Null,
        2 => json!({ "w": (w / 2).max(1), "h": (h / 2).max(1) }),
        _ => {
            if (head.aux3 & 1) == 0 {
                json!({ "w": 0, "h": 4 })
            } else {
                json!({ "w": FUZZ_MAX_DIM + 2, "h": 4 })
            }
        }
    };
    json!({
        "mode": mode,
        "vertical": vertical,
        "horizontal": horizontal,
        "aspect": aspect,
        "quad": quad,
        "canvas": canvas,
        "filter": filter,
        "size": size,
    })
}

fn build_warp_params(head: &M24ArgsHead, w: u32, h: u32, body: &[u8]) -> J {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let cols = match head.aux0 % 10 {
        0 => 0u8, // 範囲外（拒否）
        9 => 9u8, // 範囲外（拒否）
        n => n,
    };
    let rows = match (head.aux0 >> 4) % 9 {
        0 => 1u8,
        8 => 8u8,
        n => n,
    };
    let safe_c = cols.clamp(WARP_GRID_MIN, WARP_GRID_MAX);
    let safe_r = rows.clamp(WARP_GRID_MIN, WARP_GRID_MAX);
    let mut points = match head.aux2 % 7 {
        0 => uniform_warp_grid(safe_c, safe_r),
        1 => warp_preset_grid(
            WarpPreset::Arch,
            safe_c,
            safe_r,
            (f64::from(at(0)) - 128.0) / 128.0,
        ),
        2 => warp_preset_grid(
            WarpPreset::Flag,
            safe_c,
            safe_r,
            (f64::from(at(0)) - 128.0) / 128.0,
        ),
        3 => warp_preset_grid(
            WarpPreset::Bulge,
            safe_c,
            safe_r,
            (f64::from(at(0)) - 128.0) / 128.0,
        ),
        4 => warp_preset_grid(
            WarpPreset::Wave,
            safe_c,
            safe_r,
            (f64::from(at(0)) - 128.0) / 128.0,
        ),
        5 => {
            // 折り返し・自己重なりセル（z-order 最後優先の決定性確認）
            let mut pts = uniform_warp_grid(safe_c, safe_r);
            let len = pts.len();
            if len >= 4 {
                pts.swap(0, len - 1);
            }
            pts
        }
        _ => {
            // 点数不一致または範囲外（拒否対象）
            let mut pts = uniform_warp_grid(safe_c, safe_r);
            if (head.aux3 & 1) == 0 {
                pts.pop();
            } else if let Some(first) = pts.first_mut() {
                first[0] = 6.5;
            }
            pts
        }
    };
    if (head.aux3 & 2) != 0 && !points.is_empty() {
        let idx = usize::from(at(1)) % points.len();
        points[idx][0] = (points[idx][0] + (f64::from(at(2)) - 128.0) / 400.0)
            .clamp(WARP_COORD_MIN, WARP_COORD_MAX);
        points[idx][1] = (points[idx][1] + (f64::from(at(3)) - 128.0) / 400.0)
            .clamp(WARP_COORD_MIN, WARP_COORD_MAX);
    }
    let canvas = if (head.aux1 & 1) == 0 {
        "keep"
    } else {
        "expand"
    };
    let outside = match (head.aux1 >> 1) % 3 {
        0 => "transparent",
        1 => "clamp",
        _ => "mask",
    };
    let filter = FILTERS[usize::from(head.aux1 >> 3) % FILTERS.len()];
    let preview_level = match head.aux3 >> 5 {
        0..=3 => head.aux3 >> 5,
        4 => 4, // 範囲外（拒否）
        _ => 1,
    };
    let preview_bounds = if (head.aux3 & 4) != 0 {
        json!({ "x": 0, "y": 0, "w": w.max(1), "h": h.max(1) })
    } else {
        J::Null
    };
    json!({
        "cols": cols,
        "rows": rows,
        "points": points,
        "canvas": canvas,
        "outside": outside,
        "filter": filter,
        "previewBounds": preview_bounds,
        "previewLevel": preview_level,
    })
}

fn build_liquify_params(head: &M24ArgsHead, w: u32, h: u32, body: &[u8]) -> J {
    let at = |i: usize| body.get(i).copied().unwrap_or(0);
    let filter = FILTERS[usize::from(head.aux1) % FILTERS.len()];
    let edge = if (head.aux1 & 4) == 0 {
        "clamp"
    } else {
        "transparent"
    };
    let scale_level = match (head.aux1 >> 3) % 5 {
        4 => 4u8, // 範囲外（拒否）
        lv => lv,
    };
    if head.aux0 == 0 && (head.aux3 & 1) == 0 && body.is_empty() {
        return json!({
            "strokes": [],
            "filter": filter,
            "edge": edge,
            "scaleLevel": scale_level,
        });
    }
    let tool = match head.aux0 % 7 {
        6 => "unknownTool",
        k => LIQUIFY_TOOLS[usize::from(k)],
    };
    let size: u64 = match at(0) % 6 {
        0 => 0, // 拒否
        1 => 1,
        2 => 8,
        3 => 24,
        4 => 513, // 拒否
        _ => 2 + u64::from(at(0) % 48),
    };
    let hardness: u64 = match at(1) % 5 {
        0 => 0,
        1 => 50,
        2 => 100,
        3 => 101, // 拒否
        _ => u64::from(at(1) % 101),
    };
    let strength: u64 = match at(2) % 5 {
        0 => 0, // 拒否
        1 => 1,
        2 => 70,
        3 => 101, // 拒否
        _ => 1 + u64::from(at(2) % 100),
    };
    let spacing: u64 = match at(3) % 5 {
        0 => 0, // 拒否
        1 => 15,
        2 => 500,
        3 => 501, // 拒否
        _ => 1 + u64::from(at(3) % 100),
    };
    let n_pts = 1 + usize::from(at(4) % 6);
    let mut pts = Vec::with_capacity(n_pts);
    for k in 0..n_pts {
        let bx = at(5 + k * 2);
        let by = at(6 + k * 2);
        let x = i64::from(u32::from(bx) % w.max(1)) * FIXED_SCALE + i64::from(bx & 0x7f);
        let y = i64::from(u32::from(by) % h.max(1)) * FIXED_SCALE + i64::from(by & 0x7f);
        pts.push(IPoint { x, y });
    }
    let skip_first = (head.aux2 & 1) != 0;
    let carry_rem: u64 = if (head.aux2 & 2) != 0 {
        u64::from(at(17)) * 4
    } else {
        0
    };
    let mut stroke = json!({
        "tool": tool,
        "size": size,
        "hardness": hardness,
        "strength": strength,
        "spacing": spacing,
        "points": FixedPointList(pts).pack(),
        "carryRem": carry_rem,
        "skipFirst": skip_first,
    });
    if (head.aux2 & 4) != 0 {
        let px = if (head.aux3 & 1) != 0 {
            crate::geom::FIXED_COORD_LIMIT + 1
        } else {
            i64::from(w / 2) * FIXED_SCALE
        };
        let py = i64::from(h / 2) * FIXED_SCALE;
        if let Some(m) = stroke.as_object_mut() {
            m.insert("prevDab".into(), json!({ "x": px, "y": py }));
        }
    }
    json!({
        "strokes": [stroke],
        "filter": filter,
        "edge": edge,
        "scaleLevel": scale_level,
    })
}

/// 系統 1：`image.transform` v1。
fn run_transform_case(head: &M24ArgsHead, body: &[u8]) -> Result<M24Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let val = make_image(fmt, w, h, head.pattern, head.seed, false)?;
    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M24Outcome::Refused),
        }
    } else {
        build_transform_params(head, w, h, body)
    };
    verify_single_op(&engine, "image.transform", head, fmt, val, params)
}

/// 系統 2：`image.perspective` v1。
fn run_perspective_case(head: &M24ArgsHead, body: &[u8]) -> Result<M24Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let val = make_image(fmt, w, h, head.pattern, head.seed, false)?;
    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M24Outcome::Refused),
        }
    } else {
        build_perspective_params(head, w, h, body)
    };
    verify_single_op(&engine, "image.perspective", head, fmt, val, params)
}

/// 系統 3：`image.warp` v1。
fn run_warp_case(head: &M24ArgsHead, body: &[u8]) -> Result<M24Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let val = make_image(fmt, w, h, head.pattern, head.seed, false)?;
    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M24Outcome::Refused),
        }
    } else {
        build_warp_params(head, w, h, body)
    };
    verify_single_op(&engine, "image.warp", head, fmt, val, params)
}

/// 系統 4：`image.liquify` v1（通常検証 ＋ 0 ダブ微小チャンク E21 1 ビット一致 ＋ 0 容量／小容量 `NodeCache`
/// での `OpState` 退避フォールバック一致検証）。
fn run_liquify_case(head: &M24ArgsHead, body: &[u8]) -> Result<M24Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let val = make_image(fmt, w, h, head.pattern, head.seed, false)?;

    // bit 3 が立っていて生 JSON でなければ：0 ダブ微小チャンク分割 E21 ＋ 小容量／0 容量キャッシュ退避フォールバック検証
    if (head.flags & 0x08) != 0 && body.first() != Some(&b'{') {
        return run_liquify_chunk_and_eviction_case(&engine, head, fmt, w, h, val);
    }

    let params = if body.first() == Some(&b'{') {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M24Outcome::Refused),
        }
    } else {
        build_liquify_params(head, w, h, body)
    };
    verify_single_op(&engine, "image.liquify", head, fmt, val, params)
}

/// `image.liquify` の 0 ダブ微小チャンク分割 E21 1 ビット一致および 0 容量／小容量 `NodeCache` 退避フォールバック一致。
fn run_liquify_chunk_and_eviction_case(
    engine: &Engine,
    head: &M24ArgsHead,
    fmt: PixelFormat,
    w: u32,
    h: u32,
    val: Value,
) -> Result<M24Outcome, EngineError> {
    let tool = match head.aux0 % 6 {
        0 => LiquifyTool::Push,
        1 => LiquifyTool::TwirlCw,
        2 => LiquifyTool::TwirlCcw,
        3 => LiquifyTool::Pinch,
        4 => LiquifyTool::Bloat,
        _ => LiquifyTool::Reconstruct,
    };
    let filter = FILTERS[usize::from(head.aux1) % FILTERS.len()];
    let edge = if (head.aux1 & 4) == 0 {
        "clamp"
    } else {
        "transparent"
    };
    let size: u16 = 8 + u16::from(head.aux2 % 17); // 8..=24 (step >= 307 >= 1.2px at spacing=15)
    let spacing: u16 = 25; // step = size * 64 >= 512 (2px) → 0.5px 微小区間は確実に 0 ダブになる
    let step = liquify_dab_step(size, spacing);
    let hardness: u8 = head.aux3 % 101;
    let strength: u8 = 1 + (head.seed % 100);

    // 水平軸に沿った 4 点（p0 -> p1: 0 ダブ微小区間 128 < step, p1 -> p2: 0 ダブ合計 256 < step, p2 -> p3: 複数ダブ長区間）
    let x0 = i64::from(w / 4) * FIXED_SCALE;
    let y0 = i64::from(h / 2) * FIXED_SCALE;
    let d1: i64 = (step / 4).max(1) as i64;
    let d2: i64 = (step / 4).max(1) as i64;
    let d3: i64 = (step * 2 + step / 3) as i64;
    let p0 = IPoint { x: x0, y: y0 };
    let p1 = IPoint { x: x0 + d1, y: y0 };
    let p2 = IPoint {
        x: x0 + d1 + d2,
        y: y0,
    };
    let p3 = IPoint {
        x: x0 + d1 + d2 + d3,
        y: y0,
    };

    // reconstruct でも変位が存在するように事前 push ストロークを 1 本置く
    let seed_push = LiquifyStroke {
        tool: LiquifyTool::Push,
        size,
        hardness: 50,
        strength: 80,
        spacing: 15,
        points: FixedPointList(vec![
            IPoint { x: x0, y: y0 },
            IPoint {
                x: x0 + i64::from(w / 3).max(4) * FIXED_SCALE,
                y: y0 + FIXED_SCALE * 2,
            },
        ]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
    };

    let full_stroke = LiquifyStroke {
        tool,
        size,
        hardness,
        strength,
        spacing,
        points: FixedPointList(vec![p0, p1, p2, p3]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
    };
    let prev_dab_opt = (tool == LiquifyTool::Push).then_some(p0);
    // チャンク 1: [p0, p1] (先頭 1 ダブ発生、余り d1 < step)
    let chunk1 = LiquifyStroke {
        tool,
        size,
        hardness,
        strength,
        spacing,
        points: FixedPointList(vec![p0, p1]),
        carry_rem: 0,
        skip_first: false,
        prev_dab: None,
    };
    // チャンク 2: [p1, p2] (skipFirst=true, carryRem=d1 → d1+d2 < step のため完全 0 ダブ！prevDab は p0 のまま)
    let chunk2 = LiquifyStroke {
        tool,
        size,
        hardness,
        strength,
        spacing,
        points: FixedPointList(vec![p1, p2]),
        carry_rem: d1 as u64,
        skip_first: true,
        prev_dab: prev_dab_opt,
    };
    // チャンク 3: [p2, p3] (skipFirst=true, carryRem=d1+d2 → 残り全ダブ発火)
    let chunk3 = LiquifyStroke {
        tool,
        size,
        hardness,
        strength,
        spacing,
        points: FixedPointList(vec![p2, p3]),
        carry_rem: (d1 + d2) as u64,
        skip_first: true,
        prev_dab: prev_dab_opt,
    };

    let p_single = json!({
        "strokes": [seed_push, full_stroke],
        "filter": filter,
        "edge": edge,
        "scaleLevel": 0,
    });
    let p_step1 = json!({
        "strokes": [seed_push, chunk1],
        "filter": filter,
        "edge": edge,
        "scaleLevel": 0,
    });
    let p_step2 = json!({
        "strokes": [seed_push, chunk1, chunk2],
        "filter": filter,
        "edge": edge,
        "scaleLevel": 0,
    });
    let p_step3 = json!({
        "strokes": [seed_push, chunk1, chunk2, chunk3],
        "filter": filter,
        "edge": edge,
        "scaleLevel": 0,
    });

    if let Some(reason) = out_of_frozen_range("image.liquify", fmt, FUZZ_MAX_DIM, &p_step3) {
        return Err(EngineError::Internal(format!(
            "liquify チャンク分割検証で凍結範囲外: {reason}"
        )));
    }

    let shapes = BTreeMap::from([(InputId(0), val.shape())]);
    let plan_single = engine
        .compile(&single_op_graph("image.liquify", p_single, true), &shapes)
        .map_err(EngineError::Invalid)?;
    let plan_1 = engine
        .compile(&single_op_graph("image.liquify", p_step1, true), &shapes)
        .map_err(EngineError::Invalid)?;
    let plan_2 = engine
        .compile(&single_op_graph("image.liquify", p_step2, true), &shapes)
        .map_err(EngineError::Invalid)?;
    let plan_3 = engine
        .compile(&single_op_graph("image.liquify", p_step3, true), &shapes)
        .map_err(EngineError::Invalid)?;

    let src = Digest([head.seed; 32]);
    let ins = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val.clone(),
            source: src,
        },
    )]);
    let full = engine.render(&plan_single, &ins, &NoMonitor)?;
    let d_full = full.outputs[0].value.digest()?;

    // 1. 通常キャッシュ（32 MiB）での追記ストリーミング（chunk1 → 0ダブ chunk2 → chunk3）が
    //    編集操作ごとに apply_appended_with_inputs（stats.appended == 1）を通り、1 括描画と 1 ビット一致すること
    let fp_ins = BTreeMap::from([(InputId(0), FingerprintedInput::new(val, src)?)]);
    let opts = RenderOptions {
        digests: true,
        focus: Some(NodeId(1)),
        verify_hits: true,
    };
    let mut big_cache = NodeCache::new(32 << 20);
    let r_c1 = engine.render_cached(&plan_1, &fp_ins, &mut big_cache, &opts, &NoMonitor)?;
    let out_fp_1 = r_c1.outputs[0].fingerprint;
    let r_c2 = engine.render_cached(&plan_2, &fp_ins, &mut big_cache, &opts, &NoMonitor)?;
    let r_c3 = engine.render_cached(&plan_3, &fp_ins, &mut big_cache, &opts, &NoMonitor)?;
    if r_c2.stats.appended != 1 || r_c3.stats.appended != 1 {
        return Err(EngineError::Internal(format!(
            "image.liquify ストリーミング追記で stats.appended != 1 (c2={}, c3={}, tool={tool:?}, fmt={fmt:?})",
            r_c2.stats.appended, r_c3.stats.appended
        )));
    }
    if r_c3.outputs[0].digest != Some(d_full) {
        return Err(EngineError::Internal(format!(
            "image.liquify 0 ダブ微小チャンク分割 E21 が 1 括描画と不一致です (tool={tool:?}, fmt={fmt:?})"
        )));
    }

    // 2. 0 容量および Value のみ保持・OpState 単独脱落を強制する動的容量（val_bytes + 1024）での
    //    render_cached == render フォールバック一致検証
    let val_bytes_1 = {
        let mut chunks = Vec::new();
        r_c1.outputs[0].value.chunks(&mut chunks);
        let unique: BTreeMap<usize, u64> = chunks.into_iter().collect();
        unique.values().fold(0u64, |acc, b| acc.saturating_add(*b))
    };
    let cap_drop_state = val_bytes_1.saturating_add(1024);

    // (a) 0 容量キャッシュ（完全未キャッシュ経路）
    {
        let mut zero_cache = NodeCache::new(0);
        let _ = engine.render_cached(&plan_1, &fp_ins, &mut zero_cache, &opts, &NoMonitor)?;
        let _ = engine.render_cached(&plan_2, &fp_ins, &mut zero_cache, &opts, &NoMonitor)?;
        let r_z3 = engine.render_cached(&plan_3, &fp_ins, &mut zero_cache, &opts, &NoMonitor)?;
        if r_z3.outputs[0].digest != Some(d_full) {
            return Err(EngineError::Internal(
                "image.liquify 0 容量キャッシュのフォールバックが全量 render と不一致です".into(),
            ));
        }
    }

    // (b) Value 保持・OpState（512 KiB/tile）のみ脱落を強制する動的容量（val_bytes_1 + 1024）
    {
        let mut tiny_cache = NodeCache::new(cap_drop_state);
        let _ = engine.render_cached(&plan_1, &fp_ins, &mut tiny_cache, &opts, &NoMonitor)?;
        if tiny_cache.is_empty() || tiny_cache.has_state(&out_fp_1) {
            return Err(EngineError::Internal(format!(
                "image.liquify 動的容量 (cap={cap_drop_state} B, val={val_bytes_1} B) で Value 保持＋OpState 単独脱落になりませんでした (is_empty={}, has_state={})",
                tiny_cache.is_empty(),
                tiny_cache.has_state(&out_fp_1)
            )));
        }
        let r_t2 = engine.render_cached(&plan_2, &fp_ins, &mut tiny_cache, &opts, &NoMonitor)?;
        let r_t3 = engine.render_cached(&plan_3, &fp_ins, &mut tiny_cache, &opts, &NoMonitor)?;
        if r_t2.stats.appended != 0 || r_t3.stats.appended != 0 {
            return Err(EngineError::Internal(format!(
                "image.liquify OpState 脱落後のフォールバックで stats.appended != 0 (t2={}, t3={})",
                r_t2.stats.appended, r_t3.stats.appended
            )));
        }
        if r_t3.outputs[0].digest != Some(d_full) {
            return Err(EngineError::Internal(format!(
                "image.liquify OpState 単独脱落キャッシュ (cap={cap_drop_state} B) が全量 render と不一致です"
            )));
        }
    }

    Ok(M24Outcome::Passed)
}

/// 系統 5：`SelectionTransform` 外殻 `mix` ダイヤモンド ＋ `SpaceMap::Reset` メタデータ破棄契約。
fn run_selection_and_meta_case(head: &M24ArgsHead, body: &[u8]) -> Result<M24Outcome, EngineError> {
    let engine = fuzz_engine()?;
    let fmt = head.pixel_format();
    let (w, h) = head.dims();
    let val = make_image(fmt, w, h, head.pattern, head.seed, true)?;
    let src = Digest([head.seed; 32]);
    let shapes = BTreeMap::from([(InputId(0), val.shape())]);

    if (head.aux0 & 1) == 0 {
        // (A) 4 操作の SpaceMap::Reset とメタデータ破棄／無効化時保持の確認
        let enabled = (head.flags & 1) == 0;
        let (op, params) = match (head.aux0 >> 1) % 4 {
            0 => (
                "image.transform",
                json!({
                    "corners": [[-0.04, 0.03], [1.03, -0.02], [0.98, 1.04], [0.02, 0.97]],
                    "canvas": "keep",
                    "outside": "transparent",
                    "filter": FILTERS[usize::from(head.aux1) % FILTERS.len()],
                }),
            ),
            1 => (
                "image.perspective",
                json!({
                    "mode": "sliders",
                    "vertical": 15.0,
                    "horizontal": -10.0,
                    "aspect": 0.0,
                    "quad": UNIT_QUAD,
                    "canvas": "crop",
                    "filter": FILTERS[usize::from(head.aux1) % FILTERS.len()],
                }),
            ),
            2 => (
                "image.warp",
                json!({
                    "cols": 2,
                    "rows": 2,
                    "points": warp_preset_grid(WarpPreset::Arch, 2, 2, 0.4),
                    "canvas": "keep",
                    "outside": "transparent",
                    "filter": FILTERS[usize::from(head.aux1) % FILTERS.len()],
                }),
            ),
            _ => {
                let s = LiquifyStroke {
                    tool: LiquifyTool::Push,
                    size: 12,
                    hardness: 50,
                    strength: 75,
                    spacing: 15,
                    points: FixedPointList(vec![
                        IPoint {
                            x: FIXED_SCALE,
                            y: FIXED_SCALE,
                        },
                        IPoint {
                            x: i64::from(w.max(2) - 1) * FIXED_SCALE,
                            y: i64::from(h.max(2) - 1) * FIXED_SCALE,
                        },
                    ]),
                    carry_rem: 0,
                    skip_first: false,
                    prev_dab: None,
                };
                (
                    "image.liquify",
                    json!({
                        "strokes": [s],
                        "filter": FILTERS[usize::from(head.aux1) % FILTERS.len()],
                        "edge": "clamp",
                    }),
                )
            }
        };
        let g = single_op_graph(op, params, enabled);
        let plan = match engine.compile(&g, &shapes) {
            Ok(p) => p,
            Err(_) => return Ok(M24Outcome::Refused),
        };
        if plan.has_space_reset(OutputId(0)) != enabled {
            return Err(EngineError::Internal(format!(
                "{op}: has_space_reset={} != enabled={enabled}",
                plan.has_space_reset(OutputId(0))
            )));
        }
        let ins = BTreeMap::from([(
            InputId(0),
            InputValue {
                value: val,
                source: src,
            },
        )]);
        let rendered = engine.render(&plan, &ins, &NoMonitor)?;
        if let Value::Image(im) = &rendered.outputs[0].value {
            if enabled {
                if im.meta.grid.is_some() || im.meta.pivot.is_some() || !im.meta.slices.is_empty() {
                    return Err(EngineError::Internal(format!(
                        "{op}: SpaceMap::Reset 有効時に grid/pivot/slices が残っています"
                    )));
                }
            } else if im.meta.grid.is_none() || im.meta.pivot.is_none() || im.meta.slices.is_empty()
            {
                return Err(EngineError::Internal(format!(
                    "{op}: 無効化ノードなのに grid/pivot/slices が失われました"
                )));
            }
        }
        return Ok(M24Outcome::Passed);
    }

    // (B) SelectionTransform 外殻 mix ダイヤモンド（mask.color_range → refine(invert) → erase×2 → transform → over → mix）
    let mut g = Graph::new_single();
    let mut add = |op: &str, v: u16, params: J, inputs: Vec<PortRef>, meta: Option<NodeMeta>| {
        let id = NodeId(g.next_id);
        g.next_id += 1;
        g.nodes.push(Node {
            id,
            op: op.into(),
            v,
            params,
            inputs,
            seed: 0,
            enabled: true,
            meta,
        });
        id
    };
    let corners = if matches!(body.first(), Some(b'[' | b'{')) {
        match serde_json::from_slice::<J>(body) {
            Ok(v) => v,
            Err(_) => return Ok(M24Outcome::Refused),
        }
    } else if (head.aux3 & 1) != 0 {
        // 凹四角形で拒否側も踏む
        json!([[0.0, 0.0], [1.0, 0.0], [0.2, 0.2], [0.0, 1.0]])
    } else {
        json!([[0.03, 0.02], [0.97, 0.04], [0.95, 0.98], [0.02, 0.96]])
    };
    let in0 = PortRef::Input { id: InputId(0) };
    let m_id = add(
        "mask.color_range",
        1,
        json!({ "color": [128, 128, 128], "tolerance": 64, "softness": 8, "format": "gray8" }),
        vec![in0],
        None,
    );
    let m_inv = add(
        "mask.refine",
        1,
        json!({ "morph": 0, "feather": 0.0, "invert": true }),
        vec![PortRef::Node { id: m_id }],
        None,
    );
    let e_id = add(
        "mask.erase",
        1,
        json!({ "opacity": 1.0 }),
        vec![in0, PortRef::Node { id: m_id }],
        None,
    );
    let c_id = add(
        "mask.erase",
        1,
        json!({ "opacity": 1.0 }),
        vec![in0, PortRef::Node { id: m_inv }],
        None,
    );
    let t_id = add(
        "image.transform",
        1,
        json!({
            "corners": corners,
            "canvas": "keep",
            "outside": "transparent",
            "filter": FILTERS[usize::from(head.aux1) % FILTERS.len()],
        }),
        vec![PortRef::Node { id: c_id }],
        None,
    );
    let f_id = add(
        "layer.blend",
        2,
        json!({ "mode": "normal", "composite": "over", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
        vec![PortRef::Node { id: e_id }, PortRef::Node { id: t_id }],
        None,
    );
    let out_id = add(
        "layer.blend",
        2,
        json!({ "mode": "normal", "composite": "mix", "opacity": 1.0, "offset": { "x": 0, "y": 0 } }),
        vec![in0, PortRef::Node { id: f_id }],
        Some(NodeMeta {
            name: None,
            locked: false,
            role: Some(LayerRole::SelectionTransform),
        }),
    );
    g.outputs[0].from = PortRef::Node { id: out_id };

    let plan = match engine.compile(&g, &shapes) {
        Ok(p) => p,
        Err(_) => return Ok(M24Outcome::Refused),
    };
    let ins = BTreeMap::from([(
        InputId(0),
        InputValue {
            value: val.clone(),
            source: src,
        },
    )]);
    let r = engine.render(&plan, &ins, &NoMonitor)?;
    let d = r.outputs[0].value.digest()?;
    let fp_ins = BTreeMap::from([(InputId(0), FingerprintedInput::new(val, src)?)]);
    let mut cache = NodeCache::new(32 << 20);
    let rc = engine.render_cached(
        &plan,
        &fp_ins,
        &mut cache,
        &RenderOptions {
            digests: true,
            focus: Some(out_id),
            verify_hits: true,
        },
        &NoMonitor,
    )?;
    if rc.outputs[0].digest != Some(d) {
        return Err(EngineError::Internal(
            "SelectionTransform ダイヤモンドの render_cached が render と一致しません".into(),
        ));
    }
    if let Value::Image(full_im) = &r.outputs[0].value {
        let ow = full_im.px.width();
        let oh = full_im.px.height();
        let rx = if ow > 256 && (head.region & 1) == 0 {
            248u32.min(ow.saturating_sub(1))
        } else {
            u32::from(head.region) % ow.max(1)
        };
        let ry = if oh > 256 && (head.region & 2) == 0 {
            248u32.min(oh.saturating_sub(1))
        } else {
            u32::from(head.region / 3) % oh.max(1)
        };
        let rw = (ow - rx).min(1 + u32::from(head.region % 24));
        let rh = (oh - ry).min(1 + u32::from((head.region / 5) % 24));
        let rect = IRect::new(i64::from(rx), i64::from(ry), rw, rh);
        let mut area_cache = NodeCache::new(32 << 20);
        let ra = engine.render_area(
            &plan,
            &fp_ins,
            &mut area_cache,
            &AreaRequest {
                output: OutputId(0),
                area: Area::rect(0, rect),
            },
            None,
            &NoMonitor,
        )?;
        if ra.stats.fallbacks != 0 {
            return Err(EngineError::Internal(format!(
                "SelectionTransform ダイヤモンドの render_area で fallbacks={} が発生しました",
                ra.stats.fallbacks
            )));
        }
        let bpp = full_im.px.format().bytes_per_pixel();
        let mut b1 = vec![0u8; rw as usize * rh as usize * bpp];
        let mut b2 = vec![0u8; rw as usize * rh as usize * bpp];
        full_im.px.read_rect(rect, &mut b1)?;
        ra.value.read_rect(0, rect, &mut b2)?;
        if b1 != b2 {
            return Err(EngineError::Internal(format!(
                "SelectionTransform ダイヤモンドの render_area({rect:?}) が render と一致しません"
            )));
        }
    }
    for lv in [1u8, 2u8] {
        let lp = match engine.plan_level(&plan, lv) {
            Ok(lp) => lp,
            Err(e) if is_refusable_error(&e) => continue,
            Err(e) => return Err(e),
        };
        let mut lc = NodeCache::new(32 << 20);
        let res = engine.render_cached(
            &lp.plan,
            &fp_ins,
            &mut lc,
            &RenderOptions {
                digests: false,
                focus: Some(out_id),
                verify_hits: false,
            },
            &NoMonitor,
        );
        match res {
            Ok(_) => {}
            Err(e) if is_refusable_error(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(M24Outcome::Passed)
}

/// 1 入力の検査本体（種検証テスト・[`fuzz_m24_args`] の両方から呼ぶ）。
pub fn m24_args_case(data: &[u8]) -> Result<M24Outcome, EngineError> {
    let head = M24ArgsHead::read(data);
    let body = data.get(M24_ARGS_HEADER..).unwrap_or(&[]);
    match head.case() {
        M24Case::Transform => run_transform_case(&head, body),
        M24Case::Perspective => run_perspective_case(&head, body),
        M24Case::Warp => run_warp_case(&head, body),
        M24Case::Liquify => run_liquify_case(&head, body),
        M24Case::SelectionAndMeta => run_selection_and_meta_case(&head, body),
    }
}

/// ファズの入口（`fuzz/fuzz_targets/m24_args.rs` および `tests/fuzz_smoke.rs`）。
pub fn fuzz_m24_args(data: &[u8]) -> Result<(), String> {
    let r = super::catch_own_panic(|| m24_args_case(data));
    match r {
        Err(at) => Err(format!("m24_args: 自前のコードの panic（{at}）")),
        Ok(Err(EngineError::Internal(m))) => Err(format!("m24_args: {m}")),
        Ok(Err(e)) => Err(format!("m24_args: 想定外エラー {e}")),
        Ok(Ok(_)) => Ok(()),
    }
}

/// 初期種集合（全 5 系統それぞれで `Passed` / `Refused`・全 9 形式・`260×260` 複数タイル・0 ダブチャンク・
/// `OpState` 退避フォールバック・生 JSON を網羅する）。
pub fn m24_args_seeds() -> Result<Vec<Vec<u8>>, EngineError> {
    let mut seeds = Vec::new();
    let pack = |head: M24ArgsHead, body: &[u8]| -> Vec<u8> {
        let mut out = head.bytes().to_vec();
        out.extend_from_slice(body);
        out
    };

    // 1. image.transform：全 9 形式＋expand/keep＋mask 専用＋260×260 複数タイル＋凹／範囲外拒否＋生 JSON
    for fmt in 0..9u8 {
        seeds.push(pack(
            M24ArgsHead {
                case: M24Case::Transform.code(),
                fmt,
                w: 15,
                h: 11,
                pattern: fmt % 4,
                seed: 10 + fmt,
                region: fmt,
                flags: 0,
                aux0: 1 + (fmt % 3),
                aux1: (fmt & 1) | ((fmt % 2) << 1),
                aux2: 0,
                aux3: 0,
            },
            &[140, 120, 130, 110, 125, 135, 120, 128],
        ));
    }
    // transform outside=mask (Gray8 受理 + Rgba8 拒否)
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Transform.code(),
            fmt: 4, // Gray8
            w: 12,
            h: 12,
            aux0: 1,
            aux1: 4, // keep=0, outside=mask (2<<1)
            ..M24ArgsHead::default()
        },
        &[132, 124],
    ));
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Transform.code(),
            fmt: 1, // Rgba8 → outside=mask 拒否
            w: 12,
            h: 12,
            aux0: 1,
            aux1: 4,
            ..M24ArgsHead::default()
        },
        &[132, 124],
    ));
    // transform 260×260 複数タイル境界
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Transform.code(),
            fmt: 1,
            flags: 0x04,
            aux0: 1,
            aux1: 0,
            ..M24ArgsHead::default()
        },
        &[140, 120],
    ));
    // transform 凹・自己交差・previewBounds 不正拒否・生 JSON
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Transform.code(),
            fmt: 1,
            w: 10,
            h: 10,
            aux0: 4,
            ..M24ArgsHead::default()
        },
        &[],
    ));
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Transform.code(),
            fmt: 1,
            w: 10,
            h: 10,
            ..M24ArgsHead::default()
        },
        br#"{"corners":[[-0.05,0.02],[1.04,-0.01],[0.98,1.03],[0.01,0.97]],"canvas":"expand","outside":"transparent","filter":"lanczos3"}"#,
    ));

    // 2. image.perspective：sliders (crop/keep/expand) + quad (in/out of bounds) + 260×260 + 拒否 + 生 JSON
    for k in 0..4u8 {
        seeds.push(pack(
            M24ArgsHead {
                case: M24Case::Perspective.code(),
                fmt: k,
                w: 16,
                h: 12,
                pattern: k,
                seed: 20 + k,
                aux0: (k & 1) | (1 << 1) | ((1 + (k % 2)) << 4),
                aux1: k % 3,
                aux2: 0,
                ..M24ArgsHead::default()
            },
            &[150, 105, 138, 8, 12],
        ));
    }
    // perspective 260×260 複数タイル
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Perspective.code(),
            fmt: 0,
            flags: 0x04,
            aux0: 1 << 1, // sliders
            aux1: 0,      // crop
            ..M24ArgsHead::default()
        },
        &[160, 110, 128],
    ));
    // perspective 拒否（vertical=125 / size.w=0）
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Perspective.code(),
            fmt: 1,
            w: 10,
            h: 10,
            aux0: 4 << 1,
            ..M24ArgsHead::default()
        },
        &[],
    ));
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Perspective.code(),
            fmt: 1,
            w: 10,
            h: 10,
            ..M24ArgsHead::default()
        },
        br#"{"mode":"quad","quad":[[0.05,0.05],[0.95,0.08],[0.92,0.96],[0.04,0.92]],"filter":"bilinear"}"#,
    ));

    // 3. image.warp：プリセット 4 種＋折り返し＋8×8＋260×260 複数タイル＋mask 専用＋拒否＋生 JSON
    for k in 0..6u8 {
        seeds.push(pack(
            M24ArgsHead {
                case: M24Case::Warp.code(),
                fmt: k,
                w: 16,
                h: 14,
                pattern: k % 4,
                seed: 30 + k,
                aux0: (3) | (3 << 4),
                aux1: k & 1,
                aux2: k,
                aux3: (k % 2) << 5,
                ..M24ArgsHead::default()
            },
            &[180, 4, 150, 110],
        ));
    }
    // warp 8×8 最大格子 + 260×260 複数タイル
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Warp.code(),
            fmt: 1,
            flags: 0x04,
            aux0: 8 | (8 << 4),
            aux1: 0,
            aux2: 1, // Arch
            ..M24ArgsHead::default()
        },
        &[170],
    ));
    // warp 拒否（cols=0・点数不一致・previewLevel=4）
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Warp.code(),
            fmt: 1,
            w: 10,
            h: 10,
            aux0: 0,
            ..M24ArgsHead::default()
        },
        &[],
    ));
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Warp.code(),
            fmt: 1,
            w: 10,
            h: 10,
            aux0: 3 | (3 << 4),
            aux2: 6, // 点数不一致
            ..M24ArgsHead::default()
        },
        &[],
    ));
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Warp.code(),
            fmt: 1,
            w: 10,
            h: 10,
            ..M24ArgsHead::default()
        },
        br#"{"cols":1,"rows":1,"points":[[0.0,0.0],[1.0,0.0],[1.0,1.0],[0.0,1.0]],"canvas":"keep","filter":"nearest"}"#,
    ));

    // 4. image.liquify：6 ツール＋0 ダブ微小チャンク分割 E21＆小容量キャッシュ退避＋260×260＋拒否＋生 JSON
    for tool in 0..6u8 {
        seeds.push(pack(
            M24ArgsHead {
                case: M24Case::Liquify.code(),
                fmt: tool,
                w: 18,
                h: 16,
                pattern: tool % 4,
                seed: 40 + tool,
                flags: 0x08, // 0 ダブ微小チャンク E21 & 0/1KiB キャッシュ OpState 退避フォールバック
                aux0: tool,
                aux1: (tool % 3) | ((tool & 1) << 2),
                aux2: 4,
                aux3: 50,
                ..M24ArgsHead::default()
            },
            &[],
        ));
    }
    // liquify 260×260 複数タイル（通常＋チャンク分割）
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Liquify.code(),
            fmt: 1,
            flags: 0x04 | 0x08,
            aux0: 0, // Push
            aux1: 2, // lanczos3
            aux2: 8,
            aux3: 60,
            ..M24ArgsHead::default()
        },
        &[],
    ));
    // liquify 拒否（size=0, skipFirst+push without prevDab, scaleLevel=4）
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Liquify.code(),
            fmt: 1,
            w: 12,
            h: 12,
            aux0: 0,
            aux2: 1, // skipFirst=true だが prevDab なし → 拒否
            ..M24ArgsHead::default()
        },
        &[2, 1, 2, 1, 2, 4, 4, 8, 8],
    ));
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::Liquify.code(),
            fmt: 1,
            w: 12,
            h: 12,
            ..M24ArgsHead::default()
        },
        br#"{"strokes":[],"filter":"lanczos3","edge":"clamp","scaleLevel":0}"#,
    ));

    // 5. SelectionTransform ダイヤモンド ＋ SpaceMap::Reset メタデータ破棄（有効・無効・拒否）
    for op_idx in 0..4u8 {
        seeds.push(pack(
            M24ArgsHead {
                case: M24Case::SelectionAndMeta.code(),
                fmt: op_idx,
                w: 16,
                h: 14,
                seed: 50 + op_idx,
                flags: 0, // enabled = true → SpaceMap::Reset でメタ破棄
                aux0: op_idx << 1,
                aux1: op_idx % 3,
                ..M24ArgsHead::default()
            },
            &[],
        ));
        seeds.push(pack(
            M24ArgsHead {
                case: M24Case::SelectionAndMeta.code(),
                fmt: op_idx,
                w: 16,
                h: 14,
                seed: 60 + op_idx,
                flags: 1, // enabled = false → メタ保持
                aux0: op_idx << 1,
                aux1: op_idx % 3,
                ..M24ArgsHead::default()
            },
            &[],
        ));
    }
    // SelectionTransform 外殻 mix ダイヤモンド（通常・260×260 複数タイル境界・生配列 JSON・凹四角形拒否）
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::SelectionAndMeta.code(),
            fmt: 1,
            w: 16,
            h: 16,
            seed: 70,
            aux0: 1,
            aux1: 2,
            aux3: 0,
            ..M24ArgsHead::default()
        },
        &[],
    ));
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::SelectionAndMeta.code(),
            fmt: 1,
            seed: 72,
            region: 0,
            flags: 0x04, // 260×260 複数タイル境界（248..260 矩形のホール検証）
            aux0: 1,
            aux1: 2,
            aux3: 0,
            ..M24ArgsHead::default()
        },
        &[],
    ));
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::SelectionAndMeta.code(),
            fmt: 1,
            w: 16,
            h: 16,
            seed: 73,
            aux0: 1,
            aux1: 1,
            ..M24ArgsHead::default()
        },
        br#"[[0.02,0.01],[0.98,0.03],[0.96,0.97],[0.01,0.95]]"#,
    ));
    seeds.push(pack(
        M24ArgsHead {
            case: M24Case::SelectionAndMeta.code(),
            fmt: 1,
            w: 16,
            h: 16,
            seed: 71,
            aux0: 1,
            aux1: 2,
            aux3: 1, // 凹四角形で拒否
            ..M24ArgsHead::default()
        },
        &[],
    ));

    Ok(seeds)
}
