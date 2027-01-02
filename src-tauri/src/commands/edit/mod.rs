//! 画像エディタのセッション（M12 の段 4。docs/editing.md §12.8・§12.12・§12.13、docs/architecture.md §3）。ロジックは
//! kura-core の `edit::editor`。
//!
//! - どれも `spawn_blocking` で動かし、ジョブにしない（利用者がその場で待つ表示の用意。描くのはエディタのプレビューのプール、
//!   予算の確保はプールの外）。保存（`edit_save`）だけが保存のジョブを投入する。
//! - `edit_open` → `{ session, …, result }`：前のエディタは閉じる。下書きがあれば `draft.exists`（`fromDraft: true` で開き直すと
//!   下書きの文書で開く）。
//! - `edit_step`（編集操作をまとめて適用し、描くのは最後に 1 回）・`edit_view`（パン・ズーム・レベルの変更だけ）→ 状態・文書の差分・表示。
//!   表示のタイルは kura:// の `/edit/{session}/{rev}/{level}/{frame}/{tx}/{ty}`（`.png` で PNG）で、`view.changed` のタイル
//!   だけを今の rev で取り直す。新しい要求が来ると前の描画は止まり、`view.type` が `superseded` になる（適用した編集操作は残る）。
//! - 編集操作は kura-engine の `Edit`（feature `specta` で TS に出す）。拒否した編集操作は `rejected`（指摘はノード・引数つき）、描けなければ
//!   `view.type` が `failed`（`TooLarge`・`Busy`・`Invalid`・`ToolMissing`）。
//!
//! DTO はほかの班の dto.rs の変更とぶつからないよう、このファイルに置く（名前は `Edit` で始める）。

mod audio_dto;
mod input_dto;
mod ml_export_dto;
mod output_dto;
mod selection_dto;
mod step_dto;

#[allow(unused_imports)]
pub use audio_dto::{
    EditAudioAutoTrimSilenceOutcomeDto, EditAudioAutoTrimSilenceRequestDto, EditAudioLengthDto,
    EditAudioLengthsDto, EditAudioMarksDto, EditAudioNodeDto, EditAudioSourceDto, EditAudioViewDto,
    EditAudioViewportDto, EditAuditionDto, EditAuditionPhaseDto, EditAuditionRequestDto,
    EditDbRangeDto, EditDynamicsDto, EditDynamicsRequestDto, EditEqBandCurveDto, EditEqCurveDto,
    EditEqCurveRequestDto, EditEqFirDto, EditEqMatchReferenceDto, EditEqMatchRequestDto,
    EditEqMatchResultDto, EditLoopSnapDto, EditLoudnessDto, EditLoudnessStateDto, EditMarkerDto,
    EditMeasureTargetDto, EditPeaksInfoDto, EditSeriesSignalDto, EditSeriesSlotDto, EditSnapDto,
    EditSourcePieceDto, EditSpecAverageDto, EditSpecAveragePhaseDto, EditSpecAverageRequestDto,
    EditSpecAverageStatusDto, EditSpecChannelDto, EditSpecPortDto, EditSpecRequestDto,
    EditSpecSideDto, EditSpectroChannelsDto, EditSpectroDto, EditSpectroRequestDto,
};
pub use audio_dto::{EditEqDynamicLimitsDto, EditEqLimitsDto, eq_limits};
#[allow(unused_imports)]
pub use input_dto::{
    EditChainTargetDto, EditHandleDto, EditHandleModeDto, EditImageViewportDto,
    EditLayerInterpolationDto, EditLayerKindDto, EditLayerMaskInitDto, EditLayerModeDto,
    EditLayerResizeSpecDto, EditLiquifyEdgeDto, EditMaskFillBlendDto, EditOutsideFillDto,
    EditPerspectiveModeDto, EditRectDto, EditRotateCanvasDto, EditSaveModeDto, EditSpanDto,
    EditTransformCanvasDto, EditViewportDto, EditWarpFilterDto,
};
#[allow(unused_imports)]
pub use ml_export_dto::{
    EditFormatsDto, EditLutExportCheckDto, EditLutExportedDto, EditMlGeneratorDto,
    EditMlRemoveBgTargetDto, EditMlSelectOutcomeDto, EditMlStepOutcomeDto, EditPsdExportedDto,
    EditSamPointDto, EditWritableFormatDto,
};
pub use output_dto::edit_ops;
#[allow(unused_imports)]
pub use output_dto::{
    EditChangedDto, EditColorSpaceDto, EditCompareMappingDto, EditCompareViewResultDto,
    EditDocDeltaDto, EditDraftDto, EditFrameDto, EditFrameTilesDto, EditHistogramDto,
    EditHistogramTargetDto, EditHorizonDto, EditImageCompareDto, EditImageCompareViewDto,
    EditImageNodeInfoDto, EditImageViewDto, EditLayerImportWarningDto, EditLayerSummaryDto,
    EditLayerTreeDto, EditLogDto, EditNodeDto, EditOpenedDto, EditPendingSaveDto,
    EditPendingSaveModeDto, EditProblemDto, EditRecipeDto, EditRejectedDto, EditSampleDto,
    EditSaveStartedDto, EditSourceDto, EditStatusDto, EditStepResultDto,
    EditUnmanagedColorProfileDto, EditVersionDto, EditViewDto, EditViewOutcomeDto,
};
#[allow(unused_imports)]
pub use selection_dto::{
    EditFixedRectDto, EditLayerThumbDto, EditLayerThumbResultDto, EditMaskViewDto,
    EditMaskViewResultDto, EditPointDto, EditSelectionCombineDto, EditSelectionConnectivityDto,
    EditSelectionDto, EditSelectionFillRuleDto, EditSelectionOpDto, EditSelectionRefineDto,
    EditSelectionResultDto, EditSelectionShapeKindDto,
};
#[allow(unused_imports)]
pub use step_dto::{EditPaintTargetDto, EditStepDto};

