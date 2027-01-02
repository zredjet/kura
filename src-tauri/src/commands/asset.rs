//! 素材の欄・アニメのストリップ（M11。docs/architecture.md §3。ロジックは kura-core の `asset`）。
//!
//! - `item_asset_get`：解析の事実・利用者の設定・実効値・フォントと 3D の情報（DB だけを読む）。
//! - `item_asset_settings_set`：右クリックの複数の選択にも使う（画像の欄は画像だけ、試聴のループ（M13）は音声だけに付ける）。
//! - `item_anim_get`：見たものだけ、その場でストリップの PNG を作る（ジョブにしない。決定 8）。ストリップは kura:// の `/anim/{hash}/1`
//!   （`rev` が 0 でなければ `?r={rev}` を付ける）で読む。大きすぎれば `TooLarge`、混んでいれば `Busy`。
//!
//! DTO はほかの班の dto.rs の変更とぶつからないよう、このファイルに置く（名前は `Asset`・`Anim` で始める）。

use kura_core::asset::anim::{AnimError, AnimInfo, AnimTag, TagDirection, request_of};
use kura_core::asset::model::ModelServeError;
use kura_core::asset::{
    self, Alpha, AnalysisState, AssetInfo, AssetSettings, Change, GridSetting, Pivot, SettingsPatch,
};
use kura_core::time::now_ms;
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::State;

use super::blocking;
use crate::dto::ItemKindDto;
use crate::error::{AppError, AppErrorCode};
use crate::state::AppState;

// ===== 素材の欄 =====

/// 透過。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AssetAlphaDto {
    /// 透明な画素がない。
    None,
    /// 透明か不透明だけ。
    Binary,
    /// 半透明がある。
    Partial,
}

/// 解析の進み具合（DB の `items.analysis_state` と同じ綴り）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum AssetAnalysisStateDto {
    Pending,
    Ready,
    Failed,
    NotNeeded,
}

/// フレームの半開区間 [start, end)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetSpanDto {
    pub start: u64,
    pub end: u64,
}

/// 画像の事実（計測していないものは null）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetImageFactsDto {
    pub alpha: Option<AssetAlphaDto>,
    /// 1〜257（257 は 256 色を超える）。
    pub colors: Option<u32>,
    pub visible_colors: Option<u32>,
    pub pixel_kx: Option<u32>,
    pub pixel_ky: Option<u32>,
    pub pixel_lossless: Option<bool>,
    /// ドット絵の自動の判定。
    pub pixel_art: Option<bool>,
    pub pixel_rule: Option<u32>,
    pub frame_count: Option<u32>,
}

/// 音声の事実。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetAudioFactsDto {
    /// 積分ラウドネス（LUFS）。計測できなければ null で `loudnessReason`。
    pub loudness: Option<f64>,
    pub loudness_reason: Option<String>,
    /// LRA（LU）。
    pub loudness_range: Option<f64>,
    /// dBTP。
    pub true_peak: Option<f64>,
    pub sample_peak: Option<f64>,
    pub has_loop: Option<bool>,
    /// ループ点（解析のときの読み取り。試聴は /pcm の kura チャンクの値を使う）。
    pub loop_range: Option<AssetSpanDto>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
    /// 非可逆の形式は null。
    pub bits: Option<u32>,
    pub clip_runs: Option<u64>,
    /// 長さ（フレーム。解析の読み取りの記録 `kura.read` の値。今のバージョンの記録がなければ null）。素材の欄が試聴のループの
    /// 長さ超えを出す・波形のループの区間を選ぶのに使う。試聴は /pcm の kura チャンクの値を使う。
    pub frames: Option<u64>,
}

/// 解析の事実（`media_facts`）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetFactsDto {
    /// 解析できたか（false なら `errorCode`：`unsupported`・`too_large`・`decode`・`crashed`。一覧は bindings の
    /// 定数 `ANALYSIS_ERROR_CODES`）。
    pub ok: bool,
    pub error_code: Option<String>,
    /// 読んだデコーダ（形式だけで決めたときは null）。
    pub decoder: Option<String>,
    pub facts_version: i64,
    pub analyzed_at: i64,
    pub image: AssetImageFactsDto,
    pub audio: AssetAudioFactsDto,
}

/// スプライトシートの格子（`count` は使うコマの数。null はすべて）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetGridDto {
    pub cell_w: u32,
    pub cell_h: u32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub gap_x: u32,
    pub gap_y: u32,
    pub count: Option<u32>,
}

