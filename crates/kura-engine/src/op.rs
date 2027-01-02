//! 操作の trait と登録表（docs/editing.md §7）。
//!
//! 操作を 1 つ足すときは `ops/<分類>/<名前>.rs` を作って `Op` を実装し、`ops/mod.rs` の `register_ops!` に 1 行足す。
//! メタデータは自分で写像せず、`infer` で `SpaceMap`・`TimeMap` を申告する（エンジンが写像する）。

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::marker::PhantomData;
use std::sync::Arc;

use rand_chacha::ChaCha8Rng;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::analysis::{Analysis, AnalyzeCx, AnyOutput, Need, Solved};
use crate::audio::AudioKernel;
use crate::determinism;
use crate::digest::{Digest, Hasher};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::limits::Limits;
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::Value;

/// 引数の種類（エディタの汎用の引数パネルはここから組む）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum ParamKind {
    Int {
        min: i64,
        max: i64,
        step: i64,
    },
    Float {
        min: f64,
        max: f64,
        step: f64,
    },
    Bool,
    Enum {
        values: &'static [&'static str],
    },
    Rect,
    Point,
    Size,
    Ratio,
    Color {
        alpha: bool,
    },
    TimePos,
    Strokes,
    /// 長さ（画素・入力に対する比・縦横比を保つ自動）。
    Length,
    /// スプライトの格子（セルの大きさ・左上・間隔）。
    Grid,
    /// パレットの色の置き換え（番号と色の組）。
    PaletteEntries,
    /// 音声の区間（フレーム。`{start, end}`、end は含まない。null で消す）。
    FrameRange,
    /// 余白 1 辺（`{"px": n}`（負で削る。±2^31）か `{"scale": {"num", "den"}}`（その軸の長さに対する比）。M14 段 1）。
    Margin,
    /// キャンバスの 1 辺の長さ（`{"px": n}`・`{"scale": …}`・`"keep"`・`{"multipleOf": n}`・`"pow2"`・`"longest"`。M14 段 1）。
    CanvasLength,
    /// イコライザのバンドの列（`[{ type, freq, gainDb, q, slope, channel, enabled, dynamic? }]`。M17 段 2。`ops::audio::eq`）。
    /// `dynamic` はバンドの動き（ダイナミック EQ）を許すか（`audio.eq` v2 だけ。M18 段 4）。
    EqBands {
        dynamic: bool,
    },
    /// コンプレッサーの比（`min`〜`max` の数か、∞ を表す文字列 `"inf"`。M18 段 2。`ops::audio::compress`）。
    CompressionRatio {
        min: f64,
        max: f64,
        step: f64,
    },
    /// チャンネル 1 つのレベル（`{inBlack, inWhite, gamma, outBlack, outWhite}`。値は 0〜1、gamma は 0.1〜10、
    /// `inWhite − inBlack ≥ 0.5/255`。M19 段 1。`ops::adjust::levels`）。
    Levels,
    /// カーブの点の列（`[[x, y], …]`。2〜16 点、x は狭義の増加、どれも 0〜1。M19 段 1。`ops::adjust::curves`）。
    Curve,
    /// チャンネルミキサーの出力の行 1 つ（`{r, g, b, constant}`。% で、r・g・b は −200〜200、constant は −100〜100。4 つとも
    /// 欠かせない。M19 段 2。`ops::adjust::channel_mixer`）。
    MixerRow,
    /// 固定小数点（単位 `1/256 px`）の矩形（`{x, y, w, h}`。座標は `±2^31·256`、大きさは `0..=2^31·256`。M21 段 1。`mask.shape`）。
    FixedRect,
    /// 固定小数点（単位 `1/256 px`）の閉じたサブパス列（`FixedPointList` 文字列の配列。最大 1,024 サブパス・総頂点 262,144。M21 段 1。`mask.shape`）。
    FixedPath,
    /// マスクブラシの追記動作の列（`[{mode, value, brush, points}, …]`。追記で増える。M21 段 1。`mask.paint`）。
    MaskStrokes,
    /// 正規化 4 隅座標（`[[x, y]; 4]`、`TL, TR, BR, BL`。M24 段 1。`image.transform`・`image.perspective`）。
    Quad,
    /// 制御格子ワープの正規化点列（`[[x, y]; (cols+1)*(rows+1)]`、行優先。M24 段 2。`image.warp`）。
    WarpGrid,
    /// ゆがみストロークの追記列（`[{tool, size, hardness, strength, spacing, points, ...}, …]`。M24 段 3。`image.liquify`）。
    LiquifyStrokes,
    /// 複数行テキスト文字列（UTF-8 バイト上限 `max_bytes`。M25 段 1。`text.render`）。
    Text {
        max_bytes: u32,
    },
    /// 整数配列（各要素 `min..=max`、最大長 `max_len`。M25 段 1。`text.render` の `fallbackFaceIndices`）。
    IntList {
        min: i64,
        max: i64,
        max_len: u32,
    },
    /// 可変フォント軸の列（`[{tag, value}, …]`、最大 16 軸。M25 段 1。`text.render`）。
    FontVariations,
    /// ベクター塗り設定（`none` / `solid` / `linearGradient` / `radialGradient`。M25 段 1〜2。`text.render`・`shape.render`）。
    VectorFill,
    /// 文字の縁取り設定（`{color, width, join}` または `null`。M25 段 1。`text.render`）。
    TextStroke,
    /// 図形・3 次ベジェパス仕様（`rect` / `roundedRect` / `ellipse` / `polygon` / `star` / `line` / `arrow` / `path`。M25 段 2。`shape.render`）。
    ShapeSpec,
    /// ベクター線の設定（`{color, width, align, cap, join, miterLimit, dash, dashOffset}` または `null`。M25 段 2。`shape.render`）。
    VectorStroke,
    /// レイヤー効果の個別設定（境界線・ドロップシャドウ・外側光彩・内側光彩、または `null`。M25 段 3。`layer.effects`）。
    LayerEffectSpec,
    /// プレビュー縮小レベルパディング整合用の 4 辺配列（`[left, top, right, bottom]` または `null`。M25 段 3。`layer.effects`）。
    PreviewPad,
    /// スペクトログラム帯域編集の領域列（`[{startFrame, endFrame, lowHz, highHz, gainDb, featherMs, featherOct, channel}]`。最大 64 個。M34a。`ops::audio::band_edit`）。
    BandRegions,
}

/// 引数の単位。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Unit {
    None,
    Px,
    Percent,
    Degrees,
    Db,
    /// トゥルーピークの dB（dBTP。リミッターの上限。M18 段 3）。
    DbTp,
    Lufs,
    Ms,
    Samples,
    Hz,
    Times,
    /// 露出の段（EV。2 倍が 1。M19 段 1）。
    Ev,
}

/// 引数を表示する条件（docs/editing.md §7.2 の「表示の条件」）：同じ操作の列挙の引数 `key` の値が `values` のどれかのとき
/// だけ、この引数を出す（例：`image.convert` の `colors`・`dither` は `format` が `indexed8` のときだけ）。値の検証・既定値には
/// 効かない（出さない引数も文書に書いたまま読み、既定値を持つ）。条件の引数は同じ記述の `Enum` で、値はその列挙の中
/// （適合テストで確認する）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Visible {
    pub key: &'static str,
    pub values: &'static [&'static str],
}

/// 引数の値が元（見本）によるか（M14 段 1。レシピを作る画面がフラグを付ける。結果には効かないので、修正しても操作のバージョンは上げない）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    /// 元によらない（色・フィルタ・dB・列の数など）。
    Free,
    /// 比で書ける（`Length`・`Margin`・`CanvasLength`）。px で書けば絶対の値（意図して決めた大きさのこともある）。
    Ratio,
    /// 元の座標・長さで書いた値（矩形・点・区間・サンプルの数・描いたもの・パレットの番号・格子）。ほかのアイテムでは合わないことがある。
    Source,
}

/// 引数をアイテムの値に結び付けられる出どころの種類（M14 段 1。レシピの結び付け）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BindKind {
    /// 素材の設定の格子（`ParamKind::Grid` の引数）。
    Grid,
    /// 素材の設定のピボット（`ParamKind::Point` の引数）。
    Pivot,
    /// 素材の設定の試聴のループ（`ParamKind::FrameRange` の引数）。
    Loop,
    /// 素材の設定のコマの時間（単位 ms の `ParamKind::Int` の引数）。
    FrameMs,
    /// 秒（ノードの入力のレートでフレームに変換する。単位 samples の `ParamKind::Int` か `ParamKind::FrameRange` の片方）。
    Time,
}

/// 引数 1 つの記述。`key` は serde のフィールド名と一致させる（適合テストで確認する）。文言は ja.ts で `key` から引く。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamSpec {
    pub key: &'static str,
    pub kind: ParamKind,
    pub unit: Unit,
    #[cfg_attr(feature = "specta", specta(type = crate::specta_types::JsonValue))]
    pub default: serde_json::Value,
    /// 詳細な設定（ふだんは畳んでおく）。
    pub advanced: bool,
    /// 画面（汎用の引数パネル・ノード要約）に出さない内部引数（M19 段 4：`image.rotate` の `size`）。
    /// 値の検証・既定値・文書の保存には効かない。
    pub hidden: bool,
    /// 表示の条件（None はいつも出す）。
    pub visible: Option<Visible>,
    /// 値が元（見本）によるか（[`Origin`]。[`spec`] の既定は `Free`）。
    pub origin: Origin,
    /// 結び付けられる出どころの種類（[`BindKind`]。既定は空＝結び付けられない）。
    pub binds: &'static [BindKind],
}

impl ParamSpec {
    /// 詳細な設定にする（`advanced = true`）。
    pub fn advanced(mut self) -> Self {
        self.advanced = true;
        self
    }

    /// 画面に出さない引数にする（`hidden = true`。M19 段 4）。
    pub fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    /// 列挙の引数 `key` の値が `values` のどれかのときだけ出す（[`Visible`]）。
    pub fn when(mut self, key: &'static str, values: &'static [&'static str]) -> Self {
        self.visible = Some(Visible { key, values });
        self
    }

    /// 比で書ける引数にする（[`Origin::Ratio`]）。
    pub fn ratio(mut self) -> Self {
        self.origin = Origin::Ratio;
        self
    }

    /// 元の座標・長さで書いた引数にする（[`Origin::Source`]）。
    pub fn source(mut self) -> Self {
        self.origin = Origin::Source;
        self
    }

    /// 結び付けられる出どころの種類を置く（[`BindKind`]。前に置いたものは置き換える）。
    pub fn binds(mut self, kinds: &'static [BindKind]) -> Self {
        self.binds = kinds;
        self
    }
}

/// 引数の記述の一覧。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ParamSchema {
    pub params: Vec<ParamSpec>,
}

impl ParamSchema {
    /// 名前 `key` の引数の記述（ないなら None）。
    pub fn param(&self, key: &str) -> Option<&ParamSpec> {
        self.params.iter().find(|p| p.key == key)
    }