use kura_core::edit::save::pending_saves;
use kura_editor_runtime::{
    self as editor, EditorEnv, HistogramTarget, ImageViewport, OpenRequest, Step, Viewport,
};
use kura_engine::doc::{FormatChoice, NodeId};
use tauri::State;

use super::blocking;
use crate::error::AppError;
use crate::state::AppState;

// ===== コマンド =====

/// エディタを開く（前のエディタは閉じる）。`fromDraft` が真で下書きがあれば、下書きの文書と土台で開く。
/// `flattenLayers` が真なら PSD / 1 コマ Aseprite をレイヤー展開せず合成済み 1 枚画像として開く（M22 段 3）。画像と音声。
#[tauri::command]
#[specta::specta]
pub async fn edit_open(
    state: State<'_, AppState>,
    item_id: i64,
    viewport: EditViewportDto,
    from_draft: Option<bool>,
    flatten_layers: Option<bool>,
) -> Result<EditOpenedDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&session)?;
        let opened = editor::open(
            &env,
            &OpenRequest {
                item_id,
                viewport: viewport.into(),
                from_draft: from_draft.unwrap_or(false),
                flatten_layers: flatten_layers.unwrap_or(false),
            },
        )?;
        Ok(opened.into())
    })
    .await
}

/// レシピ `recipe` の見本のモードでアイテム `itemId` を開く（M14 段 7。見本の元にレシピを末尾に連結する。下書きは置かず・開かず、
/// アイテムに保存しない。N → 1 のレシピ・適用できないレシピは Invalid）。
#[tauri::command]
#[specta::specta]
pub async fn edit_open_recipe(
    state: State<'_, AppState>,
    item_id: i64,
    viewport: EditViewportDto,
    recipe: i64,
) -> Result<EditOpenedDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&session)?;
        let opened = editor::open_recipe(
            &env,
            &OpenRequest {
                item_id,
                viewport: viewport.into(),
                from_draft: false,
                flatten_layers: false,
            },
            recipe,
        )?;
        Ok(opened.into())
    })
    .await
}

/// 編集操作をまとめて適用して表示する（描くのは最後に 1 回）。
#[tauri::command]
#[specta::specta]
pub async fn edit_step(
    state: State<'_, AppState>,
    session: String,
    steps: Vec<EditStepDto>,
    viewport: EditViewportDto,
) -> Result<EditStepResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let steps = steps
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<Vec<Step>, AppError>>()?;
        Ok(editor::step(&env, &session, steps, &viewport.into())?.into())
    })
    .await
}