impl From<GridSetting> for AssetGridDto {
    fn from(g: GridSetting) -> Self {
        Self {
            cell_w: g.cell_w,
            cell_h: g.cell_h,
            offset_x: g.offset_x,
            offset_y: g.offset_y,
            gap_x: g.gap_x,
            gap_y: g.gap_y,
            count: g.count,
        }
    }
}

impl From<AssetGridDto> for GridSetting {
    fn from(g: AssetGridDto) -> Self {
        Self {
            cell_w: g.cell_w,
            cell_h: g.cell_h,
            offset_x: g.offset_x,
            offset_y: g.offset_y,
            gap_x: g.gap_x,
            gap_y: g.gap_y,
            count: g.count,
        }
    }
}

/// ピボット（画素の座標）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetPivotDto {
    pub x: f64,
    pub y: f64,
}

/// 利用者の設定（null は自動・設定なし）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetSettingsDto {
    /// ドット絵として表示（null は自動）。
    pub pixel_art: Option<bool>,
    pub pixel_scale: Option<u32>,
    pub grid: Option<AssetGridDto>,
    /// 格子のアニメのコマの長さ（ms）。
    pub frame_ms: Option<u32>,
    pub pivot: Option<AssetPivotDto>,
    /// 試聴のループ（音声だけ。ファイルは変えない。M13）。試聴と波形のループの区間は、これが長さに収まればこれ、
    /// なければファイルのループ点。
    pub loop_range: Option<AssetSpanDto>,
    pub anim_tag: Option<String>,
    pub updated_at: Option<i64>,
}

/// 解析の格子の推定（`image.sprite_grid` の最良の候補。格子のシートの「推定を使う」が入力欄をこれで埋める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetGridEstimateDto {
    /// 推定の格子（`count` は内容のあるセルの数。すべてのセルに内容があれば null＝すべて）。
    pub grid: AssetGridDto,
    pub cols: u32,
    pub rows: u32,
    /// 内容のあるセルの数。
    pub filled: u32,
}

/// 実効値（表示と検索の値）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetEffectiveDto {
    /// ドット絵として表示するか（設定 ?? 自動の判定 ?? 偽）。
    pub pixel_art: bool,
    /// アニメとして回せるか（コマが 2 つ以上か、格子がある）。
    pub animated: bool,
    /// コマの数（格子があればストリップで使う数）。
    pub frame_count: Option<u32>,
}

/// フォントの情報。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetFontDto {
    pub family: Option<String>,
    pub style: Option<String>,
    pub full_name: Option<String>,
    pub postscript_name: Option<String>,
    pub glyphs: Option<u32>,
    pub faces: Option<u32>,
    pub variable: Option<bool>,
    /// 形式（`ttf`・`otf`・`ttc`・`woff`・`woff2`）。
    pub format: Option<String>,
}

/// 3D モデルの情報。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetModelDto {
    pub vertices: Option<u64>,
    pub triangles: Option<u64>,
    pub materials: Option<u32>,
    pub textures: Option<u32>,
    pub meshes: Option<u32>,
    /// 大きさ（範囲の max − min。x・y・z の順。glb の単位はメートル）。
    pub size: Option<[f64; 3]>,
    /// 描けない理由（必須の Draco・meshopt・未知の拡張の名前、`skin`）。空なら描ける。
    pub unsupported: Vec<String>,
}

/// 素材の欄の内容。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AssetDto {
    pub item_id: i64,
    pub hash: String,
    pub kind: ItemKindDto,
    pub ext: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub analysis_state: AssetAnalysisStateDto,
    /// 解析の事実（まだなければ null）。
    pub facts: Option<AssetFactsDto>,
    pub settings: AssetSettingsDto,
    pub effective: AssetEffectiveDto,
    /// 解析の格子の推定（今のエンジンのバージョンの結果で候補があるときだけ。自動では適用しない）。
    pub grid_estimate: Option<AssetGridEstimateDto>,
    /// フォントのときだけ。
    pub font: Option<AssetFontDto>,
    /// 3D のときだけ。
    pub model: Option<AssetModelDto>,
}

fn span((start, end): (u64, u64)) -> AssetSpanDto {
    AssetSpanDto { start, end }
}

