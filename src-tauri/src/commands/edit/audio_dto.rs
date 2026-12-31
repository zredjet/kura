//! 音声エディタ DTO（表示要求・測定・スペクトル・ダイナミクス・EQ 限界と曲線・ゼロ交差スナップ）。

use kura_core::edit::editor::audio::handles::{AudioNodeView, Marks};
use kura_core::edit::editor::audio::measure::{LoudnessState, LoudnessValues};
use kura_core::edit::editor::audio::peaks::PeaksInfo;
use kura_core::edit::editor::audio::timeline::SourcePiece;
use kura_core::edit::editor::{
    AudioLength, AudioSourceInfo, AudioViewInfo, AutoTrimSilenceOutcome, AutoTrimSilenceParams,
    ChangedSpans, DEFAULT_MAX_BANDS, DEFAULT_MAX_GAIN_DB, DEFAULT_STRENGTH, EqMatchReference,
    EqMatchRequest, EqMatchResult,
};
use kura_engine::Issue;
use kura_engine::doc::NodeId;
use kura_engine::specta_types::JsonValue;
use serde::{Deserialize, Serialize};
use specta::Type;

use super::input_dto::EditSpanDto;
use super::output_dto::{EditStatusDto, EditStepResultDto};

/// 音声の表示の要求。区間はどれも出力のフレーム。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditAudioViewportDto {
    /// 見えている区間（波形のレベルの作り直しを見えている部分から進める。描く範囲には入れない）。
    pub visible: Option<EditSpanDto>,
    /// 描いて配ってほしい区間（4 つまで。先のものほど優先。`/edit/{session}/{rev}/pcm/…` で取る区間）。
    pub spans: Vec<EditSpanDto>,
    /// 操作中（ドラッグの途中）：波形のレベルを修正しない・バックグラウンド処理をしない。
    pub interacting: bool,
    /// 編集中のノード（キャッシュに固定する）。
    pub focus: Option<u32>,
    /// バックグラウンド処理（波形のレベルの作り直し・ラウドネスの計測）を少し進める。
    pub work: bool,
    /// スペクトルの要求（2 つまで：前と後。M17 段 4。省けば要求しない）。
    #[serde(default)]
    pub spec: Vec<EditSpecRequestDto>,
    /// スペクトログラムの要求（M17 段 8。見えている区間 `visible` を時間の縮小のレベルで作る。省けば要求しない）。
    #[serde(default)]
    pub spectro: Option<EditSpectroRequestDto>,
    /// 試聴の要求（一時的に外して聞く。M17 段 6。省けば要求しない）。
    #[serde(default)]
    pub audition: Option<EditAuditionRequestDto>,
    /// 圧縮量のレベルの要求（M18 段 5。ノードの表示だけの系列と入力・出力の水準。省けば要求しない）。
    #[serde(default)]
    pub dynamics: Option<EditDynamicsRequestDto>,
}

/// 圧縮量のレベルの要求（M18 段 5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditDynamicsRequestDto {
    /// ノード（出力の時間の写像の連鎖にあるもの。系列を出さないノードなら状態は null）。
    pub node: u32,
    /// 面の幅（CSS の画素）。レベルは Rust が見えている区間とこの幅から選ぶ（1 画素に 1 列以上の最も粗いレベル）。
    pub width: u32,
    /// 作り始め位置（再生位置か、止まっていればカーソル。出力のフレーム）。null は見えている区間の先頭から。
    pub anchor: Option<u64>,
}

/// 試聴の要求（M17 段 6）：ノード `bypass` を外した音を、区間 `spans`（再生の先読み。長い音声だけ使う）で描いて配る。文書は
/// 変えない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditAuditionRequestDto {
    pub bypass: u32,
    pub spans: Vec<EditSpanDto>,
}

/// 試聴の様子（M17 段 6）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditAuditionPhaseDto {
    /// 外した音を配れる（`auditionId` で取る）。
    Ready,
    /// 外した音のストリーミング求解をバックグラウンドで進めている（その間の `auditionId` は `samplesId`：外していない音）。
    Solving { progress: f64 },
    /// 外せない（文書にないノード・外すと出力の形が変わる・計画を作れない）。
    Unavailable,
}

/// 試聴の情報（M17 段 6）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditAuditionDto {
    /// 外すノード。
    pub node: u32,
    pub phase: EditAuditionPhaseDto,
    /// 試聴の値の有効な区間（`/edit/{session}/audition/{auditionId}/pcm/…` で取れる箇所）。
    pub valid: Vec<EditSpanDto>,
    /// 外して聞く音のラウドネス（`edit_measure` の `audition` で要求する。`auditionId` で保持する）。
    pub loudness: EditLoudnessStateDto,
}

impl From<kura_core::edit::editor::audio::audition::AuditionInfo> for EditAuditionDto {
    fn from(a: kura_core::edit::editor::audio::audition::AuditionInfo) -> Self {
        use kura_core::edit::editor::audio::audition::AuditionPhase;
        Self {
            node: a.node.0,
            phase: match a.phase {
                AuditionPhase::Ready => EditAuditionPhaseDto::Ready,
                AuditionPhase::Solving(progress) => EditAuditionPhaseDto::Solving { progress },
                AuditionPhase::Unavailable => EditAuditionPhaseDto::Unavailable,
            },
            valid: a
                .valid
                .into_iter()
                .map(|(start, end)| EditSpanDto { start, end })
                .collect(),
            loudness: a.loudness.into(),
        }
    }
}

/// 計測する音の役（M17 段 6。音量を合わせて聞く）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditMeasureTargetDto {
    /// 今の出力（表示の `samplesId`）。
    Output,
    /// 元（全部のノードを外した計画の出力。入力の全体）。
    Input,
    /// 外して聞く音（`auditionId`。外して聞いていなければ invalid）。
    Audition,
}