    /// 追記だけの配列の引数（[`ParamKind::Strokes`]・[`ParamKind::MaskStrokes`]・[`ParamKind::LiquifyStrokes`]）の名前
    /// （段 10・M21 段 1・M24 段 3。セッションと実行器が、追記分だけを読み・指紋を求め直し・差分で適用する）。
    /// ない、または 2 つ以上あれば `None`（差分の API を使わない）。
    pub fn append_field(&self) -> Option<&'static str> {
        let mut found = self.params.iter().filter(|p| {
            matches!(
                p.kind,
                ParamKind::Strokes | ParamKind::MaskStrokes | ParamKind::LiquifyStrokes
            )
        });
        let first = found.next()?;
        found.next().is_none().then_some(first.key)
    }

    /// 既定値の引数（JSON のオブジェクト）。
    pub fn defaults(&self) -> serde_json::Value {
        let map: serde_json::Map<String, serde_json::Value> = self
            .params
            .iter()
            .map(|p| (p.key.to_string(), p.default.clone()))
            .collect();
        serde_json::Value::Object(map)
    }

    /// 範囲の外・列挙にない値を調べる。
    pub fn check_ranges(&self, raw: &serde_json::Value) -> Issues {
        let mut issues = Issues::none();
        for spec in &self.params {
            let Some(v) = raw.get(spec.key) else { continue };
            if matches!(spec.kind, ParamKind::BandRegions) {
                issues.extend(crate::ops::audio::band_edit::check_regions_json(
                    spec.key, v,
                ));
                continue;
            }
            let bad = match &spec.kind {
                ParamKind::Int { min, max, step } => v.as_i64().is_some_and(|n| {
                    n < *min || n > *max || (*step > 1 && (n - *min) % *step != 0)
                }),
                ParamKind::Float { min, max, .. } => v
                    .as_f64()
                    .is_some_and(|n| !n.is_finite() || n < *min || n > *max),
                ParamKind::Enum { values } => v.as_str().is_some_and(|s| !values.contains(&s)),
                // 区間は 0 ≤ start < end ≤ 2^40（後の計算であふれないよう読み込みで拒否する）
                ParamKind::FrameRange => {
                    !v.is_null() && {
                        let get = |k: &str| v.get(k).and_then(serde_json::Value::as_u64);
                        match (get("start"), get("end")) {
                            (Some(s), Some(e)) => {
                                s >= e || e > crate::ops::util::MAX_FRAME_PARAM as u64
                            }
                            _ => false,
                        }
                    }
                }
                // 座標は ±2^31 まで（それより大きい値は、後の計算であふれないよう読み込みで拒否する）
                ParamKind::Rect | ParamKind::Point => {
                    ["x", "y"].iter().any(|k| {
                        v.get(k)
                            .and_then(serde_json::Value::as_i64)
                            .is_some_and(|n| !crate::geom::coord_ok(n))
                    }) || ["w", "h"].iter().any(|k| {
                        v.get(k)
                            .and_then(serde_json::Value::as_u64)
                            .is_some_and(|n| n > crate::geom::COORD_LIMIT as u64)
                    })
                }
                // 大きさの w・h は 2^31 まで（null は素通し。0 や max_dim 超えは推論で拒否する）
                ParamKind::Size => {
                    !v.is_null()
                        && ["w", "h"].iter().any(|k| {
                            v.get(k)
                                .and_then(serde_json::Value::as_u64)
                                .is_some_and(|n| n > crate::geom::COORD_LIMIT as u64)
                        })
                }
                // 余白の px は ±2^31 まで（i64 に収まらない正の整数も外。比の項の範囲は操作の検証で見る）
                ParamKind::Margin => v.get("px").is_some_and(|px| match px.as_i64() {
                    Some(n) => !crate::geom::coord_ok(n),
                    None => px.is_u64(),
                }),
                // バンドの数・周波数・利得・Q・傾き・段の数（M17 段 2）
                ParamKind::EqBands { dynamic } => {
                    crate::ops::audio::eq::bands_out_of_range(v, *dynamic)
                }
                // 比は範囲の中の有限の数か "inf"（M18 段 2）
                ParamKind::CompressionRatio { min, max, .. } => match v.as_str() {
                    Some(s) => s != "inf",
                    None => v
                        .as_f64()
                        .is_some_and(|n| !n.is_finite() || n < *min || n > *max),
                },
                // レベル・カーブ（M19 段 1）：読める形のときだけ範囲を見る（型の違いは serde の読みに任せる）
                ParamKind::Levels => crate::ops::adjust::levels::out_of_range(v),
                ParamKind::Curve => crate::ops::adjust::curves::out_of_range(v),
                // チャンネルミキサーの行（M19 段 2）：読める形のときだけ範囲を見る
                ParamKind::MixerRow => crate::ops::adjust::channel_mixer::out_of_range(v),
                // 固定小数点矩形（M21 段 1）：座標は ±2^31·256、大きさは 0..=2^31·256
                ParamKind::FixedRect => {
                    ["x", "y"].iter().any(|k| {
                        v.get(k).is_some_and(|n| match n.as_i64() {
                            Some(val) => !crate::geom::fixed_coord_ok(val),
                            None => n.is_u64(),
                        })
                    }) || ["w", "h"].iter().any(|k| {
                        v.get(k)
                            .and_then(serde_json::Value::as_u64)
                            .is_some_and(|n| !crate::geom::fixed_len_ok(n))
                    })
                }
                // 固定小数点パス（M21 段 1）：サブパス数上限 1,024
                ParamKind::FixedPath => v
                    .as_array()
                    .is_some_and(|a| a.len() > crate::paint::MAX_PATH_SUBPATHS),
                // 正規化 4 隅座標（M24 段 1）：読める形のときだけ [-4.0, 5.0] の大枠を見る（凸性・操作別狭域は推論で見る）
                ParamKind::Quad => crate::imaging::warp::quad_out_of_range(v),
                // 制御格子ワープの点列（M24 段 2）：読める配列形のときだけ長さ 4..=81・値 [-4.0, 5.0] を見る
                ParamKind::WarpGrid => crate::ops::image::warp::warp_grid_out_of_range(v),
                // 文字テキスト（M25 段 1）：UTF-8 バイト数・スカラー数上限
                ParamKind::Text { max_bytes } => v.as_str().is_some_and(|s| {
                    s.len() > *max_bytes as usize
                        || s.chars().count() > crate::ops::text::render::MAX_TEXT_SCALARS
                }),
                // 整数配列（M25 段 1）：配列長・要素範囲
                ParamKind::IntList { min, max, max_len } => v.as_array().is_some_and(|a| {
                    a.len() > *max_len as usize
                        || a.iter().any(|x| match x.as_i64() {
                            Some(n) => n < *min || n > *max,
                            None => x.is_u64(),
                        })
                }),
                // 可変フォント軸・ベクター塗り・文字縁取り・図形仕様・ベクター線（M25 段 1〜2）
                ParamKind::FontVariations => crate::ops::text::render::variations_out_of_range(v),
                ParamKind::VectorFill => crate::ops::vector::vector_fill_out_of_range(v),
                ParamKind::TextStroke => crate::ops::text::render::text_stroke_out_of_range(v),
                ParamKind::ShapeSpec => crate::ops::shape::render::shape_spec_out_of_range(v),
                ParamKind::VectorStroke => crate::ops::shape::render::vector_stroke_out_of_range(v),
                ParamKind::LayerEffectSpec => {
                    crate::ops::layer::effects::layer_effect_out_of_range(spec.key, v)
                }
                ParamKind::PreviewPad => crate::ops::layer::effects::preview_pad_out_of_range(v),
                _ => false,
            };
            if bad {
                issues.push(
                    Issue::error(
                        IssueCode::OutOfRange,
                        format!("{} が範囲の外です", spec.key),
                    )
                    .param(spec.key),
                );
            }
        }
        issues
    }

    /// 厳しく確認する（書き出しの設定など、serde の型を通さない引数に使う）：未知のキー・型の違い・範囲の外。
    pub fn validate(&self, raw: &serde_json::Value) -> Issues {
        let mut issues = Issues::none();
        let Some(map) = raw.as_object() else {
            issues.push(Issue::error(
                IssueCode::BadParams,
                "設定はオブジェクトで書きます",
            ));
            return issues;
        };
        for key in map.keys() {
            if !self.params.iter().any(|p| p.key == key) {
                issues.push(
                    Issue::error(IssueCode::BadParams, format!("未知の設定です（{key}）"))
                        .param(key.clone()),
                );
            }
        }
        for spec in &self.params {
            let Some(v) = map.get(spec.key) else { continue };
            let typed = match &spec.kind {
                ParamKind::Int { .. } => v.is_i64() || v.is_u64(),
                ParamKind::Float { .. } => v.is_number(),
                ParamKind::Bool => v.is_boolean(),
                ParamKind::Enum { .. } | ParamKind::Text { .. } => v.is_string(),
                ParamKind::EqBands { .. }
                | ParamKind::BandRegions
                | ParamKind::IntList { .. }
                | ParamKind::FontVariations => v.is_array(),
                ParamKind::CompressionRatio { .. } => v.is_number() || v.is_string(),
                ParamKind::TextStroke | ParamKind::VectorStroke | ParamKind::LayerEffectSpec => {
                    v.is_null() || v.is_object()
                }
                ParamKind::PreviewPad => v.is_null() || v.is_array(),
                ParamKind::VectorFill | ParamKind::ShapeSpec => v.is_object(),
                ParamKind::Curve
                | ParamKind::FixedPath
                | ParamKind::MaskStrokes
                | ParamKind::Quad
                | ParamKind::WarpGrid
                | ParamKind::LiquifyStrokes => v.is_array(),
                _ => v.is_object(),
            };
            if !typed {
                issues.push(
                    Issue::error(IssueCode::BadParams, format!("{} の型が違います", spec.key))
                        .param(spec.key),
                );
            }
        }
        issues.extend(self.check_ranges(raw));
        issues
    }
}

/// 表示だけの系列 1 本が表すもの（M18 段 5。[`Op::series_layout`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeriesSlot {
    /// 引数のバンドの番号（0 から。ダイナミック EQ の動くバンド。ダイナミクスは None）。
    pub band: Option<u16>,
    /// 信号。
    pub signal: SeriesSignal,
    /// この信号に掛かるか（掛からない枠の値はいつも 0。ダイナミック EQ の L だけのバンドの R など）。
    pub active: bool,
}

/// 系列の信号：チャンネルの番号か、M・S。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesSignal {
    Channel(u16),
    Mid,
    Side,
}

/// チャンネルごとの系列の並び（ダイナミクス）：`mid_side` でステレオなら M・S、ほかはチャンネルの順。
pub fn channel_slots(channels: usize, mid_side: bool) -> Vec<SeriesSlot> {
    let slot = |signal| SeriesSlot {
        band: None,
        signal,
        active: true,
    };
    if mid_side && channels == 2 {
        vec![slot(SeriesSignal::Mid), slot(SeriesSignal::Side)]
    } else {
        (0..channels)
            .map(|c| slot(SeriesSignal::Channel(u16::try_from(c).unwrap_or(u16::MAX))))
            .collect()
    }
}

/// 操作の引数の型。
pub trait OpParams:
    Serialize + DeserializeOwned + Clone + PartialEq + Debug + Send + Sync + 'static
{
    /// 引数の記述。
    fn schema() -> ParamSchema;
}

/// 入力の API の記述。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PortSpec {
    pub name: &'static str,
    pub accepts: &'static [ValueKind],
    /// 省略できる任意入力ポートなら true（末尾に連続してのみ置ける。M20 段 1）。
    pub optional: bool,
}

impl PortSpec {
    /// 必須の入力ポート。
    pub const fn required(name: &'static str, accepts: &'static [ValueKind]) -> Self {
        Self {
            name,
            accepts,
            optional: false,
        }
    }

    /// 省略できる任意入力ポート（末尾に連続してのみ置ける）。
    pub const fn optional(name: &'static str, accepts: &'static [ValueKind]) -> Self {
        Self {
            name,
            accepts,
            optional: true,
        }
    }
}

/// 画像の操作をフレームの列に適用する方法。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Lift {
    /// 持ち上げない（受け付ける種類だけ）。
    None,
    /// フレームの列なら、各フレームに同じ操作を適用する（出力の大きさは推論で決まること）。
    PerFrame,
}

/// 結果の数値の性質（ゴールデンをターゲットごとに持つかどうか）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Numeric {
    /// 整数だけ。すべてのターゲットで同じ結果。
    Exact,
    /// 浮動小数を使う。ゴールデンはターゲットごと。
    Float,
}

/// メタデータの扱い。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MetaAccess {
    /// エンジンが `SpaceMap`・`TimeMap` で写像する（ふつう）。
    Map,
    /// 操作が自分で書く（格子・ループ点を設定する操作）。
    Write,
}

/// 操作の型の記述。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Signature {
    pub inputs: &'static [PortSpec],
    pub lift: Lift,
    pub numeric: Numeric,
    pub meta: MetaAccess,
}

/// 推論の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct Inferred {
    pub shape: Shape,
    pub space: SpaceMap,
    pub time: TimeMap,
    /// 見積もりの計算コスト（画素・フレームの数）。進捗と予約に使う。
    pub cost: u64,
}

/// 描く間に、入力と出力の値のほかに使う作業領域の見積もり（バイト。§12 のメモリの予算。[`Op::work_bytes`]）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Work {
    /// 描く間に 1 つだけ持つ量（色の表・重みの表・描いている途中の平面など）。
    pub shared: u64,
    /// 並列の処理（`par_blocks` の 1 ブロック・1 タイル）が 1 つごとに持つ量。同時に動く処理の数（プールのスレッドの数。
    /// 呼び出し側が知っている）を掛けて足す。
    pub per_task: u64,
}

impl Work {
    /// 作業領域なし（既定）。
    pub const ZERO: Self = Self {
        shared: 0,
        per_task: 0,
    };

    /// 1 つだけ持つ分だけの作業領域。
    pub fn shared(bytes: u64) -> Self {
        Self {
            shared: bytes,
            per_task: 0,
        }
    }

    /// 同時に `tasks` 個の処理が動くときの合計（あふれは `u64::MAX` に飽和する）。
    pub fn total(self, tasks: u64) -> u64 {
        self.shared
            .saturating_add(self.per_task.saturating_mul(tasks))
    }
}

/// 追記差分適用（[`Op::apply_appended_with_inputs`]）で操作がノードキャッシュへ随伴保持する内部状態
/// （例：`image.liquify` の疎 CoW 変位場。M24 段 3。docs/editing.md §24.4）。
///
/// - `NodeCache` は `Value::chunks()` と同じ参照カウント番地表へ [`OpState::chunks`] を合算計上し、
///   CoW 共有タイルを重複計上しない。
/// - 非キャッシュの [`crate::render::Engine::render`] では直ちに解放される。
pub trait OpState: Any + Send + Sync {
    /// 共有可能なヒープ実体（タイルなど）の `(番地, バイト数)` 列（`NodeCache::chunks` で重複排除）。
    fn chunks(&self) -> Vec<(usize, u64)>;

    /// `chunks()` に含まれない固有ヒープ占有量（タイル配列の索引テーブルなど、バイト数）。既定は 0。
    fn own_bytes(&self) -> u64 {
        0
    }
}

impl dyn OpState {
    /// 具象の状態型 `T` へダウンキャストする。
    pub fn downcast_ref<T: OpState>(&self) -> Option<&T> {
        (self as &dyn Any).downcast_ref::<T>()
    }
}

/// 実行の結果。`space`・`time` は実際の写像方法：推論が `Unknown` なら必ず返し、そうでなければ返さないか、推論と同じものを返す
/// （実行器が確認し、食い違えば内部エラーにする。E9）。`state` は追記差分適用でキャッシュへ随伴保持する任意の内部状態（既定 `None`）。
#[derive(Clone)]
pub struct Applied {
    pub value: Value,
    pub space: Option<SpaceMap>,
    pub time: Option<TimeMap>,
    /// キャッシュ随伴内部状態（[`OpState`]。`render_cached` でのみ保持し、`Engine::render` では即解放する）。
    pub state: Option<Arc<dyn OpState>>,
}