fn settings_dto(s: AssetSettings) -> AssetSettingsDto {
    AssetSettingsDto {
        pixel_art: s.pixel_art,
        pixel_scale: s.pixel_scale,
        grid: s.grid.map(Into::into),
        frame_ms: s.frame_ms,
        pivot: s.pivot.map(|p| AssetPivotDto { x: p.x, y: p.y }),
        loop_range: s.loop_range.map(span),
        anim_tag: s.anim_tag,
        updated_at: s.updated_at,
    }
}

impl From<AssetInfo> for AssetDto {
    fn from(a: AssetInfo) -> Self {
        Self {
            item_id: a.item_id,
            hash: a.hash,
            kind: a.kind.into(),
            ext: a.ext,
            width: a.width,
            height: a.height,
            analysis_state: match a.analysis_state {
                AnalysisState::Pending => AssetAnalysisStateDto::Pending,
                AnalysisState::Ready => AssetAnalysisStateDto::Ready,
                AnalysisState::Failed => AssetAnalysisStateDto::Failed,
                AnalysisState::NotNeeded => AssetAnalysisStateDto::NotNeeded,
            },
            facts: a.facts.map(|f| AssetFactsDto {
                ok: f.ok,
                error_code: f.error_code,
                decoder: f.decoder,
                facts_version: f.facts_v,
                analyzed_at: f.analyzed_at,
                image: AssetImageFactsDto {
                    alpha: f.image.alpha.map(|a| match a {
                        Alpha::None => AssetAlphaDto::None,
                        Alpha::Binary => AssetAlphaDto::Binary,
                        Alpha::Partial => AssetAlphaDto::Partial,
                    }),
                    colors: f.image.colors,
                    visible_colors: f.image.visible_colors,
                    pixel_kx: f.image.pixel_kx,
                    pixel_ky: f.image.pixel_ky,
                    pixel_lossless: f.image.pixel_lossless,
                    pixel_art: f.image.pixel_art,
                    pixel_rule: f.image.pixel_rule,
                    frame_count: f.image.frame_count,
                },
                audio: AssetAudioFactsDto {
                    loudness: f.audio.loudness,
                    loudness_reason: f.audio.loudness_reason,
                    loudness_range: f.audio.loudness_range,
                    true_peak: f.audio.true_peak,
                    sample_peak: f.audio.sample_peak,
                    has_loop: f.audio.has_loop,
                    loop_range: f.audio.loop_range.map(span),
                    sample_rate: f.audio.sample_rate,
                    channels: f.audio.channels,
                    bits: f.audio.bits,
                    clip_runs: f.audio.clip_runs,
                    frames: f.audio.frames,
                },
            }),
            settings: settings_dto(a.settings),
            effective: AssetEffectiveDto {
                pixel_art: a.effective.pixel_art,
                animated: a.effective.animated,
                frame_count: a.effective.frame_count,
            },
            grid_estimate: a.grid_estimate.map(|e| AssetGridEstimateDto {
                grid: e.grid.into(),
                cols: e.cols,
                rows: e.rows,
                filled: e.filled,
            }),
            font: a.font.map(|f| AssetFontDto {
                family: f.family,
                style: f.style,
                full_name: f.full_name,
                postscript_name: f.postscript_name,
                glyphs: f.glyphs,
                faces: f.faces,
                variable: f.variable,
                format: f.format,
            }),
            model: a.model.map(|m| AssetModelDto {
                vertices: m.vertices,
                triangles: m.triangles,
                materials: m.materials,
                textures: m.textures,
                meshes: m.meshes,
                size: m.size,
                unsupported: m.unsupported,
            }),
        }
    }
}

/// 「ドット絵として表示」の 3 択。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AssetChoiceDto {
    Auto,
    Yes,
    No,
}

/// 格子の変え方（`"clear"` か `{ set: … }`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AssetGridChangeDto {
    Clear,
    Set(AssetGridDto),
}

/// ピボットの変え方（`"clear"` か `{ set: … }`）。
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AssetPivotChangeDto {
    Clear,
    Set(AssetPivotDto),
}

/// 試聴のループの変え方（`"clear"` か `{ set: { start, end } }`。M13）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AssetLoopChangeDto {
    Clear,
    Set(AssetSpanDto),
}

