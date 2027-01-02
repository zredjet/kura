//! 出力形式・PSD 書き出し・ML マスク生成 DTO（M13 / M22 / M26）。

use kura_core::ml_worker::MlGenerator;
use kura_editor_runtime as editor;
use kura_editor_runtime::formats::EditFormats;
use kura_editor_runtime::{MlRemoveBgTarget, MlSelectOutcome, MlStepOutcome};
use kura_engine::doc::NodeId;
use serde::{Deserialize, Serialize};
use specta::Type;

use super::output_dto::{EditProblemDto, EditStepResultDto};
use super::selection_dto::EditSelectionDto;

/// 書ける形式 1 つ（形式の表の行。M13 段 4C）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditWritableFormatDto {
    /// 形式の ID（`edit_save` の `format: { type: "to", format }` に渡す）。
    pub format: String,
    /// 代表の拡張子。
    pub ext: String,
    /// 今の環境（今のコーデックセット）で、今の出力の形を書けるか（MP3 は ffmpeg がなければ偽）。
    pub available: bool,
    /// 書けない理由がツールのないことなら、そのツール（`"ffmpeg"`：外部のツールに頼る形式で、ライターが今の組にない）。ライターは
    /// あるが今の出力の形（レート・チャンネル数・大きさ）が合わない・書けるときは null。
    pub missing_tool: Option<String>,
    /// 形式の表の保存できるもの：可逆・ループ点・マーカー・16 ビットより細かいサンプル。
    pub lossless: bool,
    pub loop_points: bool,
    pub markers: bool,
    pub high_bit_depth: bool,
}

/// 書ける形式の一覧（形式の表の順で、アイテムの種類の行すべて）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditFormatsDto {
    pub formats: Vec<EditWritableFormatDto>,
    /// 今の出力の形式（Rust が解いた形式：「元と同じ」は元の形式（アイテムの今の拡張子ではない）、ほかはその形式）。保存が
    /// `FormatUnavailable` で拒否された直後なら、拒否した形式。
    pub current: String,
    /// 今の出力の形式に書けないときに保存が使う形式（音声は Ogg Vorbis、書けなければ WAV。画像は PNG）。書ければ null。
    pub fallback: Option<String>,
}

impl From<EditFormats> for EditFormatsDto {
    fn from(f: EditFormats) -> Self {
        Self {
            formats: f
                .formats
                .into_iter()
                .map(|w| EditWritableFormatDto {
                    format: w.format,
                    ext: w.ext,
                    available: w.available,
                    missing_tool: w.missing_tool.map(str::to_string),
                    lossless: w.caps.lossless,
                    loop_points: w.caps.loop_points,
                    markers: w.caps.markers,
                    high_bit_depth: w.caps.high_bit_depth,
                })
                .collect(),
            current: f.current,
            fallback: f.fallback,
        }
    }
}

/// エディタからのレイヤー付き PSD 書き出し結果（M22 段 4。docs/editing.md §22.5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditPsdExportedDto {
    /// 書き出し先のファイルパス。
    pub path: String,
    /// 書き出した PSD ファイルのバイト長。
    pub size_bytes: u64,
    /// 出力キャンバスの幅（px）。
    pub width: u32,
    /// 出力キャンバスの高さ（px）。
    pub height: u32,
    /// チャンネルビット深度（`8` または `16`）。
    pub depth: u16,
    /// 書き出した PSD レイヤーレコード数（グループ開始／終了区切りを含む）。
    pub layer_count: u32,
}

impl From<editor::PsdExportResult> for EditPsdExportedDto {
    fn from(r: editor::PsdExportResult) -> Self {
        Self {
            path: r.path.to_string_lossy().into_owned(),
            size_bytes: r.size_bytes,
            width: r.width,
            height: r.height,
            depth: r.depth,
            layer_count: r.layer_count,
        }
    }
}

/// 3D LUT（`.cube`）書き出し可否チェック結果（M33b）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLutExportCheckDto {
    /// 現在の文書を `.cube` として書き出せるか。
    pub exportable: bool,
    /// 書き出しをブロックしている有効操作 ID の一覧。
    pub blocking_ops: Vec<String>,
}

impl From<editor::LutExportCheck> for EditLutExportCheckDto {
    fn from(c: editor::LutExportCheck) -> Self {
        Self {
            exportable: c.exportable,
            blocking_ops: c.blocking_ops,
        }
    }
}

/// 3D LUT（`.cube`）書き出し結果（M33b）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLutExportedDto {
    /// 書き出し先のファイルパス。
    pub path: String,
    /// 書き出したファイルのバイト長。
    pub size_bytes: u64,
    /// 1 辺の格子サイズ（`17` / `33` / `65`）。
    pub size: u32,
}

impl From<editor::LutExportResult> for EditLutExportedDto {
    fn from(r: editor::LutExportResult) -> Self {
        Self {
            path: r.path.to_string_lossy().into_owned(),
            size_bytes: r.size_bytes,
            size: r.size,
        }
    }
}