impl From<EditMeasureTargetDto> for kura_core::edit::editor::audio::measure::MeasureTarget {
    fn from(t: EditMeasureTargetDto) -> Self {
        match t {
            EditMeasureTargetDto::Output => Self::Output,
            EditMeasureTargetDto::Input => Self::Input,
            EditMeasureTargetDto::Audition => Self::Audition,
        }
    }
}

/// スペクトルのチャンネル（M17 段 4）：番号（0 から）・M・S・和（各チャンネルのパワーの和）。内容のない変種も `{}` の形に
/// する（内部のタグの単位の変種は知らない項目を拒否しない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditSpecChannelDto {
    Index { index: u16 },
    Mid {},
    Side {},
    Sum {},
}

impl From<EditSpecChannelDto> for kura_engine::audio::spec::SpecChannel {
    fn from(c: EditSpecChannelDto) -> Self {
        match c {
            EditSpecChannelDto::Index { index } => Self::Index(index),
            EditSpecChannelDto::Mid {} => Self::Mid,
            EditSpecChannelDto::Side {} => Self::Side,
            EditSpecChannelDto::Sum {} => Self::Sum,
        }
    }
}

impl From<kura_engine::audio::spec::SpecChannel> for EditSpecChannelDto {
    fn from(c: kura_engine::audio::spec::SpecChannel) -> Self {
        use kura_engine::audio::spec::SpecChannel;
        match c {
            SpecChannel::Index(index) => Self::Index { index },
            SpecChannel::Mid => Self::Mid {},
            SpecChannel::Side => Self::Side {},
            SpecChannel::Sum => Self::Sum {},
        }
    }
}

/// スペクトルのポートの向き（ノードの入力＝前・出力＝後）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EditSpecSideDto {
    Input,
    Output,
}

impl From<EditSpecSideDto> for kura_core::edit::editor::audio::spec::SpecSide {
    fn from(s: EditSpecSideDto) -> Self {
        match s {
            EditSpecSideDto::Input => Self::Input,
            EditSpecSideDto::Output => Self::Output,
        }
    }
}

impl From<kura_core::edit::editor::audio::spec::SpecSide> for EditSpecSideDto {
    fn from(s: kura_core::edit::editor::audio::spec::SpecSide) -> Self {
        use kura_core::edit::editor::audio::spec::SpecSide;
        match s {
            SpecSide::Input => Self::Input,
            SpecSide::Output => Self::Output,
        }
    }
}

/// スペクトルの要求 1 つ（M17 段 4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditSpecRequestDto {
    /// ノード（null は文書の出力で、向きは `output`。ノードは出力の時間の写像の連鎖にあるものだけ）。
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    pub channel: EditSpecChannelDto,
    /// 出力のフレームの区間（先のものほど先に作る）。
    pub spans: Vec<EditSpanDto>,
}

/// スペクトログラムのチャンネルの選び方（M17 段 8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum EditSpectroChannelsDto {
    /// チャンネルごとのレーン（波形と同じ。モノラルは 1 レーン）。
    Split {},
    /// 1 つ（和・M・S・各チャンネル）。
    One { channel: EditSpecChannelDto },
}

impl From<EditSpectroChannelsDto> for kura_core::edit::editor::audio::spectro::SpectroChannels {
    fn from(c: EditSpectroChannelsDto) -> Self {
        match c {
            EditSpectroChannelsDto::Split {} => Self::Split,
            EditSpectroChannelsDto::One { channel } => Self::One(channel.into()),
        }
    }
}

/// スペクトログラムの要求（M17 段 8）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditSpectroRequestDto {
    /// ノード（null は文書の出力で、向きは `output`。ノードは出力の時間の写像の連鎖にあるものだけ）。
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    pub channels: EditSpectroChannelsDto,
    /// 面の幅（CSS の画素）。レベルは Rust が見えている区間とこの幅から選ぶ（1 画素に 1 列以上の最も粗いレベル）。
    pub width: u32,
    /// 作り始め位置（再生位置か、止まっていればカーソル。出力のフレーム）。null は見えている区間の先頭から。
    pub anchor: Option<u64>,
}

/// 出力のフレームの区間の変わり。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditSpansChangeDto {
    /// すべて取り直す（最初の表示・形が変わった）。
    All,
    /// この区間だけ取り直す（空なら何も変わっていない）。
    Spans { spans: Vec<EditSpanDto> },
}

impl From<ChangedSpans> for EditSpansChangeDto {
    fn from(c: ChangedSpans) -> Self {
        match c {
            ChangedSpans::All => Self::All,
            ChangedSpans::Spans(s) => Self::Spans {
                spans: s.into_iter().map(span).collect(),
            },
        }
    }
}

fn span((start, end): (u64, u64)) -> EditSpanDto {
    EditSpanDto { start, end }
}

/// 波形のレベルの状態（`/edit/{session}/{rev}/peaks/{bin}/{tile}` の `{rev}` は、この `rev`＝レベルの世代）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditPeaksInfoDto {
    /// 公開した今のレベルの世代（`/edit/{s}/{rev}/peaks/…` に使う番号。なければ null）。文書の rev とは別の数で、セッションの
    /// 中で公開のたびに増え、同じ番号のタイルの内容は変わらない（immutable）。修正している途中（`pending`）は、前の文書のレベルか、
    /// 開いたときの仮のレベル（ライブラリの解析のレベル）のことがある。
    pub rev: Option<u64>,
    /// そのレベルのレート・チャンネル数・長さ。
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// そのレベルが持つレベルのビンのフレーム数（細かい順。ライブラリの粗いレベルだけを仮に出しているときはそのレベルだけ）。
    pub bins: Vec<u32>,
    /// タイル 1 枚のビンの数（1,024）。
    pub tile_bins: u32,
    /// 前に返した世代のレベルから変わった区間（この区間に掛かるタイルを取り直す）。
    pub changed: EditSpansChangeDto,
    /// 修正している途中（古いレベル・仮のレベルを出している。操作が止まったら `work: true` で再要求する）。
    pub pending: bool,
}