/// 表示だけ（パン・ズーム・レベルの変更。保存が終わったあとの状態もこれで取り直す）。
#[tauri::command]
#[specta::specta]
pub async fn edit_view(
    state: State<'_, AppState>,
    session: String,
    viewport: EditViewportDto,
) -> Result<EditStepResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::view(&env, &session, &viewport.into())?.into())
    })
    .await
}

/// スポイト：今の rev の等倍の値の 1 画素（キャンバスの座標）。画像の外は null。
#[tauri::command]
#[specta::specta]
pub async fn edit_sample(
    state: State<'_, AppState>,
    session: String,
    frame: u32,
    x: i64,
    y: i64,
) -> Result<Option<EditSampleDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::sample(&env, &session, frame, x, y)?.map(Into::into))
    })
    .await
}

/// 表示用ヒストグラム：今の rev の出力全体（または指定ノードの入力 0 全体）を長辺 ≥ 512 px の最も粗いレベルで描いて数える。
/// 進行中の表示は止めず、新しい要求に取って代わられたら null を返す。
#[tauri::command]
#[specta::specta]
pub async fn edit_histogram(
    state: State<'_, AppState>,
    session: String,
    frame: u32,
    target: Option<EditHistogramTargetDto>,
) -> Result<Option<EditHistogramDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let target = target.map_or(HistogramTarget::Output, Into::into);
        Ok(editor::histogram_target(&env, &session, frame, target)?.map(Into::into))
    })
    .await
}

/// 画像エディタの比較表示（M19 段 7。通常 `edit_view` / `EditSession` とは完全に独立した読み取り専用経路）。
#[tauri::command]
#[specta::specta]
pub async fn edit_compare_view(
    state: State<'_, AppState>,
    session: String,
    viewport: EditImageViewportDto,
    target: EditImageCompareDto,
) -> Result<EditCompareViewResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        Ok(editor::compare_view(&env, &session, &vp, target.into())?.into())
    })
    .await
}

/// 画像エディタの選択範囲を操作してマスクタイルを配信可能にする（M21 段 4。`EditSession` は変更しない）。
#[tauri::command]
#[specta::specta]
pub async fn edit_selection_op(
    state: State<'_, AppState>,
    session: String,
    op: EditSelectionOpDto,
    viewport: EditImageViewportDto,
) -> Result<EditSelectionResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        Ok(editor::selection_op(&env, &session, op.into(), &vp)?.into())
    })
    .await
}

/// 確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスクブランチを評価してタイル配信可能にする（M21 段 4・段 6）。
#[tauri::command]
#[specta::specta]
pub async fn edit_mask_view(
    state: State<'_, AppState>,
    session: String,
    node: u32,
    viewport: EditImageViewportDto,
) -> Result<EditMaskViewResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        Ok(editor::mask_view(&env, &session, NodeId(node), &vp)?.into())
    })
    .await
}

/// 指定レイヤーのブランチ出力を長辺 96 px 目標の最も粗いレベルで評価してサムネイルタイル配信可能にする（M22 段 2）。
#[tauri::command]
#[specta::specta]
pub async fn edit_layer_thumb(
    state: State<'_, AppState>,
    session: String,
    node: u32,
) -> Result<EditLayerThumbResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::layer_thumb(&env, &session, NodeId(node))?.into())
    })
    .await
}

/// `image.rotate` ノードの入力 0 から水平線の補正角を提案する（M19 段 7。Vision `VNDetectHorizonRequest`）。
/// 見つからなければ null を返す。文書自体は変更しない。
#[tauri::command]
#[specta::specta]
pub async fn edit_detect_horizon(
    state: State<'_, AppState>,
    session: String,
    node: u32,
    frame: u32,
) -> Result<Option<EditHorizonDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::detect_horizon(&env, &session, NodeId(node), frame)?.map(Into::into))
    })
    .await
}

/// 音声のエディタ：今の rev の出力（量子化のあと）のラウドネス。出力の指紋ごとに保持し、短い音声はその場で計測して `ready` を
/// 返す（長い音声は計測を予約して `measuring` を返し、`edit_view { work: true }` のバックグラウンド処理で計測する）。描いている途中の表示を止めない。
/// `target` で元・外して聞く音も計測できる（M17 段 6。省けば今の出力）。
#[tauri::command]
#[specta::specta]
pub async fn edit_measure(
    state: State<'_, AppState>,
    session: String,
    target: Option<EditMeasureTargetDto>,
) -> Result<EditLoudnessStateDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let target = target.map_or(
            kura_editor_runtime::audio::measure::MeasureTarget::Output,
            Into::into,
        );
        Ok(editor::audio::measure::measure_target(&env, &session, target)?.into())
    })
    .await
}