/// ML マスク生成器識別子（`edit_ml_select`。M26 段 3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub enum EditMlGeneratorDto {
    /// 被写体マスク（Apple Vision `VNGenerateForegroundInstanceMaskRequest`）。
    #[serde(rename = "vision.foreground/1")]
    Foreground,
    /// 人物マスク（Apple Vision `VNGeneratePersonSegmentationRequest`）。
    #[serde(rename = "vision.person/1")]
    Person,
    /// 高精度被写体切り抜きマスク（Core ML BiRefNet-lite `coreml.birefnet/1`）。
    #[serde(rename = "coreml.birefnet/1")]
    BiRefNet,
}

impl From<EditMlGeneratorDto> for MlGenerator {
    fn from(g: EditMlGeneratorDto) -> Self {
        match g {
            EditMlGeneratorDto::Foreground => Self::Foreground,
            EditMlGeneratorDto::Person => Self::Person,
            EditMlGeneratorDto::BiRefNet => Self::BiRefNet,
        }
    }
}

/// SAM 2.1 クリック選択の入力点 1 件（キャンバス座標系・正例／負例。M32b-3）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSamPointDto {
    /// キャンバス X 座標（px、`0..=width`）。
    pub x: f32,
    /// キャンバス Y 座標（px、`0..=height`）。
    pub y: f32,
    /// 正例（追加点）なら真、負例（除外点）なら偽。
    pub positive: bool,
}

impl From<EditSamPointDto> for kura_core::ml_worker::sam2::SamPoint {
    fn from(p: EditSamPointDto) -> Self {
        Self {
            x: p.x,
            y: p.y,
            positive: p.positive,
        }
    }
}

/// 非破壊「背景を削除」（`edit_ml_remove_background`）の対象（M26 段 3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditMlRemoveBgTargetDto {
    /// キャンバスの背景（平坦写真またはレイヤー文書の最下層背景チェーン）。
    Background,
    /// 指定レイヤー（`Image`・`Pixel`・`IsolatedGroup`）。
    Layer {
        /// 対象レイヤーのノード ID。
        node: u32,
    },
}

impl From<EditMlRemoveBgTargetDto> for MlRemoveBgTarget {
    fn from(t: EditMlRemoveBgTargetDto) -> Self {
        match t {
            EditMlRemoveBgTargetDto::Background => Self::Background,
            EditMlRemoveBgTargetDto::Layer { node } => Self::Layer(NodeId(node)),
        }
    }
}

/// `edit_ml_select` の戻り値（M26 段 3）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditMlSelectOutcomeDto {
    /// マスクを適用して選択範囲を更新した。
    Applied {
        /// 更新後の画面選択要約。
        selection: Box<EditSelectionDto>,
    },
    /// 被写体／人物が見つからなかった（文書・選択・台帳は無変更）。
    Empty {
        /// 利用者向けの日本語案内文。
        message: String,
    },
    /// 利用者操作またはセッション閉鎖により中止した。
    Canceled,
    /// 待機中に文書や選択範囲が変わったため未登録のまま破棄した。
    Superseded,
    /// 検証・予算・ワーカーエラー。
    Failed {
        /// エラー詳細。
        problem: EditProblemDto,
    },
}

impl From<MlSelectOutcome> for EditMlSelectOutcomeDto {
    fn from(o: MlSelectOutcome) -> Self {
        match o {
            MlSelectOutcome::Applied(s) => Self::Applied {
                selection: Box::new((*s).into()),
            },
            MlSelectOutcome::Empty { message } => Self::Empty { message },
            MlSelectOutcome::Canceled => Self::Canceled,
            MlSelectOutcome::Superseded => Self::Superseded,
            MlSelectOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}

/// `edit_ml_remove_background` および `edit_ml_regenerate_mask` の戻り値（M26 段 3）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditMlStepOutcomeDto {
    /// マスクを 1 操作で適用し、最新の表示・文書差分を返した。
    Applied {
        /// 1 操作適用後のステップ結果。
        result: Box<EditStepResultDto>,
    },
    /// 被写体／人物が見つからなかった（文書・台帳は無変更）。
    Empty {
        /// 利用者向けの日本語案内文。
        message: String,
    },
    /// 利用者操作またはセッション閉鎖により中止した。
    Canceled,
    /// 待機中に文書・対象レイヤー・ロック・入力が変わったため未登録のまま破棄した。
    Superseded,
    /// 検証・予算・ワーカーエラー。
    Failed {
        /// エラー詳細。
        problem: EditProblemDto,
    },
}

impl From<MlStepOutcome> for EditMlStepOutcomeDto {
    fn from(o: MlStepOutcome) -> Self {
        match o {
            MlStepOutcome::Applied(r) => Self::Applied {
                result: Box::new((*r).into()),
            },
            MlStepOutcome::Empty { message } => Self::Empty { message },
            MlStepOutcome::Canceled => Self::Canceled,
            MlStepOutcome::Superseded => Self::Superseded,
            MlStepOutcome::Failed(p) => Self::Failed { problem: p.into() },
        }
    }
}