impl From<PeaksInfo> for EditPeaksInfoDto {
    fn from(p: PeaksInfo) -> Self {
        Self {
            rev: p.rev,
            rate: p.rate,
            channels: p.channels,
            frames: p.frames,
            bins: p.bins,
            tile_bins: p.tile_bins,
            changed: p.changed.into(),
            pending: p.pending,
        }
    }
}

/// 元への写像の 1 区分（出力の `[outStart, outEnd)` は元の `inStart + round((out − outStart) × inRate / outRate)`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSourcePieceDto {
    pub out_start: u64,
    pub out_end: u64,
    pub in_start: u64,
    pub in_rate: u32,
    pub out_rate: u32,
}

impl From<SourcePiece> for EditSourcePieceDto {
    fn from(p: SourcePiece) -> Self {
        Self {
            out_start: p.out_start,
            out_end: p.out_end,
            in_start: p.in_start,
            in_rate: p.in_rate,
            out_rate: p.out_rate,
        }
    }
}

/// ノードの引数の位置を出力のフレームに写像したもの。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum EditAudioMarksDto {
    /// 切り詰めの枠（このノードを外して入力を出しているときの位置）。
    Trim { start: u64, end: u64 },
    /// フェード。`inEnd`・`outStart` は三角の位置（フェードインの終わり・フェードアウトの始まり）。`inStart`・`outEnd` は
    /// 曲線を引く見かけの始まり・終わり（フェードの区間の写像を延ばした位置。符号つきで、下流で先頭・終わりを切られていれば
    /// 出力の範囲の外）。どれも長さ 0・写像できなければ null（`inStart`・`outEnd` が null なら曲線を描かない）。
    Fade {
        in_start: Option<i64>,
        in_end: Option<u64>,
        out_start: Option<u64>,
        out_end: Option<i64>,
    },
    /// ループの区間。
    Loop { start: u64, end: u64 },
    /// 帯域編集ノードの入力座標から出力フレームへの写像（下流の `audio.trim` / `audio.resample` を反映）。
    BandEdit { map: Vec<EditSourcePieceDto> },
}

impl From<Marks> for EditAudioMarksDto {
    fn from(m: Marks) -> Self {
        match m {
            Marks::Trim { start, end } => Self::Trim { start, end },
            Marks::Fade {
                in_start,
                in_end,
                out_start,
                out_end,
            } => Self::Fade {
                in_start,
                in_end,
                out_start,
                out_end,
            },
            Marks::Loop { start, end } => Self::Loop { start, end },
            Marks::BandEdit { map } => Self::BandEdit {
                map: map.into_iter().map(Into::into).collect(),
            },
        }
    }
}

/// 出力につながるノード 1 つ（入力 → 出力の順）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditAudioNodeDto {
    pub id: u32,
    pub op: String,
    pub enabled: bool,
    /// 入力 0 のレートと長さ（引数の欄で時間とサンプルを変換する）・チャンネルの数（イコライザの曲線・チャンネルの選び方。M17 段 5）。
    pub in_rate: u32,
    pub in_frames: u64,
    pub in_channels: u16,
    /// ハンドルの位置（写像できない・フラグのない操作は null）。
    pub marks: Option<EditAudioMarksDto>,
}

impl From<AudioNodeView> for EditAudioNodeDto {
    fn from(n: AudioNodeView) -> Self {
        Self {
            id: n.id.0,
            op: n.op,
            enabled: n.enabled,
            in_rate: n.in_rate,
            in_frames: n.in_frames,
            in_channels: n.in_channels,
            marks: n.marks.map(Into::into),
        }
    }
}

/// ラウドネスの値（`AssetAudioFactsDto` の同じ名前の欄と同じ意味。計測できない値は null）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLoudnessDto {
    /// 積分ラウドネス（LUFS）。
    pub loudness: Option<f64>,
    /// 積分を計測できなかった理由（`tooShort`・`silent`・`belowGate`・`lowRate`・`nonFinite`）。
    pub loudness_reason: Option<String>,
    /// ラウドネスレンジ（LU）。
    pub loudness_range: Option<f64>,
    /// トゥルーピーク（dBTP）。
    pub true_peak: Option<f64>,
    /// サンプルピーク（dBFS）。
    pub sample_peak: Option<f64>,
}

impl From<LoudnessValues> for EditLoudnessDto {
    fn from(v: LoudnessValues) -> Self {
        Self {
            loudness: v.loudness,
            loudness_reason: v.loudness_reason,
            loudness_range: v.loudness_range,
            true_peak: v.true_peak,
            sample_peak: v.sample_peak,
        }
    }
}

/// ラウドネスの状態（`samplesId` は計測した出力の指紋。今の表示の `samplesId` と違えば古い）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum EditLoudnessStateDto {
    /// まだ計測していない（`edit_measure` で要求する）。
    Idle,
    /// 計測している（バックグラウンド処理で進む）。
    Measuring {
        samples_id: String,
        progress: f64,
    },
    Ready {
        samples_id: String,
        loudness: EditLoudnessDto,
    },
    Failed {
        samples_id: String,
        message: String,
    },
}

impl From<LoudnessState> for EditLoudnessStateDto {
    fn from(s: LoudnessState) -> Self {
        match s {
            LoudnessState::Idle => Self::Idle,
            LoudnessState::Measuring {
                samples_id,
                progress,
            } => Self::Measuring {
                samples_id,
                progress,
            },
            LoudnessState::Ready { samples_id, values } => Self::Ready {
                samples_id,
                loudness: values.into(),
            },
            LoudnessState::Failed {
                samples_id,
                message,
            } => Self::Failed {
                samples_id,
                message,
            },
        }
    }
}

/// マーカー（出力のフレームの位置と名前）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditMarkerDto {
    pub pos: u64,
    pub name: String,
}