/// 音声のエディタ：今の rev の出力の区間のスペクトルのバンドごとの平均と最大（M17 段 4。`kura-spec/1`）。求めるチャンクが少なければ
/// その場で `ready` を返し、多ければ予約して `measuring` を返す（`edit_view { work: true }` のバックグラウンド処理で求める。表示の情報の
/// `specAverage` が `ready` になったら再要求する）。描いている途中の表示を止めない。
#[tauri::command]
#[specta::specta]
pub async fn edit_spec_average(
    state: State<'_, AppState>,
    session: String,
    request: EditSpecAverageRequestDto,
) -> Result<EditSpecAverageDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::audio::spec_average::spec_average(&env, &session, &request.into())?.into())
    })
    .await
}

/// 音声のエディタ：今の rev の出力で、`frame` に最も近いゼロ交差（半径 `radius` フレーム。4,096 で切る）。描いている途中の表示を
/// 止めない（表示の外なら区間だけを描いて読む）。
#[tauri::command]
#[specta::specta]
pub async fn edit_snap(
    state: State<'_, AppState>,
    session: String,
    frame: u64,
    radius: u32,
) -> Result<EditSnapDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let s = editor::audio::snap::snap(&env, &session, frame, radius)?;
        Ok(EditSnapDto {
            frame: s.frame,
            found: s.found,
        })
    })
    .await
}

/// 音声のエディタ：確定済みの出力から相互相関＋ゼロ交差でシームレスなループ点を探索する（M34b）。
#[tauri::command]
#[specta::specta]
pub async fn edit_find_loop_points(
    state: State<'_, AppState>,
    session: String,
    start: u64,
    end: u64,
    radius_frames: Option<u64>,
) -> Result<EditLoopSnapDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let found = editor::find_seamless_loop_points(&env, &session, start, end, radius_frames)?;
        Ok(EditLoopSnapDto {
            start: found.start,
            end: found.end,
            correlation: found.correlation,
            head_rev: found.head_rev,
        })
    })
    .await
}

/// 音声のエディタ：現在の出力へストリームの `audio.silence` v1 を流し、前後の無音を `Dim::Exact` な `audio.trim` 1 操作として確定する（M27 段 3）。
#[tauri::command]
#[specta::specta]
pub async fn edit_audio_auto_trim_silence(
    state: State<'_, AppState>,
    session: String,
    request: Option<EditAudioAutoTrimSilenceRequestDto>,
    viewport: EditViewportDto,
) -> Result<EditAudioAutoTrimSilenceOutcomeDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let params = request.unwrap_or_default().into();
        Ok(editor::auto_trim_silence(&env, &session, params, &viewport.into())?.into())
    })
    .await
}

/// イコライザの曲線（M17 段 2。docs/editing.md §18.5）：`audio.eq` の引数とレート・チャンネルの数で、`points` 点（2〜2,048）の
/// 対数の格子のバンドごと・合成の利得と係数を返す。描かず、セッションも描画のロックも待たない（ドラッグの間に点・曲線を毎回の
/// 描画で追う）。直線位相（M17 段 7）は合成を実際の FIR の応答にし、`fir` に長さ・遅れ・上限を添える。引数が読めない・範囲の
/// 外・推論で拒否するなら `Invalid`。
#[tauri::command]
#[specta::specta]
pub async fn edit_eq_curve(request: EditEqCurveRequestDto) -> Result<EditEqCurveDto, AppError> {
    blocking(move || {
        let EditEqCurveRequestDto {
            params,
            rate,
            channels,
            points,
        } = request;
        let c = editor::audio::eq_curve::eq_curve(&params, rate, channels, points)?;
        Ok(EditEqCurveDto {
            freqs: c.freqs,
            total: c.total,
            fir: c.fir.map(|f| EditEqFirDto {
                taps: f.taps,
                delay_frames: f.delay_frames,
                capped: f.capped,
            }),
            bands: c
                .bands
                .into_iter()
                .map(|b| EditEqBandCurveDto {
                    index: u32::try_from(b.index).unwrap_or(u32::MAX),
                    db: b.db,
                    sections: b.sections.iter().map(|s| s.to_vec()).collect(),
                })
                .collect(),
        })
    })
    .await
}