/// 素材の設定の変更（省いた項目は変えない）。数の 0 と文字の空は「自動に戻す」。
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct AssetSettingsPatchDto {
    /// ドット絵として表示（自動・はい・いいえ）。
    pub pixel_art: Option<AssetChoiceDto>,
    /// 倍率（1〜64。0 は自動）。
    pub pixel_scale: Option<u32>,
    pub grid: Option<AssetGridChangeDto>,
    /// 格子のアニメのコマの長さ（ms。0 は自動 = ファイルの長さか 100ms）。
    pub frame_ms: Option<u32>,
    pub pivot: Option<AssetPivotChangeDto>,
    /// 再生するタグ（空文字は自動）。
    pub anim_tag: Option<String>,
    /// 試聴のループ（音声だけ。始め < 終わり、長さが分かっていれば終わり ≤ 長さ）。
    pub loop_range: Option<AssetLoopChangeDto>,
}

impl From<AssetSettingsPatchDto> for SettingsPatch {
    fn from(p: AssetSettingsPatchDto) -> Self {
        let number = |v: u32| {
            if v == 0 {
                Change::Clear
            } else {
                Change::Set(v)
            }
        };
        Self {
            pixel_art: p.pixel_art.map(|c| match c {
                AssetChoiceDto::Auto => Change::Clear,
                AssetChoiceDto::Yes => Change::Set(true),
                AssetChoiceDto::No => Change::Set(false),
            }),
            pixel_scale: p.pixel_scale.map(number),
            grid: p.grid.map(|g| match g {
                AssetGridChangeDto::Clear => Change::Clear,
                AssetGridChangeDto::Set(g) => Change::Set(g.into()),
            }),
            frame_ms: p.frame_ms.map(number),
            pivot: p.pivot.map(|v| match v {
                AssetPivotChangeDto::Clear => Change::Clear,
                AssetPivotChangeDto::Set(p) => Change::Set(Pivot { x: p.x, y: p.y }),
            }),
            anim_tag: p.anim_tag.map(|t| {
                if t.is_empty() {
                    Change::Clear
                } else {
                    Change::Set(t)
                }
            }),
            loop_range: p.loop_range.map(|l| match l {
                AssetLoopChangeDto::Clear => Change::Clear,
                AssetLoopChangeDto::Set(s) => Change::Set((s.start, s.end)),
            }),
        }
    }
}

/// 素材の欄の内容（DB だけを読む）。
#[tauri::command]
#[specta::specta]
pub async fn item_asset_get(
    state: State<'_, AppState>,
    item_id: i64,
) -> Result<AssetDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .read(|conn| asset::get(conn, item_id))?
            .into())
    })
    .await
}

/// 素材の設定を変える（右クリックの複数の選択にも使う。画像の欄は画像だけ、試聴のループは音声だけに付け、ほかはスキップする）。
/// 変えた数を返す。格子が合わない画像・長さ（解析の読み取りで分かっていれば）を超える試聴のループ・始め ≥ 終わりがあれば、
/// どれも変えずに `Invalid`。`session_id` 指定時は現在のライブラリセッションと一致しなければ `Conflict`。
#[tauri::command]
#[specta::specta]
pub async fn item_asset_settings_set(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    patch: AssetSettingsPatchDto,
    session_id: Option<u64>,
) -> Result<u32, AppError> {
    let session = super::items::session_for(&state, session_id)?;
    let patch = SettingsPatch::from(patch);
    patch.validate()?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .write(move |tx| asset::set_settings(tx, &ids, &patch, now_ms()))?)
    })
    .await
}

// ===== アニメのストリップ =====

/// タグの再生の向き（`src/lib/asset/timeline.ts` の `Direction`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AnimDirectionDto {
    Forward,
    Reverse,
    PingPong,
    PingPongReverse,
}

/// アニメのタグ（`timeline.ts` の `AnimTag`。`from`・`to` は両端を含む。`repeat` の 0 は無限）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AnimTagDto {
    pub name: String,
    pub from: u32,
    pub to: u32,
    pub direction: AnimDirectionDto,
    pub repeat: u32,
}

impl From<AnimTag> for AnimTagDto {
    fn from(t: AnimTag) -> Self {
        Self {
            name: t.name,
            from: t.from,
            to: t.to,
            direction: match t.direction {
                TagDirection::Forward => AnimDirectionDto::Forward,
                TagDirection::Reverse => AnimDirectionDto::Reverse,
                TagDirection::PingPong => AnimDirectionDto::PingPong,
                TagDirection::PingPongReverse => AnimDirectionDto::PingPongReverse,
            },
            repeat: t.repeat,
        }
    }
}