/// 音声の表示した結果（`/edit/{session}/{rev}/pcm/{a}-{b}` で、`valid` の区間の PCM を取る）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditAudioViewDto {
    pub rev: u64,
    /// 今の出力のレート・チャンネル数・長さ（フレーム）。
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// 今の出力のループ点（終わりは含まない）。
    #[serde(rename = "loop")]
    pub loop_range: Option<EditSpanDto>,
    pub markers: Vec<EditMarkerDto>,
    /// 出力の指紋（量子化を含む）の先頭 8 バイトの 16 進。PCM の kura チャンクのデコーダ `kura-edit/1:{samplesId}`。
    pub samples_id: String,
    /// 前回の表示から変わった区間（出力のフレーム。この区間の PCM・波形を捨てる）。
    pub changed: EditSpansChangeDto,
    pub meta_changed: bool,
    /// 公開した表示の値の有効な区間（PCM を取れる箇所）。
    pub valid: Vec<EditSpanDto>,
    /// 波形のレベルの状態。
    pub peaks: EditPeaksInfoDto,
    /// 出力のフレームを元のフレームへ写像する区分（写像できなければ null：聞き比べを出さない）。
    pub source_map: Option<Vec<EditSourcePieceDto>>,
    /// 出力につながるノード。
    pub nodes: Vec<EditAudioNodeDto>,
    /// ラウドネスの状態（保持しているもの。`edit_measure` で要求する）。
    pub loudness: EditLoudnessStateDto,
    /// バックグラウンド処理が残っている（操作が止まったら `work: true` で再要求する）。
    pub work: bool,
    /// この `work: true` の要求では、エラー・予算の拒否のためにバックグラウンド処理が 1 チャンクも進まなかった（中止は含めない）。連鎖をやめて
    /// 待ってから再要求する。
    pub work_stalled: bool,
    pub warnings: Vec<Issue>,
    pub drawn_nodes: u64,
    /// 描くのにかかった時間（ミリ秒）。
    pub ms: f64,
    /// ストリーミング求解の進み（0〜1。M17 段 3）。null でなければ、ヘッドの文書のストリーミング求解をバックグラウンドで進めていて、この表示（`rev`）は最後に
    /// 公開した rev の計画で描いたヘッドより古いもの。フロントは古い表示として適用し（手元の値・枠を戻さない）、`work: true` を
    /// 要求し続ける（ドラッグ中も操作が止まったら）。解き終えると新しい rev の表示になる。
    pub solving: Option<f64>,
    /// 要求したスペクトルのポートの状態（M17 段 4。`/edit/{session}/spec/{key}/{channel}/0/{chunk}` でタイルを取る）。
    pub spec: Vec<EditSpecPortDto>,
    /// スペクトログラムの状態（M17 段 8。要求がない・ポートを解けなければ null で、フロントは出力に戻す。
    /// `/edit/{session}/spec/{key}/{channel}/{level}/{tile}` でタイルを取る）。
    pub spectro: Option<EditSpectroDto>,
    /// 圧縮量のレベルの状態（M18 段 5。要求がない・系列を出さないノード・ストリーミング求解の間（保持用の計画にノードがない）は null。
    /// `/edit/{session}/dyn/{key}/{bin}/{tile}` でタイルを取る）。
    pub dynamics: Option<EditDynamicsDto>,
    /// 最後に要求したスペクトルの区間の平均（向きごとに 1 つ）の状態（値は載せない。`ready` になったら `edit_spec_average` を
    /// 再要求すると保持した値が返る。`idle` は出力が変わって予約を捨てたので、再要求する）。
    pub spec_average: Vec<EditSpecAverageStatusDto>,
    /// 鳴らす音の指紋（M17 段 6）。試聴の重ねがなければ `samplesId`。違えば、再生は
    /// `/edit/{session}/audition/{auditionId}/pcm/{a}-{b}`（デコーダ `kura-edit/1:{auditionId}`）を `audition.valid` の区間で取る。
    pub audition_id: String,
    /// 試聴の情報（要求に試聴があるときだけ）。
    pub audition: Option<EditAuditionDto>,
    /// 元のラウドネス（M17 段 6。`edit_measure` の `input` で要求する）。
    pub input_loudness: EditLoudnessStateDto,
}

/// スペクトルの区間の平均の要求（M17 段 4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditSpecAverageRequestDto {
    /// ノード（null は文書の出力で、向きは `output`。ノードは出力の時間の写像の連鎖にあるものだけ）。
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    pub channel: EditSpecChannelDto,
    /// 出力のフレームの区間（中心がこの中に入るフレームを数える）。
    pub start: u64,
    pub end: u64,
}

impl From<EditSpecAverageRequestDto>
    for kura_core::edit::editor::audio::spec_average::SpecAverageRequest
{
    fn from(r: EditSpecAverageRequestDto) -> Self {
        Self {
            node: r.node.map(NodeId),
            side: r.side.into(),
            channel: r.channel.into(),
            start: r.start,
            end: r.end,
        }
    }
}

impl From<kura_core::edit::editor::audio::spec_average::SpecAverageRequest>
    for EditSpecAverageRequestDto
{
    fn from(r: kura_core::edit::editor::audio::spec_average::SpecAverageRequest) -> Self {
        Self {
            node: r.node.map(|n| n.0),
            side: r.side.into(),
            channel: r.channel.into(),
            start: r.start,
            end: r.end,
        }
    }
}

/// スペクトルの区間の平均の状態（M17 段 4）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditSpecAverageDto {
    /// 予約した（バックグラウンド処理で求める。フロントは `work: true` を要求し続ける）。
    Measuring {
        progress: f64,
    },
    /// 帯域ごとの平均（パワーの領域）と最大（dB。−120 で止める）。`frames` が 0 なら空。
    Ready {
        frames: u64,
        mean: Vec<f32>,
        max: Vec<f32>,
    },
    Failed {
        message: String,
    },
}

impl From<kura_core::edit::editor::audio::spec_average::SpecAverageState> for EditSpecAverageDto {
    fn from(s: kura_core::edit::editor::audio::spec_average::SpecAverageState) -> Self {
        use kura_core::edit::editor::audio::spec_average::SpecAverageState;
        match s {
            SpecAverageState::Measuring { progress } => Self::Measuring { progress },
            SpecAverageState::Ready(v) => Self::Ready {
                frames: v.frames,
                mean: v.mean,
                max: v.max,
            },
            SpecAverageState::Failed { message } => Self::Failed { message },
        }
    }
}