/// EQ マッチ（M34a）：現在の音声（または指定 `audio.eq` ノードの入力）とリファレンス音声から、
/// 1/3 オクターブ平滑化差分と `audio.eq` v2 に適用可能なバンド列・プレビュー曲線を返す（0 新エンジン操作）。
#[tauri::command]
#[specta::specta]
pub async fn edit_eq_match_compute(
    state: State<'_, AppState>,
    session: String,
    request: EditEqMatchRequestDto,
) -> Result<EditEqMatchResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let req = request.into();
        let res = editor::compute_eq_match(&env, &session, &req)?;
        EditEqMatchResultDto::try_from(res).map_err(|e| AppError::internal(e.to_string()))
    })
    .await
}

/// 進行中の EQ マッチ計算を即時中止する（ダイアログ閉鎖・アンマウント時。M34a）。
#[tauri::command]
#[specta::specta]
pub async fn edit_eq_match_cancel(
    state: State<'_, AppState>,
    session: String,
) -> Result<bool, AppError> {
    let Some(lib) = state.current() else {
        return Ok(false);
    };
    blocking(move || {
        let Ok(env) = EditorEnv::of(&lib) else {
            return Ok(false);
        };
        Ok(editor::cancel_eq_match(&env, &session))
    })
    .await
}

/// 書ける形式の一覧（確定したヘッドの出力の形で、保存のジョブと同じ今のコーデックセットで確認する）。保存が `FormatUnavailable` で
/// 拒否されたときに、フロントが形式を選ぶシートに使う。
#[tauri::command]
#[specta::specta]
pub async fn edit_formats(
    state: State<'_, AppState>,
    session: String,
) -> Result<EditFormatsDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::formats::formats(&env, &session)?.into())
    })
    .await
}

/// エディタを閉じる（キャッシュ・予算の予約枠を外す。待っている下書きは置く）。今のセッションでなければ何もしない。
#[tauri::command]
#[specta::specta]
pub async fn edit_close(state: State<'_, AppState>, session: String) -> Result<(), AppError> {
    let Some(lib) = state.current() else {
        return Ok(());
    };
    blocking(move || {
        if let Some(engine) = lib.engine() {
            editor::close(engine, &session);
        }
        Ok(())
    })
    .await
}

/// 開く途中のエディタを止める（`edit_open` が返る前に閉じたとき。セッションはまだ分からないのでアイテムで指す）。そのアイテムを
/// 開いている途中なら止め、止められた `edit_open` は `Conflict`（中止）で返る（作業用のファイルの書きかけは消える）。開き終えた
/// エディタ・別のアイテム・ライブラリがないときは何もしない。
#[tauri::command]
#[specta::specta]
pub async fn edit_cancel_open(state: State<'_, AppState>, item_id: i64) -> Result<(), AppError> {
    let Some(lib) = state.current() else {
        return Ok(());
    };
    blocking(move || {
        if let Some(engine) = lib.engine() {
            editor::cancel_open(engine, item_id);
        }
        Ok(())
    })
    .await
}

/// 開いているエディタの確定頭（未保存編集含む）をレイヤー付き PSD として `path` へ書き出す
/// （M22 段 4。ライブラリ内部のパスは拒否し、セッション状態・履歴・下書きは一切変更しない）。
#[tauri::command]
#[specta::specta]
pub async fn edit_export_psd(
    state: State<'_, AppState>,
    session: String,
    path: String,
) -> Result<EditPsdExportedDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::export_psd(&env, &session, std::path::Path::new(&path))?.into())
    })
    .await
}

/// 実行中のエディタ PSD 書き出しを中止する（M22 段 4）。
#[tauri::command]
#[specta::specta]
pub async fn edit_cancel_export_psd(
    state: State<'_, AppState>,
    session: String,
) -> Result<bool, AppError> {
    let Some(lib) = state.current() else {
        return Ok(false);
    };
    blocking(move || {
        let Ok(env) = EditorEnv::of(&lib) else {
            return Ok(false);
        };
        Ok(editor::cancel_export_psd(&env, &session))
    })
    .await
}