/// アニメのストリップの情報。ストリップは `/anim/{hash}/{version}`（`rev` が 0 でなければ `?r={rev}`）。ストリップの中のコマ f の左上は
/// `((f % cols) × canvasW, ⌊f / cols⌋ × canvasH)`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AnimDto {
    pub hash: String,
    /// ストリップの並べ方のバージョン（今は 1）。
    pub version: u32,
    /// 格子のストリップなら 1 以上（格子を変えると変わる）、ファイルのコマなら 0。
    pub rev: u32,
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub cols: u32,
    pub frame_count: u32,
    /// コマの長さ（ms。0 はそのまま。フロントが 100ms にする）。
    pub durations: Vec<u32>,
    pub tags: Vec<AnimTagDto>,
}

impl From<AnimInfo> for AnimDto {
    fn from(a: AnimInfo) -> Self {
        Self {
            hash: a.hash,
            version: a.version,
            rev: a.rev,
            canvas_w: a.canvas_w,
            canvas_h: a.canvas_h,
            cols: a.cols,
            frame_count: a.frame_count,
            durations: a.durations,
            tags: a.tags.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<AnimError> for AppError {
    fn from(err: AnimError) -> Self {
        let code = match &err {
            AnimError::NotFound(_) => AppErrorCode::NotFound,
            AnimError::NotAnimated(_) | AnimError::Failed(_) => AppErrorCode::Invalid,
            AnimError::TooLarge(_) => AppErrorCode::TooLarge,
            AnimError::Busy(_) => AppErrorCode::Busy,
            AnimError::Unavailable(_) => AppErrorCode::Internal,
            AnimError::Core(_) => AppErrorCode::Internal,
        };
        match err {
            AnimError::Core(core) => core.into(),
            other => Self::new(code, other.to_string()),
        }
    }
}

/// アニメのストリップの情報。ストリップがまだなければ、その場で作って `anim/ab/<hash>-1.png` に書く（長くても 0.4 秒ほど。ジョブにしない）。
#[tauri::command]
#[specta::specta]
pub async fn item_anim_get(state: State<'_, AppState>, item_id: i64) -> Result<AnimDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        let engine = session
            .engine()
            .cloned()
            .ok_or_else(|| AppError::internal("このライブラリではエンジンを使えません"))?;
        let req = session
            .library()
            .db()
            .read(|conn| request_of(conn, item_id))?;
        Ok(kura_core::asset::anim::get(&engine, session.library().layout(), &req)?.into())
    })
    .await
}

// ===== 3D モデルの詳細（M29-3） =====

/// メッシュの詳細（最大 128 件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ModelMeshDetailDto {
    pub name: Option<String>,
    pub primitives: u32,
    pub vertices: u64,
    pub triangles: u64,
}

/// 材質の詳細（最大 128 件）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ModelMaterialDetailDto {
    pub name: Option<String>,
    pub base_color_factor: [f32; 4],
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    pub emissive_factor: [f32; 3],
    pub alpha_mode: String,
    pub double_sided: bool,
    pub has_base_color_texture: bool,
    pub has_normal_texture: bool,
    pub has_metallic_roughness_texture: bool,
}

/// アニメーションの詳細（最大 128 件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ModelAnimationDetailDto {
    pub name: Option<String>,
    pub channels: u32,
    pub samplers: u32,
}

/// 3D モデル（glb）のオンデマンド詳細情報（DB マイグレーション不要）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ModelDetailsDto {
    pub vertices: u64,
    pub triangles: u64,
    pub meshes: u32,
    pub primitives: u64,
    pub materials: u32,
    pub textures: u32,
    pub images: u32,
    pub nodes: u32,
    pub animations: u32,
    pub skins: u32,
    pub bounds_min: Option<[f32; 3]>,
    pub bounds_max: Option<[f32; 3]>,
    pub has_normals: bool,
    pub has_uvs: bool,
    pub has_vertex_colors: bool,
    pub mesh_list: Vec<ModelMeshDetailDto>,
    pub meshes_truncated: bool,
    pub material_list: Vec<ModelMaterialDetailDto>,
    pub materials_truncated: bool,
    pub animation_list: Vec<ModelAnimationDetailDto>,
    pub animations_truncated: bool,
    pub extensions_used: Vec<String>,
    pub extensions_required: Vec<String>,
    pub unsupported: Vec<String>,
    pub interactive_eligible: bool,
    pub fallback_reason: Option<String>,
}