/// 表示の情報に載せるスペクトルの区間の平均の状態（値は載せない）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditSpecAveragePhaseDto {
    Idle,
    Measuring { progress: f64 },
    Ready,
    Failed { message: String },
}

/// 最後に要求した区間の状態。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSpecAverageStatusDto {
    pub request: EditSpecAverageRequestDto,
    /// 求めているポートのキー（スペクトルのポートの `key` と同じ）。
    pub key: String,
    pub phase: EditSpecAveragePhaseDto,
}

impl From<kura_core::edit::editor::audio::spec_average::SpecAverageStatus>
    for EditSpecAverageStatusDto
{
    fn from(s: kura_core::edit::editor::audio::spec_average::SpecAverageStatus) -> Self {
        use kura_core::edit::editor::audio::spec_average::SpecAveragePhase;
        Self {
            request: s.request.into(),
            key: s.key,
            phase: match s.phase {
                SpecAveragePhase::Idle => EditSpecAveragePhaseDto::Idle,
                SpecAveragePhase::Measuring { progress } => {
                    EditSpecAveragePhaseDto::Measuring { progress }
                }
                SpecAveragePhase::Ready => EditSpecAveragePhaseDto::Ready,
                SpecAveragePhase::Failed { message } => EditSpecAveragePhaseDto::Failed { message },
            },
        }
    }
}

/// スペクトルのポート 1 つの状態（M17 段 4）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSpecPortDto {
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    pub channel: EditSpecChannelDto,
    /// ポートのキー（32 文字の 16 進。URL に入れる）。
    pub key: String,
    /// ポートのレート・長さ（フレーム）。
    pub rate: u32,
    pub frames: u64,
    /// 式 `kura-spec/1` の窓の大きさ・hop・帯域の数。
    pub n: u32,
    pub hop: u32,
    pub bands: u32,
    /// 出力のフレーム → ポートのフレームの写像の区分（`in` がポート）。
    pub map: Vec<EditSourcePieceDto>,
    /// 1 回の要求で受け付けるチャンクの数（ストアに収まる数。超過分は要求の順で切り、`ready`・`pending` に入らない）。
    pub max_chunks: u64,
    /// ストアにあるチャンクの番号の区間（半開）。
    pub ready: Vec<EditSpanDto>,
    /// まだ作っていないチャンクがある（フロントは `work: true` を要求する）。
    pub pending: bool,
}

impl From<kura_core::edit::editor::audio::spec::SpecPortInfo> for EditSpecPortDto {
    fn from(p: kura_core::edit::editor::audio::spec::SpecPortInfo) -> Self {
        Self {
            node: p.node.map(|n| n.0),
            side: p.side.into(),
            channel: p.channel.into(),
            key: p.key,
            rate: p.rate,
            frames: p.frames,
            n: p.n,
            hop: p.hop,
            bands: p.bands,
            map: p.map.into_iter().map(Into::into).collect(),
            max_chunks: p.max_chunks,
            ready: p.ready.into_iter().map(span).collect(),
            pending: p.pending,
        }
    }
}

/// スペクトログラムの状態（M17 段 8）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSpectroDto {
    pub node: Option<u32>,
    pub side: EditSpecSideDto,
    /// ポートのチャンネルの数。
    pub port_channels: u16,
    /// 作るチャンネル（分けるなら各チャンネルの番号）。選べないチャンネルを要求すると空で、何も作らない（フロントが選び直す）。
    pub channels: Vec<EditSpecChannelDto>,
    /// ポートのキー（32 文字の 16 進。URL に入れる）。
    pub key: String,
    /// ポートのレート・長さ（フレーム）。
    pub rate: u32,
    pub frames: u64,
    /// 式 `kura-spec/1` の窓の大きさ・hop・帯域の数。
    pub n: u32,
    pub hop: u32,
    pub bands: u32,
    /// 出力のフレーム → ポートのフレームの写像の区分（`in` がポート）。
    pub map: Vec<EditSourcePieceDto>,
    /// 選んだ時間の縮小のレベルと、その 1 列の STFT のフレームの数 f（レベルのタイル 1 枚は f チャンク）。
    pub level: u8,
    pub per_column: u64,
    /// ストアにあるレベルのタイルの番号の区間（半開。どのチャンネルもそろったもの）。
    pub ready: Vec<EditSpanDto>,
    /// まだ作っていないタイルがある（フロントは `work: true` を要求する）。
    pub pending: bool,
    /// 要求したチャンクの数と、そのうちそろっている数（「作っています… n%」）。
    pub wanted: u64,
    pub built: u64,
}

impl From<kura_core::edit::editor::audio::spectro::SpectroInfo> for EditSpectroDto {
    fn from(p: kura_core::edit::editor::audio::spectro::SpectroInfo) -> Self {
        Self {
            node: p.node.map(|n| n.0),
            side: p.side.into(),
            port_channels: p.port_channels,
            channels: p.channels.into_iter().map(Into::into).collect(),
            key: p.key,
            rate: p.rate,
            frames: p.frames,
            n: p.n,
            hop: p.hop,
            bands: p.bands,
            map: p.map.into_iter().map(Into::into).collect(),
            level: p.level,
            per_column: p.per_column,
            ready: p.ready.into_iter().map(span).collect(),
            pending: p.pending,
            wanted: p.wanted,
            built: p.built,
        }
    }
}

/// 表示だけの系列の信号（M18 段 5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EditSeriesSignalDto {
    Channel { index: u16 },
    Mid,
    Side,
}

/// 表示だけの系列 1 本が表すもの（M18 段 5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditSeriesSlotDto {
    /// 引数のバンドの番号（0 から。ダイナミック EQ の動くバンド。ダイナミクスは null）。
    pub band: Option<u16>,
    pub signal: EditSeriesSignalDto,
    /// この信号に掛かるか（掛からない枠の値はいつも 0）。
    pub active: bool,
}