/// 3D LUT（`.cube`）ファイルを文書添付の一時固定資源として読み込み、`adjust.lut_3d` を 1 Undo 単位で追加する（M33b）。
#[tauri::command]
#[specta::specta]
pub async fn edit_attach_lut_3d(
    state: State<'_, AppState>,
    session: String,
    path: String,
    color_space: Option<String>,
    viewport: EditViewportDto,
) -> Result<EditStepResultDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::attach_lut_3d(
            &env,
            &session,
            std::path::Path::new(&path),
            color_space.as_deref(),
            &viewport.into(),
        )?
        .into())
    })
    .await
}

/// 開いているエディタの確定頭が `.cube` 3D LUT として書き出し可能か検査する（M33b）。
#[tauri::command]
#[specta::specta]
pub async fn edit_check_lut_exportable(
    state: State<'_, AppState>,
    session: String,
) -> Result<EditLutExportCheckDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::check_lut_exportable(&env, &session)?.into())
    })
    .await
}

/// 開いているエディタの確定頭を `.cube` 3D LUT ファイルへ原子的に書き出す（M33b）。
#[tauri::command]
#[specta::specta]
pub async fn edit_export_lut_cube(
    state: State<'_, AppState>,
    session: String,
    path: String,
    size: u32,
    title: Option<String>,
) -> Result<EditLutExportedDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::export_lut_cube(
            &env,
            &session,
            std::path::Path::new(&path),
            size,
            title.as_deref(),
        )?
        .into())
    })
    .await
}

/// 静止 1 コマ画像エディタで被写体または人物を検出し、画面選択範囲へ合成する（M26 段 3・M32b-4）。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_select(
    state: State<'_, AppState>,
    session: String,
    generator: EditMlGeneratorDto,
    combine: EditSelectionCombineDto,
    viewport: EditImageViewportDto,
    op_id: Option<u64>,
) -> Result<EditMlSelectOutcomeDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        Ok(
            editor::ml_select_with_op(
                &env,
                &session,
                generator.into(),
                combine.into(),
                &vp,
                op_id,
            )?
            .into(),
        )
    })
    .await
}

/// 静止 1 コマ画像エディタで Core ML SAM 2.1 tiny によるクリック選択を実行し、画面選択範囲へ合成する（M32b-3）。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_sam_select(
    state: State<'_, AppState>,
    session: String,
    points: Vec<EditSamPointDto>,
    combine: EditSelectionCombineDto,
    viewport: EditImageViewportDto,
    op_id: Option<u64>,
) -> Result<EditMlSelectOutcomeDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        let pts: Vec<kura_core::ml_worker::sam2::SamPoint> =
            points.into_iter().map(Into::into).collect();
        Ok(editor::ml_sam_select_with_op(&env, &session, &pts, combine.into(), &vp, op_id)?.into())
    })
    .await
}

/// 進行中の SAM 2.1 クリック選択プロンプトセッションを終了する（M32b-3 H1）。
/// `restore_base == true` で開始前の基準選択 `S0` へ復元し、`false` で確定済み選択を保ったまま閉じる。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_sam_end(
    state: State<'_, AppState>,
    session: String,
    restore_base: bool,
    viewport: EditImageViewportDto,
) -> Result<EditSelectionDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp: ImageViewport = viewport.into();
        Ok(editor::ml_sam_end(&env, &session, restore_base, &vp)?.into())
    })
    .await
}

/// 背景または対応レイヤーへ `vision.foreground/1` または `coreml.birefnet/1` による非破壊マスクを 1 操作で適用する（M26 段 3・M32b-4）。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_remove_background(
    state: State<'_, AppState>,
    session: String,
    target: EditMlRemoveBgTargetDto,
    viewport: EditImageViewportDto,
    generator: Option<EditMlGeneratorDto>,
    op_id: Option<u64>,
) -> Result<EditMlStepOutcomeDto, AppError> {
    let lib = state.session()?;
    let ml_generator = generator
        .map(kura_core::ml_worker::MlGenerator::from)
        .unwrap_or(kura_core::ml_worker::MlGenerator::Foreground);
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp = Viewport::Image(viewport.into());
        Ok(editor::ml_remove_background_with_generator_op(
            &env,
            &session,
            target.into(),
            ml_generator,
            &vp,
            op_id,
        )?
        .into())
    })
    .await
}