impl From<kura_core::asset::model::ModelDetails> for ModelDetailsDto {
    fn from(d: kura_core::asset::model::ModelDetails) -> Self {
        Self {
            vertices: d.vertices,
            triangles: d.triangles,
            meshes: d.meshes,
            primitives: d.primitives,
            materials: d.materials,
            textures: d.textures,
            images: d.images,
            nodes: d.nodes,
            animations: d.animations,
            skins: d.skins,
            bounds_min: d.bounds_min,
            bounds_max: d.bounds_max,
            has_normals: d.has_normals,
            has_uvs: d.has_uvs,
            has_vertex_colors: d.has_vertex_colors,
            mesh_list: d
                .mesh_list
                .into_iter()
                .map(|m| ModelMeshDetailDto {
                    name: m.name,
                    primitives: m.primitives,
                    vertices: m.vertices,
                    triangles: m.triangles,
                })
                .collect(),
            meshes_truncated: d.meshes_truncated,
            material_list: d
                .material_list
                .into_iter()
                .map(|m| ModelMaterialDetailDto {
                    name: m.name,
                    base_color_factor: m.base_color_factor,
                    metallic_factor: m.metallic_factor,
                    roughness_factor: m.roughness_factor,
                    emissive_factor: m.emissive_factor,
                    alpha_mode: m.alpha_mode,
                    double_sided: m.double_sided,
                    has_base_color_texture: m.has_base_color_texture,
                    has_normal_texture: m.has_normal_texture,
                    has_metallic_roughness_texture: m.has_metallic_roughness_texture,
                })
                .collect(),
            materials_truncated: d.materials_truncated,
            animation_list: d
                .animation_list
                .into_iter()
                .map(|a| ModelAnimationDetailDto {
                    name: a.name,
                    channels: a.channels,
                    samplers: a.samplers,
                })
                .collect(),
            animations_truncated: d.animations_truncated,
            extensions_used: d.extensions_used,
            extensions_required: d.extensions_required,
            unsupported: d.unsupported,
            interactive_eligible: d.interactive_eligible,
            fallback_reason: d.fallback_reason,
        }
    }
}

impl From<ModelServeError> for AppError {
    fn from(err: ModelServeError) -> Self {
        let code = match &err {
            ModelServeError::NotFound(_) => AppErrorCode::NotFound,
            ModelServeError::Unsupported(_) => AppErrorCode::Invalid,
            ModelServeError::TooLarge(_) => AppErrorCode::TooLarge,
            ModelServeError::Busy(_) => AppErrorCode::Busy,
            ModelServeError::Unavailable(_) | ModelServeError::Failed(_) => AppErrorCode::Internal,
        };
        Self::new(code, err.to_string())
    }
}