impl From<kura_engine::op::SeriesSlot> for EditSeriesSlotDto {
    fn from(s: kura_engine::op::SeriesSlot) -> Self {
        use kura_engine::op::SeriesSignal;
        Self {
            band: s.band,
            signal: match s.signal {
                SeriesSignal::Channel(index) => EditSeriesSignalDto::Channel { index },
                SeriesSignal::Mid => EditSeriesSignalDto::Mid,
                SeriesSignal::Side => EditSeriesSignalDto::Side,
            },
            active: s.active,
        }
    }
}

/// 圧縮量のレベルの状態（M18 段 5）。タイル（`kdy1`）の 1 列は、系列ごとの［最も低い値, 最も高い値］（0.01 dB）と、入力・出力の
/// チャンネルの最大の |サンプル| の dBFS（0.01 dB。無音は −32768）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditDynamicsDto {
    pub node: u32,
    /// ノードの出力のポートのキー（32 文字の 16 進。URL に入れる）。
    pub key: String,
    /// ノードの出力のレート・長さ（フレーム）。
    pub rate: u32,
    pub frames: u64,
    /// ノードの入力・出力のチャンネルの数。
    pub in_channels: u16,
    pub out_channels: u16,
    /// 系列の並び（系列 i が表すもの）。
    pub layout: Vec<EditSeriesSlotDto>,
    /// 出力のフレーム → ノードの出力のフレームの写像の区分（`in` がノードの出力）。
    pub map: Vec<EditSourcePieceDto>,
    /// 見えている区間のために選んだレベルのビン（フレーム）。
    pub bin: u32,
    /// ストアにある、選んだレベルのタイルの番号の区間（半開）。
    pub ready: Vec<EditSpanDto>,
    /// ストアにある、ビン 256 のタイルの番号の区間（メーター。作り始め位置とその次を作る）。
    pub fine: Vec<EditSpanDto>,
    /// まだ作っていないタイルがある（曲の全体の粗いレベルを含む。フロントは `work: true` を要求する）。
    pub pending: bool,
    /// 曲の全体のうち作ったチャンクの、系列の最も低い値・最も高い値（0.01 dB）。作っていなければ null。
    pub extent: Option<EditDbRangeDto>,
    /// 曲の全体を作った（`extent` が全体のもの）。
    pub complete: bool,
}

/// 0.01 dB の範囲（M18 段 5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditDbRangeDto {
    pub low: i16,
    pub high: i16,
}

impl From<kura_core::edit::editor::audio::dynamics::DynamicsInfo> for EditDynamicsDto {
    fn from(d: kura_core::edit::editor::audio::dynamics::DynamicsInfo) -> Self {
        Self {
            node: d.node.0,
            key: d.key,
            rate: d.rate,
            frames: d.frames,
            in_channels: d.in_channels,
            out_channels: d.out_channels,
            layout: d.layout.into_iter().map(Into::into).collect(),
            map: d.map.into_iter().map(Into::into).collect(),
            bin: d.bin,
            ready: d.ready.into_iter().map(span).collect(),
            fine: d.fine.into_iter().map(span).collect(),
            pending: d.pending,
            extent: d.extent.map(|(low, high)| EditDbRangeDto { low, high }),
            complete: d.complete,
        }
    }
}

impl From<AudioViewInfo> for EditAudioViewDto {
    fn from(v: AudioViewInfo) -> Self {
        Self {
            rev: v.rev,
            rate: v.rate,
            channels: v.channels,
            frames: v.frames,
            loop_range: v.loop_range.map(span),
            markers: v
                .markers
                .into_iter()
                .map(|(pos, name)| EditMarkerDto { pos, name })
                .collect(),
            samples_id: v.samples_id,
            changed: v.changed.into(),
            meta_changed: v.meta_changed,
            valid: v.valid.into_iter().map(span).collect(),
            peaks: v.peaks.into(),
            source_map: v
                .source_map
                .map(|m| m.into_iter().map(Into::into).collect()),
            nodes: v.nodes.into_iter().map(Into::into).collect(),
            loudness: v.loudness.into(),
            work: v.work,
            work_stalled: v.work_stalled,
            warnings: v.warnings,
            drawn_nodes: v.drawn_nodes,
            ms: v.ms,
            solving: v.solving,
            spec: v.spec.into_iter().map(Into::into).collect(),
            spectro: v.spectro.map(Into::into),
            dynamics: v.dynamics.map(Into::into),
            spec_average: v.spec_average.into_iter().map(Into::into).collect(),
            audition_id: v.audition_id,
            audition: v.audition.map(Into::into),
            input_loudness: v.input_loudness.into(),
        }
    }
}

/// 音声の元の形。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct EditAudioSourceDto {
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// 元のファイルのサンプルのビット数（分かれば）と浮動小数か。
    pub bits: Option<u16>,
    pub float: bool,
    /// 元のループ点。
    #[serde(rename = "loop")]
    pub loop_range: Option<EditSpanDto>,
    /// 値を読んだデコーダの識別子。
    pub decoder: String,
    /// 遅延のソースで開いた（全体を読んでいない）。
    pub lazy: bool,
}

impl From<AudioSourceInfo> for EditAudioSourceDto {
    fn from(a: AudioSourceInfo) -> Self {
        Self {
            rate: a.rate,
            channels: a.channels,
            frames: a.frames,
            bits: a.bits,
            float: a.float,
            loop_range: a.loop_range.map(span),
            decoder: a.decoder,
            lazy: a.lazy,
        }
    }
}

/// 音声の長さ（フレームと標本化周波数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct EditAudioLengthDto {
    pub frames: u64,
    pub rate: u32,
}

impl From<AudioLength> for EditAudioLengthDto {
    fn from(l: AudioLength) -> Self {
        Self {
            frames: l.frames,
            rate: l.rate,
        }
    }
}