impl Debug for Applied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Applied")
            .field("value", &self.value)
            .field("space", &self.space)
            .field("time", &self.time)
            .field("has_state", &self.state.is_some())
            .finish()
    }
}

impl Applied {
    /// 写像方法を推論のままにする結果。
    pub fn value(value: Value) -> Self {
        Self {
            value,
            space: None,
            time: None,
            state: None,
        }
    }
}

/// 推論に渡すコンテキスト。
pub struct InferCx<'a> {
    pub limits: &'a Limits,
}

/// 実行に渡すコンテキスト。中止の確認・乱数・警告・申告した解析の結果はここを通す。作るのは `ApplyCx::new`。
pub struct ApplyCx<'a> {
    pub mon: &'a dyn Monitor,
    pub limits: &'a Limits,
    /// この操作のシード（ノードのシード・元のハッシュ・操作の ID から作ったもの）。
    pub seed: u64,
    /// 文書の全体の規則のバージョン（`doc::Graph::rules`）。メタデータを自分で書く操作（`MetaAccess::Write`）が座標を写像するときは、
    /// `mapping::map_image_meta_for` にこれを渡して、文書の規則の写像方法を使う（§8.4）。
    pub rules: u32,
    /// 文書の作業色空間（`doc::Graph::working_color_space`。M33b `adjust.lut_3d` が参照）。
    pub working_color_space: Option<crate::doc::WorkingColorSpace>,
    pub warnings: Vec<Issue>,
    /// 実行器が先に解いた解析と、その場で解いた解析（§11.2）。
    analyses: Solved,
    /// 今の操作が申告しうる解析（`Op::NEEDS`。`DynOp` が操作を呼ぶ前に入れる）。
    declared: &'static [(&'static str, u16)],
}

impl<'a> ApplyCx<'a> {
    /// コンテキストを作る（先に解いた解析は空）。
    pub fn new(mon: &'a dyn Monitor, limits: &'a Limits, seed: u64, rules: u32) -> Self {
        Self {
            mon,
            limits,
            seed,
            rules,
            working_color_space: None,
            warnings: Vec::new(),
            analyses: Solved::default(),
            declared: &[],
        }
    }

    /// 文書の作業色空間をコンテキストへ設定する。
    pub fn with_working_color_space(mut self, ws: Option<crate::doc::WorkingColorSpace>) -> Self {
        self.working_color_space = ws;
        self
    }

    /// 申告した解析の結果（入力 `input` の値 `v` を、引数 `p` で解いたもの）。実行器が先に解いていればそれを、
    /// なければその場で同じ関数で解いて保持する（操作を直接呼ぶテスト・カーネルの照合でも同じ値になる）。
    /// （ID, バージョン）が操作の `NEEDS` になければ内部エラー（申告せずに使うと、解析のバージョンの更新で操作の結果が通知なしに変わるため）。
    pub fn analysis<A: Analysis>(
        &mut self,
        input: usize,
        v: &Value,
        p: &A::Params,
    ) -> Result<Arc<A::Output>, EngineError> {
        if !self.declared.contains(&(A::ID, A::VERSION)) {
            return Err(EngineError::Internal(format!(
                "申告していない解析 {} v{} を使おうとしました（Op::NEEDS に足す）",
                A::ID,
                A::VERSION
            )));
        }
        let cx = AnalyzeCx {
            mon: self.mon,
            limits: self.limits,
        };
        self.analyses.get_or_run::<A>(input, v, p, &cx)
    }

    /// 実行器が先に解いた結果を入れる（`v` と同じ実体の値に対してだけ使われる。テストが、部分の値の入力のカーネルに全体で解いた
    /// 結果を渡すのにも使う）。
    pub fn preload(&mut self, need: &Need, v: &Value, out: AnyOutput) -> Result<(), EngineError> {
        self.analyses.insert(need, v, out)
    }

    /// 先に解いた結果がなく、その場で解いた解析の数（実行器が描いたあとに確認する）。
    pub fn analyses_solved_in_place(&self) -> usize {
        self.analyses.in_place()
    }

    /// 今の操作が申告しうる解析を入れる（`DynOp` が操作を呼ぶ前に）。
    fn declare(&mut self, needs: &'static [(&'static str, u16)]) {
        self.declared = needs;
    }
    /// 中止を要求されていればエラーにする。
    pub fn check(&self) -> Result<(), EngineError> {
        if self.mon.canceled() {
            Err(EngineError::Canceled)
        } else {
            Ok(())
        }
    }

    /// 絶対位置の乱数（ストリームは画像なら行・音声ならチャンネル、`word` はその中の位置）。
    /// タイル・ブロック・フレームの番号を使わないので、分け方や持ち上げによらず同じ値になる（docs/editing.md §8.2）。
    pub fn rng_at(&self, stream: u64, word: u128) -> ChaCha8Rng {
        determinism::rng_at(self.seed, stream, word)
    }

    /// 警告を足す。
    pub fn warn(&mut self, issue: Issue) {
        self.warnings.push(issue);
    }
}

/// 適合テストとゴールデンの例。入力は作り方の記述から決定的に作る。
#[derive(Debug, Clone)]
pub struct Example<P> {
    pub name: &'static str,
    pub params: P,
    pub inputs: Vec<InputGen>,
}