/// 3D モデル（glb）のメッシュ・材質・アニメーション・拡張機能の詳細をオンデマンドで取得する。
/// `session_id` 指定時は現在のライブラリセッションと一致しなければ `Conflict`。
#[tauri::command]
#[specta::specta]
pub async fn item_model_details_get(
    state: State<'_, AppState>,
    item_id: i64,
    session_id: Option<u64>,
) -> Result<ModelDetailsDto, AppError> {
    let session = super::items::session_for(&state, session_id)?;
    blocking(move || {
        let engine = session
            .engine()
            .cloned()
            .ok_or_else(|| AppError::internal("このライブラリではエンジンを使えません"))?;
        let req = session
            .library()
            .db()
            .read(|conn| request_of(conn, item_id))?;
        if req.kind != kura_core::import::MediaKind::Model {
            return Err(AppError::new(
                AppErrorCode::Invalid,
                "3D モデルではありません",
            ));
        }
        let details = kura_core::asset::model::inspect_details(
            &engine,
            session.library().layout(),
            &req.hash,
            &req.ext,
        )?;
        Ok(details.into())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 変更の DTO：0 と空文字は自動に戻す。格子・ピボットは `"clear"` か `{ set }`。省いた項目は変えない。
    #[test]
    fn patch_dto_maps_zero_and_empty_to_auto() {
        let p: AssetSettingsPatchDto = serde_json::from_str(
            r#"{"pixelArt":"auto","pixelScale":0,"grid":"clear","frameMs":120,"animTag":""}"#,
        )
        .unwrap();
        let p = SettingsPatch::from(p);
        assert_eq!(p.pixel_art, Some(Change::Clear));
        assert_eq!(p.pixel_scale, Some(Change::Clear));
        assert_eq!(p.grid, Some(Change::Clear));
        assert_eq!(p.frame_ms, Some(Change::Set(120)));
        assert_eq!(p.anim_tag, Some(Change::Clear));
        assert_eq!(p.pivot, None);
        let p: AssetSettingsPatchDto = serde_json::from_str(
            r#"{"pixelArt":"yes","grid":{"set":{"cellW":16,"cellH":8,"offsetX":0,"offsetY":1,"gapX":2,"gapY":0,"count":null}},"pivot":{"set":{"x":1.5,"y":2}}}"#,
        )
        .unwrap();
        let p = SettingsPatch::from(p);
        assert_eq!(p.pixel_art, Some(Change::Set(true)));
        assert_eq!(
            p.grid,
            Some(Change::Set(GridSetting {
                cell_w: 16,
                cell_h: 8,
                offset_x: 0,
                offset_y: 1,
                gap_x: 2,
                gap_y: 0,
                count: None
            }))
        );
        assert_eq!(p.pivot, Some(Change::Set(Pivot { x: 1.5, y: 2.0 })));
        assert_eq!(
            SettingsPatch::from(AssetSettingsPatchDto::default()),
            SettingsPatch::default()
        );
    }

    /// 試聴のループ（M13）：格子と同じ形（`"clear"` か `{ set: { start, end } }`）。省けば変えない。
    #[test]
    fn patch_dto_maps_the_audition_loop() {
        let p: AssetSettingsPatchDto =
            serde_json::from_str(r#"{"loopRange":{"set":{"start":10,"end":48000}}}"#).unwrap();
        let p = SettingsPatch::from(p);
        assert_eq!(p.loop_range, Some(Change::Set((10, 48_000))));
        assert_eq!(p.grid, None);
        let p: AssetSettingsPatchDto = serde_json::from_str(r#"{"loopRange":"clear"}"#).unwrap();
        assert_eq!(SettingsPatch::from(p).loop_range, Some(Change::Clear));
        let p: AssetSettingsPatchDto = serde_json::from_str(r#"{"pixelArt":"no"}"#).unwrap();
        assert_eq!(SettingsPatch::from(p).loop_range, None);
        // 始め ≥ 終わりは変換では拒否せず、validate（item_asset_settings_set）で Invalid にする
        let p: AssetSettingsPatchDto =
            serde_json::from_str(r#"{"loopRange":{"set":{"start":5,"end":5}}}"#).unwrap();
        let err = AppError::from(SettingsPatch::from(p).validate().unwrap_err());
        assert_eq!(err.code, AppErrorCode::Invalid);
    }

    /// ストリップの情報とタグの向きは timeline.ts と同じ綴り。ストリップの失敗は画面で分ける code にする。
    #[test]
    fn anim_dto_and_errors_serialize_for_the_front() {
        let dto = AnimDto::from(AnimInfo {
            hash: "ab".repeat(32),
            version: 1,
            rev: 0,
            canvas_w: 16,
            canvas_h: 8,
            cols: 4,
            frame_count: 6,
            durations: vec![0, 100],
            tags: vec![AnimTag {
                name: "走る".into(),
                from: 1,
                to: 3,
                direction: TagDirection::PingPongReverse,
                repeat: 0,
            }],
        });
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["canvasW"], 16);
        assert_eq!(json["frameCount"], 6);
        assert_eq!(json["tags"][0]["direction"], "pingPongReverse");
        for (err, code) in [
            (AnimError::TooLarge("x".into()), AppErrorCode::TooLarge),
            (AnimError::Busy("x".into()), AppErrorCode::Busy),
            (AnimError::NotAnimated("x".into()), AppErrorCode::Invalid),
            (AnimError::NotFound("x".into()), AppErrorCode::NotFound),
            (
                AnimError::Core(kura_core::CoreError::NotFound("x".into())),
                AppErrorCode::NotFound,
            ),
        ] {
            assert_eq!(AppError::from(err).code, code);
        }
    }

    #[test]
    fn anim_tag_settings_round_trip_and_session_id_mismatch_rejected() {
        use crate::state::LibraryTarget;
        use kura_core::library::Services;
        use kura_core::media::NoBackend;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("app.json"));
        let (id_a, session_a) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-a")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        session_a
            .library()
            .db()
            .write(|tx| {
                tx.execute(
                    "INSERT INTO items (id, hash, ext, kind, size_bytes, width, height, title, original_name, imported_at, updated_at)
                     VALUES (1, zeroblob(32), 'aseprite', 'image', 10, 16, 16, 'Hero', 'hero.aseprite', 1, 1)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        // 一致する session_id で anim_tag の保存・クリアが往復する
        let sess = super::super::items::session_for(&state, Some(id_a)).unwrap();
        let set_patch: SettingsPatch =
            serde_json::from_str::<AssetSettingsPatchDto>(r#"{"animTag":"walk"}"#)
                .unwrap()
                .into();
        set_patch.validate().unwrap();
        let changed = sess
            .library()
            .db()
            .write(move |tx| asset::set_settings(tx, &[1], &set_patch, 100))
            .unwrap();
        assert_eq!(changed, 1);
        let got = sess.library().db().read(|c| asset::get(c, 1)).unwrap();
        assert_eq!(got.settings.anim_tag.as_deref(), Some("walk"));

        let clear_patch: SettingsPatch =
            serde_json::from_str::<AssetSettingsPatchDto>(r#"{"animTag":""}"#)
                .unwrap()
                .into();
        let cleared = sess
            .library()
            .db()
            .write(move |tx| asset::set_settings(tx, &[1], &clear_patch, 200))
            .unwrap();
        assert_eq!(cleared, 1);
        let got = sess.library().db().read(|c| asset::get(c, 1)).unwrap();
        assert_eq!(got.settings.anim_tag, None);

        // ライブラリ切替後は旧 session_id を Conflict で拒否する
        let (id_b, _) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-b")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        assert_ne!(id_a, id_b);
        let err = super::super::items::session_for(&state, Some(id_a))
            .err()
            .unwrap();
        assert_eq!(err.code, AppErrorCode::Conflict);
        state.close();
    }

    #[test]
    fn model_details_dto_and_session_mismatch_rejected() {
        use crate::state::LibraryTarget;
        use kura_core::edit::{EngineFactory, RuntimeConfig};
        use kura_core::library::Services;
        use kura_core::media::NoBackend;
        use std::path::Path;
        use std::sync::Arc;

        struct Factory;
        impl EngineFactory for Factory {
            fn runtime_config(&self) -> RuntimeConfig {
                RuntimeConfig {
                    cores: Some(2),
                    budget: Some(128 << 20),
                    ..RuntimeConfig::default()
                }
            }
            fn codecs(&self, _work_dir: &Path) -> kura_core::edit::CodecSet {
                kura_core::edit::CodecSet::pinned()
            }
        }

        let factory: Arc<dyn EngineFactory> = Arc::new(Factory);
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::with_engine(dir.path().join("app.json"), factory.clone());
        let (id_a, session_a) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-a")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)).with_engine(factory.clone()),
                false,
            )
            .unwrap();
        let hex_hash = "4444444444444444444444444444444444444444444444444444444444444444";
        let raw_hash = kura_core::library::parse_hex32(hex_hash).unwrap();
        let cube = kura_test_support::model_build::sample_glbs()
            .unwrap()
            .into_iter()
            .find(|(n, _)| *n == "cube")
            .unwrap()
            .1;
        let path = session_a.library().layout().content_path(&raw_hash, "glb");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &cube).unwrap();
        let cube_len = cube.len() as i64;
        session_a
            .library()
            .db()
            .write(move |tx| {
                tx.execute(
                    &format!(
                        "INSERT INTO items (id, hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
                         VALUES (1, X'{hex_hash}', 'glb', 'model', {cube_len}, 'Cube', 'cube.glb', 1, 1)"
                    ),
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let sess = super::super::items::session_for(&state, Some(id_a)).unwrap();
        let engine = sess.engine().unwrap();
        let req = sess.library().db().read(|c| request_of(c, 1)).unwrap();
        let dto: ModelDetailsDto = kura_core::asset::model::inspect_details(
            engine,
            sess.library().layout(),
            &req.hash,
            &req.ext,
        )
        .unwrap()
        .into();
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["vertices"], 24);
        assert_eq!(json["triangles"], 12);
        assert_eq!(json["interactiveEligible"], true);
        assert_eq!(json["materials"], 6);

        let (_id_b, _) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-b")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        let err = super::super::items::session_for(&state, Some(id_a))
            .err()
            .unwrap();
        assert_eq!(err.code, AppErrorCode::Conflict);
        state.close();
    }
}