/// 保存の前（アイテムの今）と後の音声の長さ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct EditAudioLengthsDto {
    pub before: EditAudioLengthDto,
    pub after: EditAudioLengthDto,
}

/// イコライザ（`audio.eq` v2）の範囲と既定（M17 段 5・M18 段 4。フロントのスペクトルの面・バンドの表は手動でコピーせずにこれを読む）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqLimitsDto {
    /// バンドの数・2 次の段の数の上限。
    pub max_bands: u32,
    pub max_sections: u32,
    /// 周波数の範囲（Hz）と、止める上限（レートに対する比）。
    pub freq_min: f64,
    pub freq_max: f64,
    pub nyquist_guard: f64,
    /// 利得の範囲（±dB。バンドと出力）。
    pub gain_max: f64,
    /// Q の範囲とシェルフの上限・既定。
    pub q_min: f64,
    pub q_max: f64,
    pub shelf_q_max: f64,
    pub default_q: f64,
    /// カットの傾き（dB/oct）と既定。
    pub slopes: Vec<u32>,
    pub default_slope: u32,
    /// 動くバンド（ベル・シェルフの `dynamic`。M18 段 4）の範囲と既定。
    pub dynamic: EditEqDynamicLimitsDto,
}

/// 動くバンドの範囲（しきい値・幅（±）・attack・release・比）と既定。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqDynamicLimitsDto {
    pub threshold_min: f64,
    pub threshold_max: f64,
    pub range_max: f64,
    pub attack_min: f64,
    pub attack_max: f64,
    pub release_min: f64,
    pub release_max: f64,
    pub ratio_min: f64,
    pub ratio_max: f64,
    pub default_threshold: f64,
    pub default_range: f64,
    pub default_attack: f64,
    pub default_release: f64,
    pub default_ratio: f64,
}

/// `EQ_LIMITS` の値。
pub fn eq_limits() -> EditEqLimitsDto {
    use kura_engine::ops::audio::eq as e;
    EditEqLimitsDto {
        max_bands: e::MAX_BANDS as u32,
        max_sections: e::MAX_SECTIONS as u32,
        freq_min: e::FREQ_MIN,
        freq_max: e::FREQ_MAX,
        nyquist_guard: e::NYQUIST_GUARD,
        gain_max: e::GAIN_MAX,
        q_min: e::Q_MIN,
        q_max: e::Q_MAX,
        shelf_q_max: e::SHELF_Q_MAX,
        default_q: e::DEFAULT_Q,
        slopes: e::SLOPES.to_vec(),
        default_slope: e::DEFAULT_SLOPE,
        dynamic: EditEqDynamicLimitsDto {
            threshold_min: e::DYN_THRESHOLD_MIN,
            threshold_max: e::DYN_THRESHOLD_MAX,
            range_max: e::DYN_RANGE_MAX,
            attack_min: e::DYN_ATTACK_MIN,
            attack_max: e::DYN_ATTACK_MAX,
            release_min: e::DYN_RELEASE_MIN,
            release_max: e::DYN_RELEASE_MAX,
            ratio_min: e::DYN_RATIO_MIN,
            ratio_max: e::DYN_RATIO_MAX,
            default_threshold: e::DYN_DEFAULT.threshold_db,
            default_range: e::DYN_DEFAULT.range_db,
            default_attack: e::DYN_DEFAULT.attack_ms,
            default_release: e::DYN_DEFAULT.release_ms,
            default_ratio: e::DYN_DEFAULT.ratio,
        },
    }
}

/// ゼロ交差に寄せた位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct EditSnapDto {
    /// 寄せた位置（見つからなければ要求した位置）。
    pub frame: u64,
    pub found: bool,
}

/// スマート・ループ点探索の結果（M34b）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditLoopSnapDto {
    pub start: u64,
    pub end: u64,
    pub correlation: f64,
    pub head_rev: u64,
}

/// イコライザの曲線のバンド 1 つ（M17 段 2）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqBandCurveDto {
    /// 引数のバンドの番号（外した・段のないバンドは出さない）。
    pub index: u32,
    /// `freqs` の点ごとの利得（dB）。
    pub db: Vec<f64>,
    /// 段の係数 `[b0, b1, b2, a1, a2]`。
    pub sections: Vec<Vec<f64>>,
}

/// イコライザの曲線（M17 段 2。`edit_eq_curve`）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqCurveDto {
    /// 周波数（Hz。20 Hz〜ナイキストの対数の格子）。
    pub freqs: Vec<f64>,
    /// 合成（全バンドの和 ＋ 出力の利得。dB。直線位相は全バンドの目標を掛けた FIR の実際の応答）。
    pub total: Vec<f64>,
    pub bands: Vec<EditEqBandCurveDto>,
    /// 直線位相の FIR（M17 段 7。最小位相・段がないときは null）。
    pub fir: Option<EditEqFirDto>,
}

/// 直線位相の FIR の長さ・遅れ（M17 段 7。前のリンギングと上限の一言に使う）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqFirDto {
    /// タップの数。
    pub taps: u32,
    /// 遅れ（フレーム。音の前の揺れ（前のリンギング）の最大の長さ。出力では補ってある）。
    pub delay_frames: u32,
    /// 長さの上限に届いた（低い帯域の形が目標から少しずれる）。
    pub capped: bool,
}

/// イコライザの曲線の要求（M17 段 2）。
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqCurveRequestDto {
    /// `audio.eq` の引数（ドラッグの仮の値でよい）。
    #[specta(type = JsonValue)]
    pub params: serde_json::Value,
    /// そのノードの入力のレート（表示の `nodes[].inRate`）。
    pub rate: u32,
    pub channels: u16,
    /// 点の数（2〜2,048）。
    pub points: u32,
}