/// 単一 ML ルートを持つレイヤーマスクを同じ生成器で現入力から再推論し、ルートの固定素材スロットだけを 1 操作で差し替える（M26 段 3・M32b-4）。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_regenerate_mask(
    state: State<'_, AppState>,
    session: String,
    layer: u32,
    viewport: EditImageViewportDto,
    op_id: Option<u64>,
) -> Result<EditMlStepOutcomeDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp = Viewport::Image(viewport.into());
        Ok(editor::ml_regenerate_mask_with_op(&env, &session, NodeId(layer), &vp, op_id)?.into())
    })
    .await
}

/// 現在の選択範囲を `coreml.lama/1`（LaMa512）で内容に応じて修復し、「修復」パッチレイヤーを 1 操作で追加する（M32b-2）。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_inpaint(
    state: State<'_, AppState>,
    session: String,
    viewport: EditImageViewportDto,
    op_id: Option<u64>,
) -> Result<EditMlStepOutcomeDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp = Viewport::Image(viewport.into());
        Ok(editor::ml_inpaint_with_op(&env, &session, &vp, op_id)?.into())
    })
    .await
}

/// 既存の `coreml.lama/1` 修復パッチレイヤーを現在のベース画像で再推論し、`inputs[1]` と `offset` を 1 操作で更新する（M32b-2）。
#[tauri::command]
#[specta::specta]
pub async fn edit_ml_regenerate_patch(
    state: State<'_, AppState>,
    session: String,
    layer: u32,
    viewport: EditImageViewportDto,
    op_id: Option<u64>,
) -> Result<EditMlStepOutcomeDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        let vp = Viewport::Image(viewport.into());
        Ok(editor::ml_regenerate_patch_with_op(&env, &session, NodeId(layer), &vp, op_id)?.into())
    })
    .await
}

/// 実行中の ML ワーカー推論を中止する（M26 段 3）。`op_id` 指定時は一致操作のみ中止する。
#[tauri::command]
#[specta::specta]
pub async fn edit_cancel_ml(
    state: State<'_, AppState>,
    session: String,
    op_id: Option<u64>,
) -> Result<bool, AppError> {
    let Some(lib) = state.current() else {
        return Ok(false);
    };
    blocking(move || {
        let Ok(env) = EditorEnv::of(&lib) else {
            return Ok(false);
        };
        Ok(editor::cancel_ml_op(&env, &session, op_id))
    })
    .await
}

/// 保存のジョブを投入する（確定したヘッドを保存する。`format` を渡すと先に出力の形式を変える編集操作を確定する）。保存が待っている間は
/// Busy。
#[tauri::command]
#[specta::specta]
pub async fn edit_save(
    state: State<'_, AppState>,
    session: String,
    mode: EditSaveModeDto,
    format: Option<FormatChoice>,
) -> Result<EditSaveStartedDto, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::save(&env, &session, mode.into(), format)?.into())
    })
    .await
}

/// アイテムのバージョンの一覧（バージョンの順。まだ保存していなければ空）。
#[tauri::command]
#[specta::specta]
pub async fn edit_versions(
    state: State<'_, AppState>,
    item_id: i64,
) -> Result<Vec<EditVersionDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let list = lib
            .library()
            .db()
            .read(|c| editor::version_list(c, item_id))?;
        Ok(list.into_iter().map(Into::into).collect())
    })
    .await
}

/// 終わっていない保存のジョブ（古い順。エディタを閉じたあとのカプセル・開き直したエディタの保存のボタン。ADR-189）。
#[tauri::command]
#[specta::specta]
pub async fn edit_pending_saves(
    state: State<'_, AppState>,
) -> Result<Vec<EditPendingSaveDto>, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let list = lib.library().db().read(pending_saves)?;
        Ok(list.into_iter().map(Into::into).collect())
    })
    .await
}

/// アイテムの下書きを捨てる（あったら真）。
#[tauri::command]
#[specta::specta]
pub async fn edit_draft_discard(
    state: State<'_, AppState>,
    item_id: i64,
) -> Result<bool, AppError> {
    let lib = state.session()?;
    blocking(move || {
        let env = EditorEnv::of(&lib)?;
        Ok(editor::discard_draft(&env, item_id)?)
    })
    .await
}

#[cfg(test)]
mod tests;