/// 操作。
pub trait Op: Send + Sync + 'static {
    const ID: &'static str;
    const VERSION: u16;
    type Params: OpParams;
    /// 申告しうる解析の（ID, バージョン）（§11.2）。操作のバージョンごとに固定する（申告する解析のバージョンを上げるなら操作のバージョンも上げる）。
    /// `Engine::new` が、すべてが登録されている（旧バージョンの操作が使う旧バージョンの解析を含む）ことと、今のバージョンの操作の申告が
    /// どれも解析の今のバージョンであることを確認する。
    /// フレームに持ち上げる操作（`Lift::PerFrame`）は申告できない。
    const NEEDS: &'static [(&'static str, u16)] = &[];

    /// 入力の種類と数、持ち上げ方、数値の性質、メタデータの扱い。
    fn signature() -> Signature;
    /// 形の推論とメタデータの写像方法。描かない。意味の検証（矩形が入力の中にあるか）もここで行う。
    fn infer(p: &Self::Params, inputs: &[Shape], cx: &InferCx<'_>) -> Result<Inferred, Issues>;
    /// 実際に計算する。
    fn apply(
        p: &Self::Params,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError>;
    /// この引数・入力の形で、実行器に先に解いてほしい解析（描かない。`NEEDS` にあるものだけ）。`apply` は
    /// `ApplyCx::analysis` で、ここで返したのと同じ（入力・ID・バージョン・引数）の結果を受け取る。食い違うと実行器が内部エラーにする。
    fn needs(_p: &Self::Params, _inputs: &[Shape]) -> Result<Vec<Need>, Issues> {
        Ok(Vec::new())
    }
    /// 描く間に、入力と出力の値のほかに使う作業領域の見積もり（§12 のメモリの予算。描く前に予算を確保するのに使う）。
    /// `inputs` は `infer` に渡すのと同じ形（持ち上げる操作はフレームの画像の形）、`out` は推論した出力の形。値を変えない。
    /// 既定は 0（タイル・ブロック 1 つぶんの一時の領域は数えない）。値の数倍の領域を持つ操作だけが上書きする。
    fn work_bytes(_p: &Self::Params, _inputs: &[Shape], _out: &Shape) -> Work {
        Work::ZERO
    }
    /// 出力の値のヒープバイト数の見積もり（M20 段 4。docs/editing.md §20.4）。既定は `out.value_bytes()`。
    /// 全タイルが `Tile::Zero`（ヒープ 0 B）になる操作（全バイト 0 の `image.blank` 等）だけが上書きし、
    /// 多レイヤー文書の見積もり過大計上を防ぐ。
    fn output_bytes(_p: &Self::Params, _inputs: &[Shape], out: &Shape) -> u64 {
        out.value_bytes()
    }
    /// 音声のカーネルの描く重さの見込み（出力の 1 フレーム（全チャンネル）あたりの ns。M4 Max・release・プール 3 スレッドの実測から。
    /// M17 段 7）。呼び出し側（エディタ）が、操作中の編集操作を保持用の計画で描くかを決めるのに使う（[`crate::render::Engine::kernel_render_ns`]）。
    /// 値に効かない。既定は 0（軽い）。区間ごとに FFT を回すような重いカーネルだけが上書きする。
    fn kernel_ns_per_frame(_p: &Self::Params, _inputs: &[Shape]) -> f64 {
        0.0
    }
    /// 音声のカーネルを作る固定の時間の見込み（ns。描くフレームによらない前計算。M17 段 7）。前計算を保持していて今は掛からないなら 0。
    /// 値に効かない。既定は 0。
    fn kernel_setup_ns(_p: &Self::Params, _inputs: &[Shape]) -> f64 {
        0.0
    }
    /// 表示だけの系列の並び（M18 段 5。docs/editing.md §18.8）：系列 i が表すもの（[`SeriesSlot`]）。数はカーネルの
    /// [`crate::audio::AudioKernel::series_width`] × 組の数。見積もり（`EstimateSpec::series_area`）がカーネルを作らずに系列の
    /// 平面を数えるのに使い、`Engine::stream_node_series` がカーネルの系列の数がこれの長さと同じことを確認する（違えば内部の
    /// エラー）。画面は並びで段（L/R か M/S か）・バンドを選ぶ。`inputs` は `infer` に渡すのと同じ形。値に効かない。既定は空
    /// （系列を出さない）。
    fn series_layout(_p: &Self::Params, _inputs: &[Shape]) -> Vec<SeriesSlot> {
        Vec::new()
    }
    /// 実装を消した古いバージョン `from` の引数を、結果を変えずにこのバージョンへ移す。移せなければ理由を返す。
    /// 呼ばれるのは、`from` より新しい実装のあるバージョンのうち、このバージョンがいちばん古いとき（すぐ上のバージョン）。
    fn migrate(from: u16, _raw: serde_json::Value) -> Result<serde_json::Value, String> {
        Err(format!("バージョン {from} からは移せません"))
    }
    /// 適合テストとゴールデンの例（1 つ以上）。
    fn examples() -> Vec<Example<Self::Params>>;
    /// この引数で描くときの数値の性質（既定は `signature().numeric`）。最近傍のリサイズのように、
    /// 引数によって整数だけで済む操作が `Exact` を返すと、その例のゴールデンはすべてのターゲットで照合する。
    fn numeric_for(_p: &Self::Params) -> Numeric {
        Self::signature().numeric
    }
    /// 追記だけの引数（描画）の差分の適用：`prev_out` が引数 `prev` の出力のとき、引数 `p` の出力を返す。
    /// `p` が `prev` に追記したものでなければ None（全体を再適用する）。結果は `apply` で全体を再適用したものと
    /// ビット単位で同じであること（E21。docs/editing.md §10）。警告は追加分だけを出す（前の部分は実行器が前回の警告を
    /// 前に足す）。実行器（`render_cached`）は、メタデータを写像する操作（`MetaAccess::Map`）で写像方法が恒等（`Identity`）の
    /// ときだけ、前回の描画の出力（メタデータを写像したあとの値。写像する前の値と同じ）を `prev_out` に渡して使う。
    fn apply_appended(
        _prev: &Self::Params,
        _prev_out: &Value,
        _p: &Self::Params,
        _cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        None
    }
    /// 元入力 `inputs` と前回のキャッシュ随伴状態 `prev_state` を受け取る追記差分の適用（M24 段 3。docs/editing.md §24.4）。
    /// 既定は [`Op::apply_appended`] へ委譲する。`inputs[0]` から直接 1 回だけ再サンプリングする操作（`image.liquify` 等）が
    /// 上書きする。`None` を返すと実行器は通常の [`Op::apply`] へフォールバックする。
    fn apply_appended_with_inputs(
        prev: &Self::Params,
        prev_out: &Value,
        _inputs: &[&Value],
        _prev_state: Option<&dyn OpState>,
        p: &Self::Params,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Self::apply_appended(prev, prev_out, p, cx)
    }
    /// 音声を出す操作の「カーネル」：前計算を 1 度だけして、出力の区間を描く純粋な関数にしたもの（docs/editing.md §5.3）。
    /// 音声を出す操作は実装し、`apply` もこれを `audio::render_all` で描く。区間ごとに描いても値が同じ（E18）。
    /// 音声を出さない操作は None。
    fn audio_kernel(
        _p: &Self::Params,
        _inputs: &[&Value],
        _cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Box<dyn AudioKernel>, EngineError>> {
        None
    }
    /// 追記だけの引数の読み込み（段 10。`Engine::compile_snapshot` がセッションの追記に使う）：読んだ引数 `prev` の追記だけの
    /// 配列 `field` に、正規の形の要素 `items` を足した引数を、追加分だけ読んで作る。結果（読めない要素の指摘も）は、
    /// 足したあとの引数の JSON を `DynOp::parse` で読んだものと同じであること。追加分だけで読めなければ None（全体を読む）。
    fn parse_appended(
        _prev: &Self::Params,
        _field: &str,
        _items: &[&serde_json::Value],
    ) -> Option<Result<Self::Params, Issues>> {
        None
    }
    /// 追記だけの引数の推論（段 10）：`prev_inferred` が同じ入力の形での `prev` の推論の結果のとき、`p`（`prev` に追記したもの）の
    /// 推論を、追加分だけで求める。結果（指摘も）は `infer` と同じであること。`p` が `prev` への追記でない、または追加分
    /// だけで求められなければ None（全体を推論する）。
    fn infer_appended(
        _prev: &Self::Params,
        _prev_inferred: &Inferred,
        _p: &Self::Params,
        _inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Option<Result<Inferred, Issues>> {
        None
    }

    // 段 10：範囲と変わった範囲（render/region.rs・delta.rs・area.rs）。どれも既定のままで正しく、遅くなるだけ。

    /// 範囲の描画（`apply_region`）を実装した操作は true。ダミーの操作と、いずれかの入力ポートの `reach_for` が `Global` の引数では、
    /// 実行器は全体を描く（入力も全体で）。真の操作は、全入力ポートの `reach_for` が `Global` でない引数で `apply_region` が必ず Some を返すこと。
    const REGION: bool = false;
    /// 出力が入力 0 のどこに依るか（範囲の描画の逆写像と、変わった範囲を順方向に写像するのに使う。保守的であること）。`inputs` は
    /// `infer` に渡すのと同じ形（持ち上げる操作はフレームの画像の形）。多入力操作で 2 つ目以降の入力も絞る場合は
    /// [`Op::reach_for`] を上書きする。既定は `Reach::Global`。
    fn reach(_p: &Self::Params, _inputs: &[Shape]) -> Reach {
        Reach::Global
    }
    /// 出力が入力ポート `port` のどこに依るか（M20 段 2。docs/editing.md §20.2）。`inputs` は `infer` に渡すのと同じ形。
    /// 既定は `port == 0` なら [`Op::reach`] に委譲し、2 つ目以降の入力は保守的に `Reach::Global`。
    fn reach_for(p: &Self::Params, inputs: &[Shape], port: usize) -> Reach {
        if port == 0 {
            Self::reach(p, inputs)
        } else {
            Reach::Global
        }
    }
    /// 音声のカーネルの `render` が入力 0 のどこを読むか（M13 段 1。音声の範囲の描画の逆写像に使う。申告した解析は先に解いた
    /// 前提で、カーネルが直に読む区間だけ。大きめでよく、小さすぎてはいけない）。`reach`（変わった範囲を順方向に写像するのに使う。計測を
    /// 通して全体に依るなら `Global`）とは別で、normalize は `reach` が全体・`audio_reach` が同じ位置。長さの分からない形では
    /// `Global` を返してよい（そのノードは全体で描く）。既定は `reach`。
    fn audio_reach(p: &Self::Params, inputs: &[Shape]) -> Reach {
        Self::reach(p, inputs)
    }
    /// 入力が同じとき、引数を `old` から `new` に変えて出力が変わりうる範囲（出力のキャンバスの座標。持ち上げる操作は
    /// 1 フレームの画像の座標で、実行器が全フレームに広げる）。既定は `Area::All`。
    fn param_change(_old: &Self::Params, _new: &Self::Params, _inputs: &[Shape]) -> Area {
        Area::All
    }
    /// 出力が入力 0 と違いうる範囲（外す・入れるときの変わった範囲。出力と入力 0 の形が同じときだけ使う）。既定は `Area::All`。
    fn effect(_p: &Self::Params, _inputs: &[Shape]) -> Area {
        Area::All
    }
    /// 音声の長さだけが変わる編集操作（M13 段 1。トリムの終わりなど）：引数が `old`→`new`、入力の形が `old_in`→`new_in`（レート・
    /// チャンネルが同じで長さだけが違いうる）のとき、出力の変わりうる範囲のうち、この操作が足す分（出力の座標。新しい長さの
    /// 外にはみ出してよい）。実行器はこれに、出力の尻（新旧の長さの間）と上流の範囲を順方向に写像したものを足す。None は全体
    /// （既定）。保守的であること。
    fn audio_length_change(
        _old: &Self::Params,
        _new: &Self::Params,
        _old_in: &[Shape],
        _new_in: &[Shape],
    ) -> Option<Area> {
        None
    }
    /// 範囲の描画：`tiles` のタイル（フレームごと。値のタイル）だけを `apply` と同じ値で描き、ほかのタイルは `base`（前の出力。
    /// 大きさ・形式・パレットが同じ）のタイルを共有するか、無効なタイル（読むとエラー）にする。各入力ポートは `reach_for` の逆写像で求めた
    /// 範囲（`tiles` の矩形から）を覆うタイルだけが有効で、その外を読むとエラーになる。メタデータ・写像方法・警告は `apply` と
    /// 同じにする（範囲によらない）。持ち上げる操作は 1 フレームずつ呼ばれる。実装しない操作は None（既定）。
    fn apply_region(
        _p: &Self::Params,
        _inputs: &[&Value],
        _tiles: &FrameTiles,
        _base: Option<&Value>,
        _cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        None
    }

    // 段 10：プレビューのレベル（render/preview.rs）。既定のままで正しく、等倍で描く（チェーンの継ぎ目になる）だけ。

    /// プレビューのレベルでの扱い（`Preview::Scaled`：引数をレベルに縮めて描ける、`Preview::ScaledFullAnalysis`：入力 0 の解析だけを
    /// 等倍の継ぎ目ポートで解き適用はレベル k の値で行う、`Preview::Skip`：画素を描かずメタデータをレベルの座標で書く）。
    /// 既定は `Preview::FullOnly`（等倍でしか描けない。ここまでを等倍で描き、出力を縮めてから後ろをレベルで描く）。
    fn preview(_p: &Self::Params) -> Preview {
        Preview::FullOnly
    }
    /// 引数をレベル `level`（1〜3。各軸 1/2^level）に縮めたもの（`preview` が Scaled・ScaledFullAnalysis・Skip のときだけ呼ぶ）。`inputs` はレベルの入力の形、
    /// `full` は等倍の計画での同じノードの入力の形（どちらも `infer` に渡すのと同じ形）。矩形を入力の中に収める必要のある操作は、
    /// レベルの入力に収める（clamp。docs/editing.md §7.1）。大きさを決める操作は、等倍の出力の大きさの ⌈n/2^level⌉ を目指す。
    /// 結果はレベルの形で推論し直す（通らなければ Scaled・ScaledFullAnalysis は計画をレベル 0 に落とし、Skip はこのノードを外す）。既定は同じ引数。
    fn preview_params(
        p: &Self::Params,
        _level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> Self::Params {
        p.clone()
    }
}

/// 型を消した引数。
pub type AnyParams = dyn Any + Send + Sync;

/// 型を消した例。
#[derive(Debug, Clone)]
pub struct DynExample {
    pub name: &'static str,
    pub params: serde_json::Value,
    pub inputs: Vec<InputGen>,
}

/// 型を消した操作（登録表に入れる形）。
pub trait DynOp: Send + Sync {
    fn id(&self) -> &'static str;
    fn version(&self) -> u16;
    fn signature(&self) -> Signature;
    fn schema(&self) -> ParamSchema;
    /// 申告しうる解析（`Op::NEEDS`）。
    fn static_needs(&self) -> &'static [(&'static str, u16)];
    /// この引数・入力の形で先に解く解析（`Op::needs`）。
    fn needs(&self, p: &AnyParams, inputs: &[Shape]) -> Result<Vec<Need>, Issues>;
    /// 描く間の作業領域の見積もり（`Op::work_bytes`）。
    fn work_bytes(&self, p: &AnyParams, inputs: &[Shape], out: &Shape)
    -> Result<Work, EngineError>;
    /// 出力の値のヒープバイト数の見積もり（`Op::output_bytes`）。
    fn output_bytes(
        &self,
        p: &AnyParams,
        inputs: &[Shape],
        out: &Shape,
    ) -> Result<u64, EngineError>;
    /// 音声のカーネルの描く重さの見込み（`Op::kernel_ns_per_frame`）。
    fn kernel_ns_per_frame(&self, p: &AnyParams, inputs: &[Shape]) -> Result<f64, EngineError>;
    /// 音声のカーネルを作る固定の時間の見込み（`Op::kernel_setup_ns`）。
    fn kernel_setup_ns(&self, p: &AnyParams, inputs: &[Shape]) -> Result<f64, EngineError>;
    /// 表示だけの系列の並び（`Op::series_layout`）。
    fn series_layout(
        &self,
        p: &AnyParams,
        inputs: &[Shape],
    ) -> Result<Vec<SeriesSlot>, EngineError>;
    /// 表示だけの系列の数（[`DynOp::series_layout`] の長さ）。
    fn series_count(&self, p: &AnyParams, inputs: &[Shape]) -> Result<usize, EngineError> {
        Ok(self.series_layout(p, inputs)?.len())
    }
    /// 引数を読み、範囲を確認する。
    fn parse(&self, raw: &serde_json::Value) -> Result<Box<AnyParams>, Issues>;
    /// 読んだ引数を JSON に戻す（往復のテスト用）。
    fn params_json(&self, p: &AnyParams) -> Result<serde_json::Value, EngineError>;
    fn infer(&self, p: &AnyParams, inputs: &[Shape], cx: &InferCx<'_>) -> Result<Inferred, Issues>;
    fn apply(
        &self,
        p: &AnyParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError>;
    fn migrate(&self, from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String>;
    fn examples(&self) -> Result<Vec<DynExample>, EngineError>;
    /// この引数（JSON）で描くときの数値の性質。
    fn numeric(&self, raw: &serde_json::Value) -> Result<Numeric, Issues>;
    /// 追記だけの引数の差分の適用（`Op::apply_appended`）。
    fn apply_appended(
        &self,
        prev: &AnyParams,
        prev_out: &Value,
        p: &AnyParams,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>>;
    /// 元入力と随伴状態を受け取る追記差分の適用（`Op::apply_appended_with_inputs`）。
    fn apply_appended_with_inputs(
        &self,
        prev: &AnyParams,
        prev_out: &Value,
        inputs: &[&Value],
        prev_state: Option<&dyn OpState>,
        p: &AnyParams,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>>;
    /// 音声のカーネル（`Op::audio_kernel`）。
    fn audio_kernel(
        &self,
        p: &AnyParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Box<dyn AudioKernel>, EngineError>>;
    /// 追記だけの引数の読み込み（`Op::parse_appended`）。
    fn parse_appended(
        &self,
        prev: &AnyParams,
        field: &str,
        items: &[&serde_json::Value],
    ) -> Option<Result<Box<AnyParams>, Issues>>;
    /// 追記だけの引数の推論（`Op::infer_appended`）。
    fn infer_appended(
        &self,
        prev: &AnyParams,
        prev_inferred: &Inferred,
        p: &AnyParams,
        inputs: &[Shape],
        cx: &InferCx<'_>,
    ) -> Option<Result<Inferred, Issues>>;
    /// 範囲の描画を実装しているか（`Op::REGION`）。
    fn region(&self) -> bool;
    /// 出力が入力 0 のどこに依るか（`Op::reach`）。
    fn reach(&self, p: &AnyParams, inputs: &[Shape]) -> Result<Reach, EngineError>;
    /// 出力が入力ポート `port` のどこに依るか（`Op::reach_for`）。
    fn reach_for(&self, p: &AnyParams, inputs: &[Shape], port: usize)
    -> Result<Reach, EngineError>;
    /// 音声のカーネルが入力 0 のどこを読むか（`Op::audio_reach`）。
    fn audio_reach(&self, p: &AnyParams, inputs: &[Shape]) -> Result<Reach, EngineError>;
    /// 引数を変えたときに出力が変わりうる範囲（`Op::param_change`）。
    fn param_change(
        &self,
        old: &AnyParams,
        new: &AnyParams,
        inputs: &[Shape],
    ) -> Result<Area, EngineError>;
    /// 出力が入力 0 と違いうる範囲（`Op::effect`）。
    fn effect(&self, p: &AnyParams, inputs: &[Shape]) -> Result<Area, EngineError>;
    /// 音声の長さだけが変わる編集操作の範囲（`Op::audio_length_change`）。
    fn audio_length_change(
        &self,
        old: &AnyParams,
        new: &AnyParams,
        old_in: &[Shape],
        new_in: &[Shape],
    ) -> Result<Option<Area>, EngineError>;
    /// 範囲の描画（`Op::apply_region`）。
    fn apply_region(
        &self,
        p: &AnyParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>>;
    /// プレビューのレベルでの扱い（`Op::preview`）。
    fn preview(&self, p: &AnyParams) -> Result<Preview, EngineError>;
    /// 引数をレベルに縮めたもの（`Op::preview_params`）。
    fn preview_params(
        &self,
        p: &AnyParams,
        level: u8,
        inputs: &[Shape],
        full: &[Shape],
    ) -> Result<Box<AnyParams>, EngineError>;
}

/// `Op` を `DynOp` にする包み。
pub struct OpEntry<O: Op>(PhantomData<fn() -> O>);

impl<O: Op> OpEntry<O> {
    fn params<'a>(&self, p: &'a AnyParams) -> Result<&'a O::Params, EngineError> {
        p.downcast_ref::<O::Params>()
            .ok_or_else(|| EngineError::Internal(format!("{} の引数の型が違います", O::ID)))
    }
}

impl<O: Op> DynOp for OpEntry<O> {
    fn id(&self) -> &'static str {
        O::ID
    }

    fn version(&self) -> u16 {
        O::VERSION
    }

    fn signature(&self) -> Signature {
        O::signature()
    }

    fn schema(&self) -> ParamSchema {
        O::Params::schema()
    }

    fn static_needs(&self) -> &'static [(&'static str, u16)] {
        O::NEEDS
    }

    fn needs(&self, p: &AnyParams, inputs: &[Shape]) -> Result<Vec<Need>, Issues> {
        let p = self
            .params(p)
            .map_err(|e| Issues::one(Issue::error(IssueCode::BadParams, e.to_string())))?;
        O::needs(p, inputs)
    }

    fn work_bytes(
        &self,
        p: &AnyParams,
        inputs: &[Shape],
        out: &Shape,
    ) -> Result<Work, EngineError> {
        Ok(O::work_bytes(self.params(p)?, inputs, out))
    }

    fn output_bytes(
        &self,
        p: &AnyParams,
        inputs: &[Shape],
        out: &Shape,
    ) -> Result<u64, EngineError> {
        Ok(O::output_bytes(self.params(p)?, inputs, out))
    }

    fn kernel_ns_per_frame(&self, p: &AnyParams, inputs: &[Shape]) -> Result<f64, EngineError> {
        Ok(O::kernel_ns_per_frame(self.params(p)?, inputs))
    }

    fn series_layout(
        &self,
        p: &AnyParams,
        inputs: &[Shape],
    ) -> Result<Vec<SeriesSlot>, EngineError> {
        Ok(O::series_layout(self.params(p)?, inputs))
    }

    fn kernel_setup_ns(&self, p: &AnyParams, inputs: &[Shape]) -> Result<f64, EngineError> {
        Ok(O::kernel_setup_ns(self.params(p)?, inputs))
    }

    fn parse(&self, raw: &serde_json::Value) -> Result<Box<AnyParams>, Issues> {
        // 範囲・列挙を先に見る（どの引数がおかしいかを示せる）
        let ranges = O::Params::schema().check_ranges(raw);
        if ranges.has_errors() {
            return Err(ranges);
        }
        let typed: O::Params =
            serde_json::from_value(raw.clone()).map_err(|e| unreadable_params(O::ID, &e))?;
        Ok(Box::new(typed))
    }

    fn params_json(&self, p: &AnyParams) -> Result<serde_json::Value, EngineError> {
        serde_json::to_value(self.params(p)?).map_err(|e| EngineError::Internal(e.to_string()))
    }

    fn infer(&self, p: &AnyParams, inputs: &[Shape], cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        let p = self
            .params(p)
            .map_err(|e| Issues::one(Issue::error(IssueCode::BadParams, e.to_string())))?;
        O::infer(p, inputs, cx)
    }

    fn apply(
        &self,
        p: &AnyParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.declare(O::NEEDS);
        O::apply(self.params(p)?, inputs, cx)
    }

    fn migrate(&self, from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String> {
        O::migrate(from, raw)
    }

    fn numeric(&self, raw: &serde_json::Value) -> Result<Numeric, Issues> {
        let p = self.parse(raw)?;
        let p = self
            .params(p.as_ref())
            .map_err(|e| Issues::one(Issue::error(IssueCode::BadParams, e.to_string())))?;
        Ok(O::numeric_for(p))
    }

    fn apply_appended(
        &self,
        prev: &AnyParams,
        prev_out: &Value,
        p: &AnyParams,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        let (prev, p) = match (self.params(prev), self.params(p)) {
            (Ok(prev), Ok(p)) => (prev, p),
            (Err(e), _) | (_, Err(e)) => return Some(Err(e)),
        };
        cx.declare(O::NEEDS);
        O::apply_appended(prev, prev_out, p, cx)
    }

    fn apply_appended_with_inputs(
        &self,
        prev: &AnyParams,
        prev_out: &Value,
        inputs: &[&Value],
        prev_state: Option<&dyn OpState>,
        p: &AnyParams,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        let (prev, p) = match (self.params(prev), self.params(p)) {
            (Ok(prev), Ok(p)) => (prev, p),
            (Err(e), _) | (_, Err(e)) => return Some(Err(e)),
        };
        cx.declare(O::NEEDS);
        O::apply_appended_with_inputs(prev, prev_out, inputs, prev_state, p, cx)
    }

    fn audio_kernel(
        &self,
        p: &AnyParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Box<dyn AudioKernel>, EngineError>> {
        cx.declare(O::NEEDS);
        match self.params(p) {
            Ok(p) => O::audio_kernel(p, inputs, cx),
            Err(e) => Some(Err(e)),
        }
    }

    fn examples(&self) -> Result<Vec<DynExample>, EngineError> {
        O::examples()
            .into_iter()
            .map(|e| {
                let params = serde_json::to_value(&e.params)
                    .map_err(|err| EngineError::Internal(err.to_string()))?;
                Ok(DynExample {
                    name: e.name,
                    params,
                    inputs: e.inputs,
                })
            })
            .collect()
    }

    fn parse_appended(
        &self,
        prev: &AnyParams,
        field: &str,
        items: &[&serde_json::Value],
    ) -> Option<Result<Box<AnyParams>, Issues>> {
        let prev = match self.params(prev) {
            Ok(p) => p,
            Err(e) => return Some(Err(bad_typed_params(e))),
        };
        O::parse_appended(prev, field, items).map(|r| r.map(|p| Box::new(p) as Box<AnyParams>))
    }

    fn infer_appended(
        &self,
        prev: &AnyParams,
        prev_inferred: &Inferred,
        p: &AnyParams,
        inputs: &[Shape],
        cx: &InferCx<'_>,
    ) -> Option<Result<Inferred, Issues>> {
        let (prev, p) = match (self.params(prev), self.params(p)) {
            (Ok(prev), Ok(p)) => (prev, p),
            (Err(e), _) | (_, Err(e)) => return Some(Err(bad_typed_params(e))),
        };
        O::infer_appended(prev, prev_inferred, p, inputs, cx)
    }

    fn region(&self) -> bool {
        O::REGION
    }

    fn reach(&self, p: &AnyParams, inputs: &[Shape]) -> Result<Reach, EngineError> {
        Ok(O::reach(self.params(p)?, inputs))
    }

    fn reach_for(
        &self,
        p: &AnyParams,
        inputs: &[Shape],
        port: usize,
    ) -> Result<Reach, EngineError> {
        Ok(O::reach_for(self.params(p)?, inputs, port))
    }

    fn audio_reach(&self, p: &AnyParams, inputs: &[Shape]) -> Result<Reach, EngineError> {
        Ok(O::audio_reach(self.params(p)?, inputs))
    }

    fn param_change(
        &self,
        old: &AnyParams,
        new: &AnyParams,
        inputs: &[Shape],
    ) -> Result<Area, EngineError> {
        Ok(O::param_change(
            self.params(old)?,
            self.params(new)?,
            inputs,
        ))
    }

    fn effect(&self, p: &AnyParams, inputs: &[Shape]) -> Result<Area, EngineError> {
        Ok(O::effect(self.params(p)?, inputs))
    }

    fn audio_length_change(
        &self,
        old: &AnyParams,
        new: &AnyParams,
        old_in: &[Shape],
        new_in: &[Shape],
    ) -> Result<Option<Area>, EngineError> {
        Ok(O::audio_length_change(
            self.params(old)?,
            self.params(new)?,
            old_in,
            new_in,
        ))
    }

    fn apply_region(
        &self,
        p: &AnyParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        cx.declare(O::NEEDS);
        match self.params(p) {
            Ok(p) => O::apply_region(p, inputs, tiles, base, cx),
            Err(e) => Some(Err(e)),
        }
    }

    fn preview(&self, p: &AnyParams) -> Result<Preview, EngineError> {
        Ok(O::preview(self.params(p)?))
    }

    fn preview_params(
        &self,
        p: &AnyParams,
        level: u8,
        inputs: &[Shape],
        full: &[Shape],
    ) -> Result<Box<AnyParams>, EngineError> {
        Ok(Box::new(O::preview_params(
            self.params(p)?,
            level,
            inputs,
            full,
        )))
    }
}

/// 操作を登録表の外で型を消した形にする（プレビューのレベルの継ぎ目の縮小など、実行器が計画の中にだけ置く操作）。
pub(crate) fn entry<O: Op>() -> Arc<dyn DynOp> {
    Arc::new(OpEntry::<O>(PhantomData))
}

/// 型の違う引数を渡されたエラーを、推論・読み込みの指摘にする。
fn bad_typed_params(e: EngineError) -> Issues {
    Issues::one(Issue::error(IssueCode::BadParams, e.to_string()))
}

/// 引数の JSON を操作 `id` の型に読めなかったときの指摘（`DynOp::parse` と `Op::parse_appended` が同じ文言にする）。
pub fn unreadable_params(id: &str, e: &dyn std::fmt::Display) -> Issues {
    Issues::one(Issue::error(
        IssueCode::BadParams,
        format!("{id} の引数が読めません: {e}"),
    ))
}

/// 操作の記述（UI のカタログ）。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpDescriptor {
    pub id: &'static str,
    pub version: u16,
    pub signature: Signature,
    pub schema: ParamSchema,
    /// 今のバージョンの実装へ引数を移して描く古いバージョン（[`OpStatus::Migrated`]。結果は同じ。小さい順）。エディタはこのバージョンのノードを
    /// 今のバージョンの欄で直せる（引数の編集操作を確定すると今のバージョンに上がる。docs/editing.md §8.4。M18 段 4）。
    pub migrated: Vec<u16>,
}

/// バージョンの解決の結果。どちらも、正規の JSON に往復させた引数を持つ。
pub enum Resolved {
    /// そのバージョンの実装がある（今のバージョンか旧バージョン）。
    Direct(Arc<dyn DynOp>, serde_json::Value),
    /// 実装のない古いバージョン：すぐ上の実装のあるバージョン（旧バージョンのこともある）へ移した引数と、そのバージョンの実装。
    Migrated(Arc<dyn DynOp>, serde_json::Value),
}

/// 引数を正規の JSON に往復させる（有限でない数などはエラー）。
pub fn canonical_params(raw: &serde_json::Value) -> Result<serde_json::Value, Issue> {
    crate::digest::canonical_json(raw)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .ok_or_else(|| {
            Issue::error(
                IssueCode::BadParams,
                "引数を正規の形にできません（有限でない数など）",
            )
        })
}

/// 引数の指紋のドメイン。
const PARAMS_DOMAIN: &str = "kura-params-v1";
/// 追記だけの配列の連鎖のドメイン。
const APPEND_DOMAIN: &str = "kura-param-append-v1";

/// 追記だけの配列の連鎖の始まり（要素が 0 個のとき）。
pub fn append_chain_start() -> Digest {
    Hasher::new(APPEND_DOMAIN).finish()
}

/// 追記だけの配列の連鎖に要素を 1 つ足す（`blake3(ドメイン ‖ 前 ‖ 要素の正規の JSON)`）。要素を追加分だけ求め直せる。
pub fn append_chain(prev: Digest, item: &serde_json::Value) -> Result<Digest, EngineError> {
    let bytes = crate::digest::canonical_json(item)?;
    Ok(Hasher::new(APPEND_DOMAIN)
        .raw(&prev.0)
        .bytes_with_len(&bytes)
        .finish())
}

/// 引数の指紋（段 10。ノードのキャッシュとセッションのキー。メモリの中だけで使い、保存しない。バージョンをまたいで保つ規約もない）。
///
/// `canonical` は正規の形の引数（`Registry::resolve` が返すもの）。追記だけの配列（[`ParamSchema::append_field`]）が
/// あれば、その配列を要素ごとの連鎖（[`append_chain`]）にし、残りの項目の正規の JSON と、要素の数と合わせる。ほかは
/// 正規の JSON をそのまま。同じ文書からは、実行器（compile）でもセッションでも同じ指紋になる。既定値を書いたかどうかの
/// ような書き方の違いは別の指紋になる（キャッシュが外れるだけで、エラーにはならない）。
pub fn params_digest(
    schema: &ParamSchema,
    canonical: &serde_json::Value,
) -> Result<Digest, EngineError> {
    let field = schema.append_field();
    let items = field.and_then(|f| canonical.get(f)?.as_array());
    let (Some(field), Some(items)) = (field, items) else {
        let bytes = crate::digest::canonical_json(canonical)?;
        return Ok(Hasher::new(PARAMS_DOMAIN)
            .u8(0)
            .bytes_with_len(&bytes)
            .finish());
    };
    let mut chain = append_chain_start();
    for item in items {
        chain = append_chain(chain, item)?;
    }
    params_digest_with_chain(canonical, field, chain, items.len() as u64)
}

/// 追記だけの配列をすでに連鎖にしたときの引数の指紋（[`params_digest`] と同じ値。追記のたびに全部を求め直さないため）。
/// `canonical` の `field` の内容は読まない。
pub fn params_digest_with_chain(
    canonical: &serde_json::Value,
    field: &str,
    chain: Digest,
    count: u64,
) -> Result<Digest, EngineError> {
    let rest = match canonical {
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .filter(|(k, _)| k.as_str() != field)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        other => other.clone(),
    };
    let bytes = crate::digest::canonical_json(&rest)?;
    Ok(Hasher::new(PARAMS_DOMAIN)
        .u8(1)
        .bytes_with_len(&bytes)
        .bytes_with_len(field.as_bytes())
        .raw(&chain.0)
        .u64(count)
        .finish())
}

/// ノードのキー（段 10）：操作 ID・文書に書いたバージョン・引数の指紋（[`params_digest`]。文書に書いた引数の正規の形から）・シード・
/// 有効か。ノード ID と入力は含めない（ID は末尾への連結でずれ、入力は実行器の指紋が足す）。同じ登録表なら、キーが同じノードは
/// 同じ実装・同じ引数に解決される。セッションと実行器が同じ式で求める。メモリの中だけで使う。
pub fn node_key(op: &str, v: u16, params: &Digest, seed: u64, enabled: bool) -> Digest {
    Hasher::new("kura-node-key-v1")
        .bytes_with_len(op.as_bytes())
        .u32(u32::from(v))
        .raw(&params.0)
        .u64(seed)
        .u8(u8::from(enabled))
        .finish()
}

/// 文書のノードの（操作, バージョン）が、この登録表でどう描かれるか（docs/editing.md §8.4。M14 段 1）。レシピの読み込みのフラグ・
/// 事前チェックが使う。
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum OpStatus {
    /// 今のバージョン。
    Current,
    /// 実装のない古いバージョンで、今のバージョンの実装へ引数を移して描く（結果は同じ。E7）。
    Migrated { current: u16 },
    /// 結果を変えた旧バージョン（またはそこへ移す古いバージョン）の実装 `uses` で描く。今のバージョン `current` とは結果が違いうる（E6）。
    Legacy { uses: u16, current: u16 },
    /// なくした操作（カタログにない）。実装 `uses` で描く。
    Retired { uses: u16 },
}

impl OpStatus {
    /// 文書に書いたバージョン `v` のノードを描く実装のバージョン（`Registry::resolve` が選ぶもの）。
    pub fn uses(self, v: u16) -> u16 {
        match self {
            Self::Current => v,
            Self::Migrated { current } => current,
            Self::Legacy { uses, .. } | Self::Retired { uses } => uses,
        }
    }
}

/// 操作の登録表。（操作 ID, バージョン）→ 実装。旧バージョン（legacy）も入れる。
#[derive(Default)]
pub struct Registry {
    ops: BTreeMap<(&'static str, u16), Arc<dyn DynOp>>,
    current: BTreeMap<&'static str, u16>,
}

impl Registry {
    /// 空の表。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 今のバージョンの操作を足す。同じ ID の今のバージョンが 2 つある・今のバージョンより上の旧バージョンがあればエラー。
    pub fn add_current<O: Op>(&mut self) -> Result<(), String> {
        if self.versions(O::ID).iter().any(|v| *v > O::VERSION) {
            return Err(format!(
                "{} の今のバージョン {} より上の旧バージョンがあります",
                O::ID,
                O::VERSION
            ));
        }
        if self.current.insert(O::ID, O::VERSION).is_some() {
            return Err(format!("{} の今のバージョンが 2 つあります", O::ID));
        }
        self.insert::<O>()
    }

    /// 結果を変えた旧バージョンの操作を足す（新しく作れないが、作り直しに使う）。旧バージョンは今のバージョンより小さいこと（§8.4。
    /// 「今のバージョンより上なら新しすぎる」を成り立たせる）。
    pub fn add_legacy<O: Op>(&mut self) -> Result<(), String> {
        if let Some(current) = self.current_version(O::ID)
            && O::VERSION >= current
        {
            return Err(format!(
                "{} の旧バージョン {} が今のバージョン {current} より小さくありません",
                O::ID,
                O::VERSION
            ));
        }
        self.insert::<O>()
    }

    /// なくした操作の最後のバージョンを足す（カタログに出さず新しく作れないが、作り直しには使い、古いバージョンの移行先にもなる。§8.4）。
    pub fn add_retired<O: Op>(&mut self) -> Result<(), String> {
        if self.current.contains_key(O::ID) {
            return Err(format!(
                "{} は今のバージョンがあるので、なくした操作にできません",
                O::ID
            ));
        }
        self.insert::<O>()
    }

    fn insert<O: Op>(&mut self) -> Result<(), String> {
        let sig = O::signature();
        // 任意入力ポートは末尾に連続してのみ置ける（途中に挟めると接続番号の意味が曖昧になる。M20 段 1）
        let mut seen_optional = false;
        for port in sig.inputs {
            if port.optional {
                seen_optional = true;
            } else if seen_optional {
                return Err(format!(
                    "{}：任意入力ポートの後ろに必須入力ポート「{}」を置けません",
                    O::ID,
                    port.name
                ));
            }
        }
        // 入力のない操作はフレームに持ち上げられない（M20 段 1）
        if sig.lift == Lift::PerFrame && sig.inputs.is_empty() {
            return Err(format!(
                "{}：入力のない操作はフレームに持ち上げられません",
                O::ID
            ));
        }
        // 持ち上げた各フレームが書いたメタデータは、フレームの列のメタデータに戻せない
        if sig.lift == Lift::PerFrame && sig.meta == MetaAccess::Write {
            return Err(format!(
                "{}：フレームに持ち上げる操作はメタデータを書けません",
                O::ID
            ));
        }
        // 持ち上げた各フレームの値は計画の段階でないので、先に解く解析を申告できない
        if sig.lift == Lift::PerFrame && !O::NEEDS.is_empty() {
            return Err(format!(
                "{}：フレームに持ち上げる操作は解析を申告できません",
                O::ID
            ));
        }
        if self
            .ops
            .insert((O::ID, O::VERSION), Arc::new(OpEntry::<O>(PhantomData)))
            .is_some()
        {
            return Err(format!(
                "{} のバージョン {} が 2 つあります",
                O::ID,
                O::VERSION
            ));
        }
        Ok(())
    }

    /// 今のバージョンの番号。
    pub fn current_version(&self, id: &str) -> Option<u16> {
        self.current.get(id).copied()
    }

    /// その操作の、実装のあるバージョン（旧バージョンを含む）を古い順に。
    pub fn versions(&self, id: &str) -> Vec<u16> {
        self.ops
            .keys()
            .filter(|(op, _)| *op == id)
            .map(|(_, v)| *v)
            .collect()
    }

    /// その操作のそのバージョンの実装。
    #[doc(hidden)]
    pub fn get(&self, id: &str, v: u16) -> Option<Arc<dyn DynOp>> {
        self.ops
            .iter()
            .find(|((op, ver), _)| *op == id && *ver == v)
            .map(|(_, i)| i.clone())
    }

    /// ノードの（操作, バージョン, 引数）を実装に結び付ける（docs/editing.md §8.4）。
    /// - 引数はまず正規の JSON に往復させる（メモリ上の 16.0・-0.0 と、保存して読み直した 16・0 を同じ引数にする。`migrate` にもこれを渡す）。
    /// - そのバージョンの実装（今のバージョンか旧バージョン）があればそれを使う。
    /// - なければ、すぐ上の実装のあるバージョンの `migrate` で引数を移し、そのバージョンの実装で描く（旧バージョンを経由するチェーンも表せる）。
    /// - 未対応の操作・実装のある最新のバージョンより新しいバージョン・移せないバージョンはエラー（なくした操作も、実装が残っていれば作り直せる）。
    pub fn resolve(&self, op: &str, v: u16, params: &serde_json::Value) -> Result<Resolved, Issue> {
        let params = canonical_params(params)?;
        if let Some(imp) = self.get(op, v) {
            return Ok(Resolved::Direct(imp, params));
        }
        let versions = self.versions(op);
        let Some(max) = versions.iter().max().copied() else {
            return Err(Issue::error(
                IssueCode::UnknownOp,
                format!("未対応の操作です（{op}）"),
            ));
        };
        if v > max {
            return Err(Issue::error(
                IssueCode::UnknownVersion,
                format!("{op} のバージョン {v} はこのバージョンの Kura より新しい"),
            ));
        }
        let Some(imp) = versions
            .into_iter()
            .find(|ver| *ver > v)
            .and_then(|next| self.get(op, next))
        else {
            return Err(Issue::error(
                IssueCode::UnknownOp,
                format!("未対応の操作です（{op}）"),
            ));
        };
        match imp.migrate(v, params) {
            Ok(moved) => Ok(Resolved::Migrated(imp, canonical_params(&moved)?)),
            Err(why) => Err(Issue::error(
                IssueCode::UnknownVersion,
                format!("{op} のバージョン {v} を移せません: {why}"),
            )),
        }
    }

    /// 文書のノードの（操作, バージョン）がこの登録表でどう描かれるか（[`OpStatus`]。docs/editing.md §8.4）。使う実装は `resolve`
    /// と同じ（そのバージョンの実装か、すぐ上の実装のあるバージョン）。それが今のバージョンなら `Current`（バージョンも同じ）か `Migrated`、今のバージョンでなければ
    /// `Legacy`、今のバージョンがなければ `Retired`。未対応の操作は `UnknownOp`、実装のある最大のバージョンより上は `UnknownVersion`。
    /// 「移せないバージョン」（`migrate` が拒否するもの）は引数を見ないと分からないので、ここでは分からない（`resolve` が拒否する）。
    pub fn status(&self, op: &str, v: u16) -> Result<OpStatus, Issue> {
        let versions = self.versions(op);
        let Some(max) = versions.iter().max().copied() else {
            return Err(Issue::error(
                IssueCode::UnknownOp,
                format!("未対応の操作です（{op}）"),
            ));
        };
        if v > max {
            return Err(Issue::error(
                IssueCode::UnknownVersion,
                format!("{op} のバージョン {v} はこのバージョンの Kura より新しい"),
            ));
        }
        let Some(uses) = versions.into_iter().find(|ver| *ver >= v) else {
            return Err(Issue::error(
                IssueCode::UnknownOp,
                format!("未対応の操作です（{op}）"),
            ));
        };
        Ok(match self.current_version(op) {
            None => OpStatus::Retired { uses },
            Some(current) if uses == current && v == current => OpStatus::Current,
            Some(current) if uses == current => OpStatus::Migrated { current },
            Some(current) => OpStatus::Legacy { uses, current },
        })
    }

    /// `resolve` が（操作, バージョン）に使う実装：そのバージョンの実装か、なければすぐ上の実装のあるバージョンのもの（引数は移さない）。
    fn implementation(&self, op: &str, v: u16) -> Option<Arc<dyn DynOp>> {
        self.get(op, v).or_else(|| {
            let next = self.versions(op).into_iter().find(|ver| *ver > v)?;
            self.get(op, next)
        })
    }

    /// 追記だけの配列の引数の名前（[`ParamSchema::append_field`]。段 10）。`resolve` が使う実装の記述から引く
    /// （セッションと実行器が同じ記述で引数の指紋を求めるため）。未対応の操作・新しすぎるバージョンは None。
    pub fn append_field(&self, op: &str, v: u16) -> Option<&'static str> {
        self.implementation(op, v)?.schema().append_field()
    }

    /// 文書のノードのキー（[`node_key`]。引数の指紋は、文書に書いた引数の正規の形を `resolve` が使う実装の記述で
    /// [`params_digest`] にしたもの）。セッション（`session`）と実行器のキーの基準。未対応の操作は記述なしで求める。
    pub fn doc_node_key(&self, node: &crate::doc::Node) -> Result<Digest, EngineError> {
        let canonical = canonical_params(&node.params)
            .map_err(|i| EngineError::Invalid(Issues::one(i.at(node.id))))?;
        let schema = self
            .implementation(&node.op, node.v)
            .map(|imp| imp.schema())
            .unwrap_or_default();
        let params = params_digest(&schema, &canonical)?;
        Ok(node_key(&node.op, node.v, &params, node.seed, node.enabled))
    }

    /// 今のバージョンの操作。
    pub fn current(&self) -> Vec<Arc<dyn DynOp>> {
        self.ops
            .iter()
            .filter(|((id, v), _)| self.current.get(id) == Some(v))
            .map(|(_, i)| i.clone())
            .collect()
    }

    /// すべての実装（旧バージョンを含む）。
    pub fn all(&self) -> Vec<Arc<dyn DynOp>> {
        self.ops.values().cloned().collect()
    }

    /// UI のカタログ（今のバージョンだけ）。
    pub fn catalog(&self) -> Vec<OpDescriptor> {
        self.current()
            .iter()
            .map(|op| OpDescriptor {
                id: op.id(),
                version: op.version(),
                signature: op.signature(),
                schema: op.schema(),
                migrated: (1..op.version())
                    .filter(|v| {
                        matches!(
                            self.status(op.id(), *v),
                            Ok(OpStatus::Migrated { current }) if current == op.version()
                        )
                    })
                    .collect(),
            })
            .collect()
    }
}

/// 引数の記述を短く書く補助（詳細でなく・いつも出し・元によらず（`Origin::Free`）・結び付けられない）。
pub fn spec(
    key: &'static str,
    kind: ParamKind,
    unit: Unit,
    default: serde_json::Value,
) -> ParamSpec {
    ParamSpec {
        key,
        kind,
        unit,
        default,
        advanced: false,
        hidden: false,
        visible: None,
        origin: Origin::Free,
        binds: &[],
    }
}

/// 推論の補助：入力の数と種類を確認する（持ち上げは呼ぶ側が済ませている）。
/// 末尾の任意入力ポート（`PortSpec.optional`）は省略できる（M20 段 1）。
pub fn expect_inputs(inputs: &[Shape], sig: &Signature) -> Result<(), Issues> {
    let required = sig.inputs.iter().filter(|p| !p.optional).count();
    let max = sig.inputs.len();
    if inputs.len() < required || inputs.len() > max {
        let want = if required == max {
            format!("{max} 個")
        } else {
            format!("{required}〜{max} 個")
        };
        return Err(Issues::one(Issue::error(
            IssueCode::BadInput,
            format!("入力の数が違います（{want}のはずが {} 個）", inputs.len()),
        )));
    }
    for (shape, port) in inputs.iter().zip(sig.inputs) {
        if !port.accepts.contains(&shape.kind()) {
            return Err(Issues::one(Issue::error(
                IssueCode::BadInput,
                format!("入力「{}」に {:?} は使えません", port.name, shape.kind()),
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    fn strokes_schema(fields: usize) -> ParamSchema {
        let mut params = vec![spec(
            "size",
            ParamKind::Int {
                min: 1,
                max: 255,
                step: 1,
            },
            Unit::Px,
            serde_json::json!(1),
        )];
        for k in ["actions", "more"].into_iter().take(fields) {
            params.push(spec(
                k,
                ParamKind::Strokes,
                Unit::None,
                serde_json::json!([]),
            ));
        }
        ParamSchema { params }
    }

    /// ノードのキーは、操作・バージョン・引数・シード・有効かのどれを変えても変わる。
    #[test]
    fn node_key_covers_every_part() {
        let p = append_chain_start();
        let q = append_chain(p, &serde_json::json!(1)).unwrap();
        let base = node_key("image.crop", 1, &p, 7, true);
        assert_eq!(base, node_key("image.crop", 1, &p, 7, true));
        for other in [
            node_key("image.flip", 1, &p, 7, true),
            node_key("image.crop", 2, &p, 7, true),
            node_key("image.crop", 1, &q, 7, true),
            node_key("image.crop", 1, &p, 8, true),
            node_key("image.crop", 1, &p, 7, false),
        ] {
            assert_ne!(base, other);
        }
    }

    /// 追記だけの配列の名前は、Strokes がちょうど 1 つのときだけ。
    #[test]
    fn append_field_needs_exactly_one_strokes() {
        assert_eq!(strokes_schema(0).append_field(), None);
        assert_eq!(strokes_schema(1).append_field(), Some("actions"));
        assert_eq!(strokes_schema(2).append_field(), None);
    }

    /// 引数の指紋：追記を連鎖で足しても全体から求めたものと同じ。要素・ほかの項目・要素の数で変わり、キーの順と空白では
    /// 変わらない。追記の配列のない引数も、同じ JSON なら同じ。
    #[test]
    fn params_digest_chains_appended_items() {
        let schema = strokes_schema(1);
        let items: Vec<serde_json::Value> = (0..5)
            .map(|i| serde_json::json!({"tool": "pen", "points": [[i, i + 1]], "color": i}))
            .collect();
        let full = |n: usize, size: i64| {
            let p = serde_json::json!({"size": size, "actions": items[..n].to_vec()});
            params_digest(&schema, &canonical_params(&p).unwrap()).unwrap()
        };
        let mut chain = append_chain_start();
        for (n, item) in items.iter().enumerate() {
            chain = append_chain(chain, item).unwrap();
            let p = serde_json::json!({"size": 3, "actions": []});
            let stepped = params_digest_with_chain(
                &canonical_params(&p).unwrap(),
                "actions",
                chain,
                n as u64 + 1,
            )
            .unwrap();
            assert_eq!(stepped, full(n + 1, 3), "{n}");
        }
        assert_ne!(full(5, 3), full(4, 3));
        assert_ne!(full(5, 3), full(5, 4));
        assert_ne!(full(0, 3), full(1, 3));
        let mut changed = items.clone();
        changed[2] = serde_json::json!({"tool": "pen", "points": [[9, 9]], "color": 2});
        let p = serde_json::json!({"size": 3, "actions": changed});
        assert_ne!(
            params_digest(&schema, &canonical_params(&p).unwrap()).unwrap(),
            full(5, 3)
        );
        let reordered: serde_json::Value =
            serde_json::from_str(r#"{ "actions": [], "size": 3 }"#).unwrap();
        assert_eq!(
            params_digest(&schema, &canonical_params(&reordered).unwrap()).unwrap(),
            full(0, 3)
        );
        let plain = strokes_schema(0);
        let a = serde_json::json!({"size": 3, "x": [1, 2]});
        let b: serde_json::Value = serde_json::from_str(r#"{"x":[1,2],"size":3}"#).unwrap();
        assert_eq!(
            params_digest(&plain, &canonical_params(&a).unwrap()).unwrap(),
            params_digest(&plain, &canonical_params(&b).unwrap()).unwrap()
        );
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct P {
        x: i64,
    }

    impl OpParams for P {
        fn schema() -> ParamSchema {
            ParamSchema {
                params: vec![spec(
                    "x",
                    ParamKind::Int {
                        min: 0,
                        max: 10,
                        step: 1,
                    },
                    Unit::None,
                    serde_json::json!(0),
                )],
            }
        }
    }

    const SIG: Signature = Signature {
        inputs: &[PortSpec {
            name: "image",
            accepts: &[ValueKind::Image],
            optional: false,
        }],
        lift: Lift::None,
        numeric: Numeric::Exact,
        meta: MetaAccess::Map,
    };

    macro_rules! dummy {
        ($name:ident, $v:expr, $from:expr) => {
            struct $name;
            impl Op for $name {
                const ID: &'static str = "test.dummy";
                const VERSION: u16 = $v;
                type Params = P;
                fn signature() -> Signature {
                    SIG
                }
                fn infer(_: &P, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
                    Ok(Inferred { shape: inputs[0], space: SpaceMap::Identity, time: TimeMap::Identity, cost: 0 })
                }
                fn apply(_: &P, inputs: &[&Value], _: &mut ApplyCx<'_>) -> Result<Applied, EngineError> {
                    Ok(Applied::value(inputs[0].clone()))
                }
                fn migrate(from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String> {
                    if from == $from { Ok(serde_json::json!({ "x": raw.get("old").and_then(|v| v.as_i64()).unwrap_or(0) })) } else { Err("移せない".into()) }
                }
                fn examples() -> Vec<Example<P>> {
                    Vec::new()
                }
            }
        };
    }

    // v1 は実装を消して v2 へ移す。v2 は結果を変えたので旧バージョンに残す。v3 が今のバージョン（v2 からは移せない）
    dummy!(V2, 2, 1);
    dummy!(V3, 3, 0);

    fn table() -> Registry {
        let mut r = Registry::empty();
        r.add_current::<V3>().unwrap();
        r.add_legacy::<V2>().unwrap();
        r
    }

    #[test]
    fn migration_goes_to_the_next_implemented_version_even_if_legacy() {
        let r = table();
        match r.resolve("test.dummy", 1, &serde_json::json!({ "old": 4 })) {
            Ok(Resolved::Migrated(imp, moved)) => {
                assert_eq!(imp.version(), 2);
                assert_eq!(moved, serde_json::json!({ "x": 4 }));
            }
            _ => panic!("v1 は v2（旧バージョン）へ移るはず"),
        }
        assert!(
            matches!(r.resolve("test.dummy", 2, &serde_json::json!({})), Ok(Resolved::Direct(i, _)) if i.version() == 2)
        );
        assert!(
            matches!(r.resolve("test.dummy", 3, &serde_json::json!({})), Ok(Resolved::Direct(i, _)) if i.version() == 3)
        );
        assert!(
            matches!(r.resolve("test.dummy", 4, &serde_json::json!({})), Err(i) if i.code == IssueCode::UnknownVersion)
        );
        assert!(
            matches!(r.resolve("test.dummy", 0, &serde_json::json!({})), Err(i) if i.code == IssueCode::UnknownVersion)
        );
        assert!(
            matches!(r.resolve("test.none", 1, &serde_json::json!({})), Err(i) if i.code == IssueCode::UnknownOp)
        );
    }

    /// なくした操作：今のバージョンを外しても、なくしたバージョン（v3）と移行（v1 → v2 旧バージョン）で作り直せる。カタログには出ない。
    #[test]
    fn retired_ops_still_replay() {
        let mut r = Registry::empty();
        r.add_retired::<V3>().unwrap();
        r.add_legacy::<V2>().unwrap();
        assert!(r.catalog().iter().all(|d| d.id != "test.dummy"));
        assert!(
            matches!(r.resolve("test.dummy", 3, &serde_json::json!({ "x": 1 })), Ok(Resolved::Direct(i, _)) if i.version() == 3)
        );
        assert!(
            matches!(r.resolve("test.dummy", 1, &serde_json::json!({ "old": 2 })), Ok(Resolved::Migrated(i, _)) if i.version() == 2)
        );
        assert!(
            matches!(r.resolve("test.dummy", 4, &serde_json::json!({})), Err(i) if i.code == IssueCode::UnknownVersion)
        );
        let mut both = Registry::empty();
        both.add_current::<V3>().unwrap();
        assert!(both.add_retired::<V3>().is_err());
    }

    /// 引数は正規の形に往復してから移行に渡る（16.0 と 16 で同じ結果）。
    #[test]
    fn params_are_canonical_before_migration() {
        let r = table();
        let a = r.resolve("test.dummy", 1, &serde_json::json!({ "old": 4.0 }));
        let b = r.resolve("test.dummy", 1, &serde_json::json!({ "old": 4 }));
        match (a, b) {
            (Ok(Resolved::Migrated(_, x)), Ok(Resolved::Migrated(_, y))) => {
                assert_eq!(x, y);
                assert_eq!(x, serde_json::json!({ "x": 4 }));
            }
            _ => panic!(),
        }
    }

    struct Bad;
    impl Op for Bad {
        const ID: &'static str = "test.bad";
        const VERSION: u16 = 1;
        type Params = P;
        fn signature() -> Signature {
            Signature {
                lift: Lift::PerFrame,
                meta: MetaAccess::Write,
                ..SIG
            }
        }
        fn infer(_: &P, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
            Ok(Inferred {
                shape: inputs[0],
                space: SpaceMap::Identity,
                time: TimeMap::Identity,
                cost: 0,
            })
        }
        fn apply(_: &P, inputs: &[&Value], _: &mut ApplyCx<'_>) -> Result<Applied, EngineError> {
            Ok(Applied::value(inputs[0].clone()))
        }
        fn examples() -> Vec<Example<P>> {
            Vec::new()
        }
    }

    /// 旧バージョンを見分ける API（E52 の単体の側）：今のバージョン・実装を消して今のバージョンへ移すバージョン・旧バージョン・旧バージョンへ移す古いバージョン・退役したバージョン・
    /// 未対応の操作・新しすぎるバージョン。使う実装のバージョンは `resolve` が選ぶものと同じ。
    #[test]
    fn status_tells_how_each_version_is_drawn() {
        let r = table();
        assert_eq!(r.status("test.dummy", 3), Ok(OpStatus::Current));
        assert_eq!(
            r.status("test.dummy", 2),
            Ok(OpStatus::Legacy {
                uses: 2,
                current: 3
            })
        );
        // v1 は実装がなく、旧バージョン v2 へ移す
        assert_eq!(
            r.status("test.dummy", 1),
            Ok(OpStatus::Legacy {
                uses: 2,
                current: 3
            })
        );
        // 移せないバージョン（v2 の migrate が v0 を拒否する）は引数を見ないと分からないので、使う実装のバージョンだけを返す
        assert_eq!(
            r.status("test.dummy", 0),
            Ok(OpStatus::Legacy {
                uses: 2,
                current: 3
            })
        );
        assert!(matches!(r.status("test.dummy", 4), Err(i) if i.code == IssueCode::UnknownVersion));
        assert!(matches!(r.status("test.none", 1), Err(i) if i.code == IssueCode::UnknownOp));
        // 旧バージョンがなければ、古いバージョンは今のバージョンへ移す（結果は同じ）
        let mut only = Registry::empty();
        only.add_current::<V3>().unwrap();
        assert_eq!(
            only.status("test.dummy", 1),
            Ok(OpStatus::Migrated { current: 3 })
        );
        assert_eq!(
            only.status("test.dummy", 2),
            Ok(OpStatus::Migrated { current: 3 })
        );
        assert_eq!(only.status("test.dummy", 3), Ok(OpStatus::Current));
        // 退役した操作：今のバージョンがない
        let mut gone = Registry::empty();
        gone.add_retired::<V3>().unwrap();
        gone.add_legacy::<V2>().unwrap();
        assert_eq!(
            gone.status("test.dummy", 3),
            Ok(OpStatus::Retired { uses: 3 })
        );
        assert_eq!(
            gone.status("test.dummy", 2),
            Ok(OpStatus::Retired { uses: 2 })
        );
        assert_eq!(
            gone.status("test.dummy", 1),
            Ok(OpStatus::Retired { uses: 2 })
        );
        assert!(
            matches!(gone.status("test.dummy", 4), Err(i) if i.code == IssueCode::UnknownVersion)
        );
        // 使う実装のバージョンは resolve と同じ
        for reg in [&r, &only, &gone] {
            for v in 0..=5u16 {
                let resolved = match reg.resolve("test.dummy", v, &serde_json::json!({ "old": 1 }))
                {
                    Ok(Resolved::Direct(i, _) | Resolved::Migrated(i, _)) => Some(i.version()),
                    Err(_) => None,
                };
                let status = reg.status("test.dummy", v);
                if let Some(used) = resolved {
                    assert_eq!(status.clone().map(|s| s.uses(v)), Ok(used), "v{v}");
                }
                if status.is_err() {
                    assert!(resolved.is_none(), "v{v}");
                }
            }
        }
        // JSON の形（取り込みの画面とレシピのフラグ）
        assert_eq!(
            serde_json::to_value([
                OpStatus::Current,
                OpStatus::Migrated { current: 3 },
                OpStatus::Legacy {
                    uses: 2,
                    current: 3
                },
                OpStatus::Retired { uses: 4 },
            ])
            .unwrap(),
            serde_json::json!([
                { "type": "current" },
                { "type": "migrated", "current": 3 },
                { "type": "legacy", "uses": 2, "current": 3 },
                { "type": "retired", "uses": 4 },
            ])
        );
    }

    /// 同じ ID の旧バージョンは今のバージョンより小さい（どちらの順に足しても拒否する）。これで「今のバージョンより上なら新しすぎる」が成り立つ。
    #[test]
    fn legacy_versions_must_be_below_the_current_one() {
        let mut r = Registry::empty();
        r.add_current::<V2>().unwrap();
        assert!(r.add_legacy::<V3>().is_err());
        let mut r = Registry::empty();
        r.add_legacy::<V3>().unwrap();
        assert!(r.add_current::<V2>().is_err());
        // 下の旧バージョンは足せる
        let mut r = Registry::empty();
        r.add_current::<V3>().unwrap();
        assert!(r.add_legacy::<V2>().is_ok());
    }

    #[test]
    fn registration_rejects_duplicates_and_bad_signatures() {
        let mut r = table();
        assert!(r.add_current::<V3>().is_err());
        assert!(r.add_legacy::<V2>().is_err());
        assert!(Registry::empty().add_current::<Bad>().is_err());
        assert!(crate::ops::registry().is_ok());
    }

    #[test]
    fn strict_validation_rejects_unknown_keys_types_and_steps() {
        let schema = ParamSchema {
            params: vec![
                spec(
                    "bits",
                    ParamKind::Int {
                        min: 8,
                        max: 32,
                        step: 8,
                    },
                    Unit::None,
                    serde_json::json!(16),
                ),
                spec(
                    "float",
                    ParamKind::Bool,
                    Unit::None,
                    serde_json::json!(false),
                ),
                spec(
                    "mode",
                    ParamKind::Enum {
                        values: &["a", "b"],
                    },
                    Unit::None,
                    serde_json::json!("a"),
                ),
            ],
        };
        assert!(schema.validate(&serde_json::json!({})).is_empty());
        assert!(
            schema
                .validate(&serde_json::json!({ "bits": 24, "float": true, "mode": "b" }))
                .is_empty()
        );
        for bad in [
            serde_json::json!({ "bits": 12 }),
            serde_json::json!({ "bits": "24" }),
            serde_json::json!({ "bits": 24.0 }),
            serde_json::json!({ "float": "true" }),
            serde_json::json!({ "mode": "c" }),
            serde_json::json!({ "mdoe": "a" }),
            serde_json::json!([1]),
        ] {
            assert!(schema.validate(&bad).has_errors(), "{bad}");
        }
    }

    #[test]
    fn coordinates_out_of_range_are_rejected() {
        let schema = ParamSchema {
            params: vec![spec(
                "rect",
                ParamKind::Rect,
                Unit::Px,
                serde_json::json!({}),
            )],
        };
        let ok = serde_json::json!({ "rect": { "x": -5, "y": 2, "w": 3, "h": 4 } });
        let far = serde_json::json!({ "rect": { "x": i64::MAX, "y": 0, "w": 1, "h": 1 } });
        let wide =
            serde_json::json!({ "rect": { "x": 0, "y": 0, "w": u64::from(u32::MAX), "h": 1 } });
        assert!(schema.check_ranges(&ok).is_empty());
        assert!(schema.check_ranges(&far).has_errors());
        assert!(schema.check_ranges(&wide).has_errors());
    }

    /// `spec` の既定は元によらず（free）・結び付けられない（空）。`ratio`・`source`・`binds` はその項目だけを変え、
    /// 続けて呼ぶと後のものになる。
    #[test]
    fn spec_defaults_to_free_without_binds_and_builders_set_one_field() {
        let base = spec("grid", ParamKind::Grid, Unit::Px, serde_json::json!(null));
        assert_eq!(base.origin, Origin::Free);
        assert!(base.binds.is_empty());
        assert!(!base.advanced && !base.hidden && base.visible.is_none());
        let adv_hid = base.clone().advanced().hidden();
        assert!(adv_hid.advanced && adv_hid.hidden);
        assert_eq!(
            ParamSpec {
                advanced: false,
                hidden: false,
                ..adv_hid
            },
            base
        );

        let ratio = base.clone().ratio();
        assert_eq!(ratio.origin, Origin::Ratio);
        assert_eq!(
            ParamSpec {
                origin: Origin::Free,
                ..ratio.clone()
            },
            base
        );
        let source = base.clone().source();
        assert_eq!(source.origin, Origin::Source);
        assert!(source.binds.is_empty());
        assert_eq!(base.clone().ratio().source().origin, Origin::Source);
        assert_eq!(base.clone().source().ratio().origin, Origin::Ratio);

        let bound = base
            .clone()
            .source()
            .binds(&[BindKind::Grid, BindKind::FrameMs]);
        assert_eq!(bound.origin, Origin::Source);
        assert_eq!(bound.binds, &[BindKind::Grid, BindKind::FrameMs]);
        assert_eq!(
            ParamSpec {
                binds: &[],
                ..bound.clone()
            },
            source
        );
        // 置き換え（足さない）
        assert_eq!(
            bound.clone().binds(&[BindKind::Time]).binds,
            &[BindKind::Time]
        );
        assert!(bound.binds(&[]).binds.is_empty());
        // 表示の条件と組み合わせても互いに消さない
        let both = base.when("mode", &["a"]).ratio().binds(&[BindKind::Loop]);
        assert_eq!(
            both.visible,
            Some(Visible {
                key: "mode",
                values: &["a"]
            })
        );
        assert_eq!(both.origin, Origin::Ratio);
        assert_eq!(both.binds, &[BindKind::Loop]);
    }

    /// 名前で引数の記述を引ける（ないなら None。同じ名前は先のもの）。
    #[test]
    fn schema_finds_params_by_key() {
        let schema = ParamSchema {
            params: vec![
                spec("a", ParamKind::Bool, Unit::None, serde_json::json!(false)),
                spec(
                    "b",
                    ParamKind::Margin,
                    Unit::Px,
                    serde_json::json!({"px": 0}),
                )
                .ratio(),
            ],
        };
        assert_eq!(
            schema.param("a").map(|p| p.kind.clone()),
            Some(ParamKind::Bool)
        );
        assert_eq!(schema.param("b").map(|p| p.origin), Some(Origin::Ratio));
        assert!(schema.param("c").is_none());
        assert!(schema.param("").is_none());
        assert!(ParamSchema::default().param("a").is_none());
    }

    /// 余白の px は ±2^31 の中だけ（比・未知の形・null は型の読みに任せる）。キャンバスの長さは操作の検証で見る。
    #[test]
    fn margin_px_out_of_range_is_rejected() {
        let schema = ParamSchema {
            params: vec![
                spec(
                    "top",
                    ParamKind::Margin,
                    Unit::Px,
                    serde_json::json!({"px": 0}),
                ),
                spec(
                    "width",
                    ParamKind::CanvasLength,
                    Unit::Px,
                    serde_json::json!("keep"),
                ),
            ],
        };
        let limit = crate::geom::COORD_LIMIT;
        for ok in [
            serde_json::json!({}),
            serde_json::json!({ "top": { "px": 0 } }),
            serde_json::json!({ "top": { "px": -2 } }),
            serde_json::json!({ "top": { "px": limit } }),
            serde_json::json!({ "top": { "px": -limit } }),
            serde_json::json!({ "top": { "scale": { "num": 1, "den": 2 } } }),
            serde_json::json!({ "top": { "scale": { "num": u64::MAX, "den": 0 } } }),
            serde_json::json!({ "top": { "px": 1.5 } }),
            serde_json::json!({ "top": { "px": "3" } }),
            serde_json::json!({ "top": null }),
            serde_json::json!({ "top": "px" }),
            serde_json::json!({ "width": { "px": u64::MAX } }),
            serde_json::json!({ "width": { "multipleOf": 0 } }),
        ] {
            assert!(schema.check_ranges(&ok).is_empty(), "{ok}");
        }
        for bad in [
            serde_json::json!({ "top": { "px": limit + 1 } }),
            serde_json::json!({ "top": { "px": -limit - 1 } }),
            serde_json::json!({ "top": { "px": i64::MAX } }),
            serde_json::json!({ "top": { "px": i64::MIN } }),
            serde_json::json!({ "top": { "px": u64::MAX } }),
        ] {
            let issues = schema.check_ranges(&bad);
            assert!(issues.has_errors(), "{bad}");
            assert!(
                issues.0.len() == 1
                    && issues
                        .0
                        .iter()
                        .all(|i| i.code == IssueCode::OutOfRange
                            && i.param.as_deref() == Some("top")),
                "{bad}"
            );
        }
    }

    /// コンプレッサーの比（M18 段 2）：範囲の中の有限の数か "inf" だけを通し、型の確認は数と文字列。記述の JSON は
    /// `{"type": "compressionRatio", min, max, step}`。
    #[test]
    fn compression_ratio_is_a_number_in_range_or_inf() {
        let schema = ParamSchema {
            params: vec![spec(
                "ratio",
                ParamKind::CompressionRatio {
                    min: 1.0,
                    max: 100.0,
                    step: 0.1,
                },
                Unit::Times,
                serde_json::json!(4.0),
            )],
        };
        for ok in [
            serde_json::json!({}),
            serde_json::json!({ "ratio": 1 }),
            serde_json::json!({ "ratio": 4.5 }),
            serde_json::json!({ "ratio": 100.0 }),
            serde_json::json!({ "ratio": "inf" }),
            // 型の違いは serde の読みに任せる（validate の型の確認で拒否する）
            serde_json::json!({ "ratio": true }),
        ] {
            assert!(schema.check_ranges(&ok).is_empty(), "{ok}");
        }
        for bad in [
            serde_json::json!({ "ratio": 0.99 }),
            serde_json::json!({ "ratio": 100.01 }),
            serde_json::json!({ "ratio": -4 }),
            serde_json::json!({ "ratio": "Inf" }),
            serde_json::json!({ "ratio": "infinity" }),
            serde_json::json!({ "ratio": "" }),
        ] {
            let issues = schema.check_ranges(&bad);
            assert!(
                issues.0.len() == 1
                    && issues.0[0].code == IssueCode::OutOfRange
                    && issues.0[0].param.as_deref() == Some("ratio"),
                "{bad}"
            );
        }
        assert!(
            schema
                .validate(&serde_json::json!({ "ratio": "inf" }))
                .is_empty()
        );
        assert!(
            schema
                .validate(&serde_json::json!({ "ratio": 2 }))
                .is_empty()
        );
        for wrong in [
            serde_json::json!({ "ratio": true }),
            serde_json::json!({ "ratio": null }),
            serde_json::json!({ "ratio": [4] }),
        ] {
            assert!(
                schema
                    .validate(&wrong)
                    .0
                    .iter()
                    .any(|i| i.code == IssueCode::BadParams),
                "{wrong}"
            );
        }
        assert_eq!(
            serde_json::to_value(&schema.params[0].kind).unwrap(),
            serde_json::json!({ "type": "compressionRatio", "min": 1.0, "max": 100.0, "step": 0.1 })
        );
    }

    /// 記述の JSON の形（bindings の `EDIT_OPS` に出る形）：`origin` は小文字列、`binds` は camelCase の文字列の配列、
    /// 新しい引数の種類は `{"type": "margin"}`・`{"type": "canvasLength"}`。
    #[test]
    fn descriptor_json_carries_origin_and_binds() {
        let plain = serde_json::to_value(spec(
            "columns",
            ParamKind::Int {
                min: 1,
                max: 8,
                step: 1,
            },
            Unit::None,
            serde_json::json!(8),
        ))
        .unwrap();
        assert_eq!(
            plain,
            serde_json::json!({
                "key": "columns",
                "kind": { "type": "int", "min": 1, "max": 8, "step": 1 },
                "unit": "none",
                "default": 8,
                "advanced": false,
                "hidden": false,
                "visible": null,
                "origin": "free",
                "binds": [],
            })
        );
        let marked = serde_json::to_value(
            spec(
                "loop",
                ParamKind::FrameRange,
                Unit::Samples,
                serde_json::json!(null),
            )
            .source()
            .binds(&[BindKind::Loop, BindKind::Time]),
        )
        .unwrap();
        assert_eq!(marked["origin"], "source");
        assert_eq!(marked["binds"], serde_json::json!(["loop", "time"]));
        let ratio = serde_json::to_value(
            spec("w", ParamKind::Length, Unit::Px, serde_json::json!("auto")).ratio(),
        )
        .unwrap();
        assert_eq!(ratio["origin"], "ratio");
        assert_eq!(
            serde_json::to_value([
                BindKind::Grid,
                BindKind::Pivot,
                BindKind::Loop,
                BindKind::FrameMs,
                BindKind::Time,
            ])
            .unwrap(),
            serde_json::json!(["grid", "pivot", "loop", "frameMs", "time"])
        );
        assert_eq!(
            serde_json::to_value([Origin::Free, Origin::Ratio, Origin::Source]).unwrap(),
            serde_json::json!(["free", "ratio", "source"])
        );
        assert_eq!(
            serde_json::to_value([ParamKind::Margin, ParamKind::CanvasLength]).unwrap(),
            serde_json::json!([{ "type": "margin" }, { "type": "canvasLength" }])
        );
    }

    /// 本物の登録表のすべてのバージョンの記述が `origin`・`binds` を JSON に持つ（フラグは `tests/param_origin.rs` の E53 が確認する）。
    /// 既定値の引数（文書に書く値）は記述を足しても変わらない。
    #[test]
    fn registered_descriptors_serialize_the_new_fields() {
        let registry = crate::ops::registry().unwrap();
        let mut params = 0;
        for op in registry.all() {
            let schema = op.schema();
            let json = serde_json::to_value(&schema).unwrap();
            for (spec, j) in schema.params.iter().zip(json["params"].as_array().unwrap()) {
                params += 1;
                assert!(
                    matches!(j["origin"].as_str(), Some("free" | "ratio" | "source")),
                    "{} {}",
                    op.id(),
                    spec.key
                );
                assert!(j["binds"].is_array(), "{} {}", op.id(), spec.key);
                assert_eq!(j["default"], spec.default);
            }
            assert!(
                schema
                    .defaults()
                    .as_object()
                    .unwrap()
                    .keys()
                    .all(|k| schema.param(k).is_some()),
                "{}",
                op.id()
            );
        }
        assert!(params > 0);
    }
}