/// 音声エディタの無音自動トリムの要求（M27 段 3）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditAudioAutoTrimSilenceRequestDto {
    /// 無音とみなす閾値（dBFS、−120.0〜0.0。省略時は −60.0 dBFS）。
    #[serde(default)]
    pub threshold_db: Option<f64>,
    /// 削る対象とみなす最小無音長（ミリ秒。省略時は 0 ms）。
    #[serde(default)]
    pub min_ms: Option<u32>,
    /// 音の前後へ残す余白（ミリ秒。省略時は 0 ms）。
    #[serde(default)]
    pub pad_ms: Option<u32>,
}

impl From<EditAudioAutoTrimSilenceRequestDto> for AutoTrimSilenceParams {
    fn from(r: EditAudioAutoTrimSilenceRequestDto) -> Self {
        Self {
            threshold_db: r.threshold_db,
            min_ms: r.min_ms,
            pad_ms: r.pad_ms,
        }
    }
}

/// 音声エディタの無音自動トリムの結果（M27 段 3）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum EditAudioAutoTrimSilenceOutcomeDto {
    /// 前後の無音を `Dim::Exact` な `audio.trim` 1 操作として確定した。
    Applied {
        start: u64,
        end: u64,
        original_frames: u64,
        trimmed_frames: u64,
        rate: u32,
        result: Box<EditStepResultDto>,
    },
    /// 全体が無音のためトリムできなかった（文書・履歴は無変更）。
    AllSilent {
        status: EditStatusDto,
        notices: Vec<String>,
    },
    /// 前後に削る無音が見つからなかった（文書・履歴は無変更）。
    NoChange {
        status: EditStatusDto,
        notices: Vec<String>,
    },
}

impl From<AutoTrimSilenceOutcome> for EditAudioAutoTrimSilenceOutcomeDto {
    fn from(o: AutoTrimSilenceOutcome) -> Self {
        match o {
            AutoTrimSilenceOutcome::Applied {
                start,
                end,
                original_frames,
                trimmed_frames,
                rate,
                result,
            } => Self::Applied {
                start,
                end,
                original_frames,
                trimmed_frames,
                rate,
                result: Box::new((*result).into()),
            },
            AutoTrimSilenceOutcome::AllSilent { status, notices } => Self::AllSilent {
                status: status.into(),
                notices,
            },
            AutoTrimSilenceOutcome::NoChange { status, notices } => Self::NoChange {
                status: status.into(),
                notices,
            },
        }
    }
}

/// EQ マッチのリファレンス音声指定（M34a）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum EditEqMatchReferenceDto {
    /// ライブラリ内の音声アイテム。
    Item { item_id: String },
    /// 外部の音声ファイル（絶対パス）。
    File { path: String },
}

impl From<EditEqMatchReferenceDto> for EqMatchReference {
    fn from(r: EditEqMatchReferenceDto) -> Self {
        match r {
            EditEqMatchReferenceDto::Item { item_id } => Self::Item { item_id },
            EditEqMatchReferenceDto::File { path } => Self::File { path },
        }
    }
}

/// EQ マッチの計算要求（M34a）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditEqMatchRequestDto {
    /// 対象の `audio.eq` ノード ID（省略時は出力ポートを解析して新規ノード向けバンドを返す）。
    #[serde(default)]
    pub node_id: Option<u32>,
    pub reference: EditEqMatchReferenceDto,
    /// 適用強度（0.0..=1.0。省略時は 0.75）。
    #[serde(default)]
    pub strength: Option<f64>,
    /// 最大バンド数（4..=16。省略時は 10）。
    #[serde(default)]
    pub max_bands: Option<u8>,
    /// 最大ゲイン幅（dB、上限 24.0。省略時は 18.0）。
    #[serde(default)]
    pub max_gain_db: Option<f64>,
    /// ターゲット側の解析範囲（出力フレーム `[start, end)`）。
    #[serde(default)]
    pub range: Option<EditSpanDto>,
}

impl From<EditEqMatchRequestDto> for EqMatchRequest {
    fn from(r: EditEqMatchRequestDto) -> Self {
        Self {
            node_id: r.node_id.map(NodeId),
            reference: r.reference.into(),
            strength: r.strength.unwrap_or(DEFAULT_STRENGTH),
            max_bands: r.max_bands.unwrap_or(DEFAULT_MAX_BANDS),
            max_gain_db: r.max_gain_db.unwrap_or(DEFAULT_MAX_GAIN_DB),
            range: r.range.map(|s| (s.start, s.end)),
        }
    }
}

/// EQ マッチの計算結果（M34a）。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EditEqMatchResultDto {
    /// `audio.eq` v2 の `bands` 引数へそのまま渡せるバンド列。
    #[specta(type = Vec<JsonValue>)]
    pub bands: Vec<serde_json::Value>,
    /// プレビュー用の対数周波数グリッド（Hz）。
    pub freqs_hz: Vec<f64>,
    /// 目標差分カーブ（dB）。
    pub diff_db: Vec<f64>,
    /// フィット済み `audio.eq` v2 実応答カーブ（dB）。
    pub fitted_db: Vec<f64>,
    /// −70 dB フロアを通過した有効帯域数。
    pub active_band_count: u32,
    /// リファレンス音声のサンプルレート（Hz）。
    pub reference_rate: u32,
    /// ターゲット音声のサンプルレート（Hz）。
    pub target_rate: u32,
    /// 解析に使った確定済みの文書リビジョン（`head_rev`）。フロントの陳腐化検知に使う。
    pub head_rev: u64,
    /// 無音・帯域不足などの注意メッセージ。
    pub warning: Option<String>,
}

impl TryFrom<EqMatchResult> for EditEqMatchResultDto {
    type Error = serde_json::Error;

    fn try_from(r: EqMatchResult) -> Result<Self, Self::Error> {
        let bands = r
            .bands
            .into_iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            bands,
            freqs_hz: r.freqs_hz,
            diff_db: r.diff_db,
            fitted_db: r.fitted_db,
            active_band_count: r.active_band_count,
            reference_rate: r.reference_rate,
            target_rate: r.target_rate,
            head_rev: r.head_rev,
            warning: r.warning,
        })
    }
}
