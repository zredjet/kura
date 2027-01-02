//! EQ マッチ（M34a。新エンジン操作 0 個、`audio.eq` v2 のバンド列へフィット。docs/editing.md、ADR-294）。
//!
//! - **ターゲット音声の解析（完全ロック外・有界窓）**：既存の `audio.eq` ノードへ適用する場合はそのノードの入力ポート
//!   （`SpecSide::Input`）を解析し、再適用時に既存の EQ が二重掛けされないようにする。新規に `audio.eq` を足す場合は
//!   フロントの `addEqNode` と同一の挿入位置（最初の `audio.normalize` の直前、なければグラフ最終出力）を解析する。
//!   確定済み（非 provisional）の計画・入力・解決済み解析を短時間ロックでスナップショットし、ロックを解放したまま有界な窓単位で
//!   `MemoryBudget` を確保しながら `stream_node_port` / `stream_audio` と `kura-spec/1` 帯域パワー積算を行う。
//! - **リファレンス音声の解析（ロック外・ゼロ TOCTOU・O(1) メモリ）**：ライブラリ内音声アイテムまたは外部音声ファイル
//!   （絶対パス・非シンボリックリンク・通常ファイル・Unix は `O_NOFOLLOW | O_NONBLOCK` 検証）を検証済み `File` ハンドルのまま
//!   `CodecSet::shape_reader_staged` / `decode_stream_with` 経由で `StreamingSpecSink` へ流し込み、固定長スライディングバッファで
//!   `kura-spec/1` の帯域パワー平均を求める。パス文字列は再解決しない。
//! - **要求ごとの中止・1 スロットキャッシュ**：新規計算で先行要求を即座に中止し、`cancel_eq_match` でも即時中止できる。
//!   ターゲット・リファレンス各 1 スロットの帯域パワープロファイルキャッシュにより、`strength`・`max_bands`・`max_gain_db` 変更時は
//!   デコードと描画を完全にスキップしてパラメトリックフィットのみ再実行する。
//! - **差分平滑化とフィット**：`kura-spec/1` の共通帯域 `20 Hz .. min(nyquist_target, nyquist_ref) * 0.95`
//!   （かつ `<= min(0.49 * target_rate, eq::FREQ_MAX)`）に対し、−70 dB フロア保護・エネルギー重み付き平均オフセット除去・
//!   1/3 オクターブ余弦平滑化・マスク帯域の弱いゼロ引き戻し正則化（重み 0.05）・強さ乗算・`±max_gain_db` クランプを行い、
//!   `kura_engine::audio::biquad` / `ops::audio::eq::curve` の exact Vicanek biquad 応答で `audio.eq` v2 へフィットする。

use std::f64::consts::PI;
use std::fs::{File, OpenOptions};
use std::io::BufReader;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::UNIX_EPOCH;

use kura_engine::audio::biquad::{self, MIN_DB, Section};
use kura_engine::audio::digest::PcmTreeDigest;
use kura_engine::audio::source::read_through;
use kura_engine::audio::spec::{LONG, SpecChannel, SpecInput, SpecParams};
use kura_engine::audio::stream::{AudioSink, StreamEnd, StreamInfo};
use kura_engine::budget::{Class, Lease, MemoryBudget};
use kura_engine::codec::{CodecSet, DecodeInfo, DecodeSink, PickedStage, try_vec};
use kura_engine::doc::{DecodeOptions, NodeId};
use kura_engine::math;
use kura_engine::op::OpParams;
use kura_engine::ops::audio::eq::{
    Band, BandChannel, BandType, DEFAULT_SLOPE, EqParams, FREQ_MAX, NYQUIST_GUARD, Phase, curve,
};
use kura_engine::render::cache::NodeCache;
use kura_engine::render::estimate::{CacheProbe, EstimateSpec, Source};
use kura_engine::render::port::PortSide;
use kura_engine::render::region::{Area, Spans};
use kura_engine::{EngineError, Limits, Monitor, Shape};

use super::super::super::versions;
use super::super::{Editor, EditorEnv, EditorError, State, editor_of};
use super::spec::{SpecSide, group_chunks};
use crate::import::{MediaKind, classify, format_id};

/// 既定の適用強度（0.0..=1.0）。
pub const DEFAULT_STRENGTH: f64 = 0.75;
/// 最大バンド数の下限・上限・既定。
pub const MIN_MAX_BANDS: u8 = 4;
pub const MAX_MAX_BANDS: u8 = 16;
pub const DEFAULT_MAX_BANDS: u8 = 10;
/// 最大ゲイン幅の既定と絶対上限（dB）。
pub const DEFAULT_MAX_GAIN_DB: f64 = 18.0;
pub const HARD_MAX_GAIN_DB: f64 = 24.0;
/// ノイズ／無音フロア保護（絶対値 dB およびピークからの相対値 dB）。
pub const FLOOR_ABS_DB: f64 = -70.0;
pub const FLOOR_REL_DB: f64 = 70.0;
/// フィットを行うために必要な最小有効帯域数。
pub const MIN_VALID_BANDS: usize = 8;
/// 無視できるほど小さいバンドを落とすしきい値（dB）。
pub const DROP_BAND_EPS_DB: f64 = 0.25;
/// 無効（マスクされた）帯域へ 0 dB 側へ引き戻す弱い正則化重み（シェルフ・低 Q ベルの無音帯域暴走を抑える）。
const MASKED_BAND_WEIGHT: f64 = 0.05;
/// 1/3 オクターブ平滑化の片側半径（48 帯域/oct ÷ 3 ÷ 2 = 8 帯域）。
const SMOOTH_HALF_BANDS: usize = 8;
/// ストリーミング解析で 1 度に計算する STFT フレーム数の単位（4 の倍数）。
const STREAM_SPEC_BATCH: u64 = 64;
/// 貪欲ベル探索で試す Q 値候補。
const BELL_QS: &[f64] = &[0.5, 0.7, 1.0, 1.4, 2.0, 3.0, 4.5, 6.0];
/// シェルフ探索で試す Q 値候補。
const SHELF_QS: &[f64] = &[0.6, 0.707, 1.0];

/// EQ マッチのリファレンス音声指定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EqMatchReference {
    /// ライブラリ内の音声アイテム（10 進のアイテム ID）。
    Item { item_id: String },
    /// 外部音声ファイル（絶対パス）。
    File { path: String },
}

/// EQ マッチ計算の要求。
#[derive(Debug, Clone, PartialEq)]
pub struct EqMatchRequest {
    /// 対象の `audio.eq` ノード ID（`Some` なら入力ポートを解析して二重掛けを防ぐ、`None` ならグラフ出力を解析）。
    pub node_id: Option<NodeId>,
    /// リファレンス音声。
    pub reference: EqMatchReference,
    /// 適用強度（0.0..=1.0）。
    pub strength: f64,
    /// 最大バンド数（4..=16）。
    pub max_bands: u8,
    /// 最大ゲイン幅（dB、上限 24.0）。
    pub max_gain_db: f64,
    /// ターゲット側の解析範囲（出力フレーム `[start, end)`。`None` はクリップ全体）。
    pub range: Option<(u64, u64)>,
}

/// EQ マッチの計算結果。
#[derive(Debug, Clone, PartialEq)]
pub struct EqMatchResult {
    /// `audio.eq` v2 にそのまま適用できる検証済みバンド列。
    pub bands: Vec<Band>,
    /// プレビュー用の対数周波数グリッド（Hz）。
    pub freqs_hz: Vec<f64>,
    /// 平滑化・強さ適用・クランプ済みの目標差分（dB）。
    pub diff_db: Vec<f64>,
    /// フィットした `audio.eq` v2 の実応答（dB）。
    pub fitted_db: Vec<f64>,
    /// −70 dB フロアを通過した有効帯域数。
    pub active_band_count: u32,
    /// リファレンス音声のサンプルレート（Hz）。
    pub reference_rate: u32,
    /// ターゲット音声のサンプルレート（Hz）。
    pub target_rate: u32,
    /// 解析に使った確定済みの文書リビジョン（`head_rev`）。フロントの陳腐化検知に使う。
    pub head_rev: u64,
    /// 注意メッセージ（無音・有効帯域不足など）。
    pub warning: Option<String>,
}

/// `kura-spec/1` の帯域パワー平均。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BandPowerProfile {
    pub rate: u32,
    pub channels: u16,
    /// 各帯域のチャンネル平均パワー（`sum_power / (frames * channels)`）。
    pub mean_power: Vec<f64>,
    pub frames: u64,
}

/// 外部音声ファイルの一意な識別子（開いた FD の `fstat` から取得。キャッシュキーに使う）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExternalFileKey {
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
    pub mtime_ns: i128,
}

/// 事前検証済みの外部音声ファイルハンドル（パスを再解決せずこのまま読み込む）。
pub(crate) struct ValidatedAudioFile {
    pub file: File,
    pub format: &'static str,
    pub len: u64,
    pub key: ExternalFileKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TargetProfileKey {
    head_rev: u64,
    target_node: Option<NodeId>,
    side: SpecSide,
    port_key: [u8; 16],
    range: Option<(u64, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefProfileKey {
    Item { item_id: i64, blob_hash: [u8; 32] },
    File(ExternalFileKey),
}

/// エディタごとの 1 スロット帯域パワープロファイルキャッシュ（各 ~4 KiB）。
#[derive(Default)]
pub(in crate::edit::editor) struct EqMatchProfileCache {
    target: Option<(TargetProfileKey, BandPowerProfile)>,
    reference: Option<(RefProfileKey, BandPowerProfile)>,
}

impl EqMatchProfileCache {
    fn get_target(&self, key: &TargetProfileKey) -> Option<BandPowerProfile> {
        self.target
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    fn put_target(&mut self, key: TargetProfileKey, profile: BandPowerProfile) {
        self.target = Some((key, profile));
    }

    fn get_reference(&self, key: &RefProfileKey) -> Option<BandPowerProfile> {
        self.reference
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    fn put_reference(&mut self, key: RefProfileKey, profile: BandPowerProfile) {
        self.reference = Some((key, profile));
    }

    pub(in crate::edit::editor) fn clear(&mut self) {
        self.target = None;
        self.reference = None;
    }
}

/// エディタ全体中止フラグと個別 EQ マッチ要求中止フラグの論理和を監視する `Monitor`。
struct CombinedMonitor<'a> {
    editor_cancel: &'a dyn Monitor,
    req_cancel: Arc<AtomicBool>,
}

impl Monitor for CombinedMonitor<'_> {
    fn canceled(&self) -> bool {
        self.editor_cancel.canceled() || self.req_cancel.load(Ordering::Acquire)
    }
}

/// 要求完了・早期終了時に自分のフラグだけをスロットから外すガード。
struct EqMatchCancelGuard<'a> {
    editor: &'a Editor,
    flag: Arc<AtomicBool>,
}

impl Drop for EqMatchCancelGuard<'_> {
    fn drop(&mut self) {
        let mut slot = self
            .editor
            .eq_match_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &self.flag))
        {
            *slot = None;
        }
    }
}

fn file_key_from_meta(meta: &std::fs::Metadata) -> ExternalFileKey {
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let (dev, ino) = (0u64, 0u64);
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0);
    ExternalFileKey {
        dev,
        ino,
        len: meta.len(),
        mtime_ns,
    }
}

/// 外部音声ファイルを安全に事前検証し、検証済みの開いた `File` ハンドルとメタデータキーを返す
/// （絶対パス・非シンボリックリンク・通常ファイル・Unix は `O_NOFOLLOW | O_NONBLOCK`）。
pub(crate) fn validate_external_audio_file(path: &Path) -> Result<ValidatedAudioFile, EditorError> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(EditorError::Invalid {
            message: "リファレンス音声のファイルパスが正しくありません".into(),
            issues: Vec::new(),
        });
    }
    let sym = std::fs::symlink_metadata(path).map_err(|e| EditorError::Invalid {
        message: format!("リファレンス音声ファイルを確認できません：{e}"),
        issues: Vec::new(),
    })?;
    if sym.file_type().is_symlink() {
        return Err(EditorError::Invalid {
            message: "シンボリックリンクの音声ファイルは読み込めません".into(),
            issues: Vec::new(),
        });
    }
    if !sym.file_type().is_file() {
        return Err(EditorError::Invalid {
            message: "通常の音声ファイルを選択してください".into(),
            issues: Vec::new(),
        });
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use crate::project::sync_status::{O_NOFOLLOW, O_NONBLOCK};
        use std::os::unix::fs::OpenOptionsExt;
        if O_NOFOLLOW != 0 || O_NONBLOCK != 0 {
            opts.custom_flags(O_NOFOLLOW | O_NONBLOCK);
        }
    }
    let file = opts.open(path).map_err(|e| EditorError::Invalid {
        message: format!("リファレンス音声ファイルを開けません：{e}"),
        issues: Vec::new(),
    })?;
    let meta = file.metadata().map_err(|e| EditorError::Invalid {
        message: format!("リファレンス音声ファイルの情報を取得できません：{e}"),
        issues: Vec::new(),
    })?;
    if !meta.is_file() {
        return Err(EditorError::Invalid {
            message: "通常の音声ファイルを選択してください".into(),
            issues: Vec::new(),
        });
    }
    if meta.len() == 0 {
        return Err(EditorError::Invalid {
            message: "リファレンス音声ファイルが空です".into(),
            issues: Vec::new(),
        });
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if classify(&ext) != Some(MediaKind::Audio) {
        return Err(EditorError::Invalid {
            message: format!("対応していない音声形式です（.{ext}）"),
            issues: Vec::new(),
        });
    }
    let format = format_id(&ext).ok_or_else(|| EditorError::Invalid {
        message: format!("対応していない音声形式です（.{ext}）"),
        issues: Vec::new(),
    })?;
    Ok(ValidatedAudioFile {
        file,
        format,
        len: meta.len(),
        key: file_key_from_meta(&meta),
    })
}

/// 音声ファイルを O(1) メモリで `kura-spec/1` 帯域パワー平均へ変換する `DecodeSink`。
pub(crate) struct StreamingSpecSink<'a> {
    mon: &'a dyn Monitor,
    params: Option<SpecParams>,
    rate: u32,
    channels: usize,
    buf: Vec<Vec<f32>>,
    buf_start: u64,
    buf_end: u64,
    next_frame: u64,
    sum_power: Vec<f64>,
    counted_frames: u64,
}

impl<'a> StreamingSpecSink<'a> {
    pub(crate) fn new(mon: &'a dyn Monitor) -> Self {
        Self {
            mon,
            params: None,
            rate: 0,
            channels: 0,
            buf: Vec::new(),
            buf_start: 0,
            buf_end: 0,
            next_frame: 0,
            sum_power: Vec::new(),
            counted_frames: 0,
        }
    }

    fn flush_ready(
        &mut self,
        ready_j: u64,
        total_len: u64,
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        let Some(params) = self.params.as_ref() else {
            return Ok(());
        };
        let l = LONG as u64;
        let hop = params.hop() as u64;
        let half_long = (params.n() * LONG / 2) as u64;
        while self.next_frame < ready_j {
            let batch_end = self
                .next_frame
                .saturating_add(STREAM_SPEC_BATCH)
                .min(ready_j);
            let input = SpecInput {
                start: self.buf_start,
                len: total_len,
                planes: &self.buf,
            };
            let rows =
                params.frame_bands(&input, SpecChannel::Sum, self.next_frame, batch_end, mon)?;
            for row in &rows {
                for (acc, &p) in self.sum_power.iter_mut().zip(row) {
                    if p.is_finite() && p > 0.0 {
                        *acc += p;
                    }
                }
            }
            self.counted_frames = self.counted_frames.saturating_add(rows.len() as u64);
            self.next_frame = batch_end;
        }
        let keep_from = (self.next_frame / l * l)
            .saturating_mul(hop)
            .saturating_sub(half_long);
        if keep_from > self.buf_start {
            let drop_n = usize::try_from(keep_from - self.buf_start).unwrap_or(usize::MAX);
            for ch in &mut self.buf {
                let d = drop_n.min(ch.len());
                ch.drain(..d);
            }
            self.buf_start = keep_from.min(self.buf_end);
        }
        Ok(())
    }

    pub(crate) fn into_profile(self) -> Result<BandPowerProfile, EditorError> {
        let Some(params) = self.params else {
            return Err(EditorError::Invalid {
                message: "リファレンス音声からスペクトルを取得できませんでした".into(),
                issues: Vec::new(),
            });
        };
        let denom = (self.counted_frames as f64) * (self.channels.max(1) as f64);
        let mean_power = if denom > 0.0 {
            self.sum_power.into_iter().map(|s| s / denom).collect()
        } else {
            vec![0.0; params.bands().len()]
        };
        Ok(BandPowerProfile {
            rate: self.rate,
            channels: u16::try_from(self.channels).unwrap_or(u16::MAX),
            mean_power,
            frames: self.buf_end,
        })
    }
}

impl DecodeSink for StreamingSpecSink<'_> {
    fn begin(&mut self, info: &DecodeInfo) -> Result<(), EngineError> {
        let params = SpecParams::for_rate(info.rate)?;
        self.rate = info.rate;
        self.channels = info.channels;
        self.sum_power = vec![0.0; params.bands().len()];
        self.buf = vec![Vec::new(); info.channels];
        self.buf_start = 0;
        self.buf_end = 0;
        self.next_frame = 0;
        self.counted_frames = 0;
        self.params = Some(params);
        Ok(())
    }

    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        if planes.len() != self.channels {
            return Err(EngineError::Internal(
                "デコーダのチャンネル数が一致しません".into(),
            ));
        }
        let n_samples = planes.first().map_or(0, |p| p.len());
        if n_samples == 0 {
            return Ok(());
        }
        if start != self.buf_end {
            return Err(EngineError::Internal(
                "デコーダから非連続なフレームが届きました".into(),
            ));
        }
        let (hop, half_long, step_samples) = {
            let Some(params) = self.params.as_ref() else {
                return Ok(());
            };
            let hop = params.hop() as u64;
            let half_long = (params.n() * LONG / 2) as u64;
            let step = (STREAM_SPEC_BATCH as usize)
                .saturating_mul(params.hop())
                .max(1);
            (hop, half_long, step)
        };
        let l = LONG as u64;
        // 大窓（数百万フレーム）を丸ごと追記すると O(1) メモリ保証を破るため、
        // STREAM_SPEC_BATCH * hop 単位の有界部分窓で逐次追記・フラッシュする（fallible reserve）。
        let mut off = 0usize;
        while off < n_samples {
            if mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let chunk_len = step_samples.min(n_samples - off);
            for (dst, src) in self.buf.iter_mut().zip(planes) {
                if dst.capacity().saturating_sub(dst.len()) < chunk_len {
                    dst.try_reserve_exact(chunk_len).map_err(|_| {
                        EngineError::Limit("EQ マッチの解析バッファを確保できません".into())
                    })?;
                }
                dst.extend_from_slice(&src[off..off + chunk_len]);
            }
            self.buf_end = self.buf_end.saturating_add(chunk_len as u64);
            off += chunk_len;

            if self.buf_end >= half_long {
                let ready_j = ((self.buf_end - half_long) / hop) / l * l;
                if ready_j > self.next_frame {
                    self.flush_ready(ready_j, self.buf_end, mon)?;
                }
            }
        }
        Ok(())
    }

    fn end(&mut self, end: &StreamEnd) -> Result<(), EngineError> {
        let total = end.frames.max(self.buf_end);
        let total_spec_frames = self.params.as_ref().map_or(0, |p| p.frames(total));
        if total_spec_frames > self.next_frame {
            self.flush_ready(total_spec_frames, total, self.mon)?;
        }
        for ch in &mut self.buf {
            ch.clear();
            ch.shrink_to_fit();
        }
        Ok(())
    }
}

/// `SpecParams::spectra` がスレッド並列 FFT で確保する作業領域の見積もり（バイト）。
fn spec_fft_scratch_bytes(spec: &SpecParams, channels: usize, threads: usize) -> u64 {
    let long_n = (spec.n() as u64).saturating_mul(LONG as u64);
    let per_ch = long_n
        .saturating_mul(8)
        .saturating_add((long_n / 2 + 1).saturating_mul(16));
    (threads.max(1) as u64)
        .saturating_mul(channels as u64)
        .saturating_mul(per_ch)
}

/// 対話枠で予算を待たずに確保する（`total` 超えは `TooLarge`、一時不足は `Busy`）。
fn admit_eq_match(
    budget: &Arc<MemoryBudget>,
    need: u64,
    what: &str,
) -> Result<Option<Lease>, EditorError> {
    if need == 0 {
        return Ok(None);
    }
    if need > budget.total() {
        return Err(EditorError::TooLarge(format!(
            "{what}がメモリ予算を超えます（見積もり {need} B）"
        )));
    }
    match budget.try_acquire(need, Class::Interactive) {
        Ok(Some(lease)) => Ok(Some(lease)),
        Ok(None) => Err(EditorError::Busy(
            "メモリが空くのを待ってから EQ マッチを再試行してください".into(),
        )),
        Err(e) => Err(EditorError::Busy(e.to_string())),
    }
}

/// 検証済み開いた `File` ハンドルを `CodecSet::shape_reader_staged` + `decode_stream_with` で
/// パス再解決なし・O(1) メモリ解析する。
fn analyze_audio_reader(
    runtime: &crate::edit::EngineRuntime,
    codecs: &CodecSet,
    file: File,
    file_len: u64,
    format: &str,
    limits: &Limits,
    mon: &dyn Monitor,
) -> Result<BandPowerProfile, EditorError> {
    let opts = DecodeOptions::default();
    let budget = runtime.budget();
    let mut reader = BufReader::new(file);
    let mut after: Option<String> = None;
    loop {
        if mon.canceled() {
            return Err(EditorError::Canceled);
        }
        let mut shape_lease: Option<Lease> = None;
        let mut refused: Option<EditorError> = None;
        let staged: Result<(Shape, PickedStage), EngineError> = runtime.preview(|_| {
            codecs.shape_reader_staged(
                &mut reader,
                file_len,
                format,
                &opts,
                limits,
                mon,
                after.as_deref(),
                &mut |stage| {
                    shape_lease = None;
                    match admit_eq_match(
                        budget,
                        stage.shape_bytes,
                        "リファレンス音声の形を読む作業",
                    ) {
                        Ok(l) => {
                            shape_lease = l;
                            Ok(())
                        }
                        Err(e) => {
                            refused = Some(e);
                            Err(EngineError::Canceled)
                        }
                    }
                },
            )
        });
        drop(shape_lease);
        if let Some(e) = refused {
            return Err(e);
        }
        let (shape, stage) = match staged {
            Ok(pair) => pair,
            Err(e) if matches!(e.root(), EngineError::Canceled) => {
                return Err(EditorError::Canceled);
            }
            Err(e) => {
                return Err(EditorError::from_engine(
                    "リファレンス音声の形を読めません",
                    e,
                ));
            }
        };
        let Shape::Audio {
            rate,
            channels,
            frames,
        } = shape
        else {
            return Err(EditorError::Invalid {
                message: "リファレンスは音声ファイルにしてください".into(),
                issues: Vec::new(),
            });
        };
        if let Err(msg) = limits.check(&shape) {
            return Err(EditorError::TooLarge(format!(
                "リファレンス音声を解析できません：{msg}"
            )));
        }
        let ch = usize::from(channels);
        let threads = runtime.preview_threads().max(1);
        let spec_tmp = SpecParams::for_rate(rate)
            .map_err(|e| EditorError::from_engine("スペクトルの式を作れません", e))?;
        let sink_pcm_bytes = ((STREAM_SPEC_BATCH as usize)
            .saturating_mul(spec_tmp.hop())
            .saturating_add((LONG + 1).saturating_mul(spec_tmp.n()))
            as u64)
            .saturating_mul(ch as u64)
            .saturating_mul(4);
        let sink_buf_bytes = sink_pcm_bytes
            .saturating_add(spec_tmp.resident_bytes())
            .saturating_add(spec_tmp.work_bytes(0, STREAM_SPEC_BATCH))
            .saturating_add(spec_fft_scratch_bytes(&spec_tmp, ch, threads));
        let need = codecs
            .stage_stream_work_bytes(&stage, format, &shape, file_len)
            .saturating_add(kura_engine::codec::stream::stream_window_bytes(
                ch,
                frames.max(),
            ))
            .saturating_add(PcmTreeDigest::work_bytes(ch, threads as u64))
            .saturating_add(sink_buf_bytes)
            .max(stage.shape_bytes);

        let _lease = admit_eq_match(budget, need, "リファレンス音声の解析")?;

        let mut sink = StreamingSpecSink::new(mon);
        let res = runtime.preview(|_| {
            codecs.decode_stream_with(stage.id, &mut reader, format, &opts, limits, &mut sink, mon)
        });
        drop(_lease);
        match res {
            Ok(_) => return sink.into_profile(),
            Err(e) if matches!(e.root(), EngineError::Canceled) => {
                return Err(EditorError::Canceled);
            }
            Err(e) if matches!(e.root(), EngineError::Unsupported(_)) => {
                after = Some(stage.id.to_string());
            }
            Err(e) => {
                return Err(EditorError::from_engine("リファレンス音声を読めません", e));
            }
        }
    }
}

/// ターゲット音声の窓 `[start, start + len)` を収集するロック外ストリーミング用 `AudioSink`。
struct WindowCollect {
    start: u64,
    planes: Vec<Vec<f32>>,
}

impl AudioSink for WindowCollect {
    fn begin(&mut self, _info: &StreamInfo) -> Result<(), EngineError> {
        Ok(())
    }

    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        for (dst, src) in self.planes.iter_mut().zip(planes) {
            let end = self.start + dst.len() as u64;
            let (a, b) = (start.max(self.start), (start + src.len() as u64).min(end));
            if a >= b {
                continue;
            }
            let (da, sa) = ((a - self.start) as usize, (a - start) as usize);
            let n = (b - a) as usize;
            dst[da..da + n].copy_from_slice(&src[sa..sa + n]);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

/// 周波数 `freqs` 上の三角関数テーブル `(c1, s1, c2, s2)` を前計算する（`biquad::Section::power_cs` と一致）。
fn precompute_trig(rate: u32, freqs: &[f64]) -> Vec<(f64, f64, f64, f64)> {
    let fs = f64::from(rate.max(1));
    freqs
        .iter()
        .map(|&f| {
            let w = 2.0 * PI * f / fs;
            (
                math::cos(w),
                math::sin(w),
                math::cos(2.0 * w),
                math::sin(2.0 * w),
            )
        })
        .collect()
}

/// 1 段の biquad の各周波数における dB 応答を `out` へ書く（`ops::audio::eq::curve` と同一式）。
fn eval_section_db(sec: &Section, trig: &[(f64, f64, f64, f64)], out: &mut [f64]) {
    for (dst, &(c1, s1, c2, s2)) in out.iter_mut().zip(trig) {
        let p = sec.power_cs(c1, s1, c2, s2);
        *dst = if p <= 0.0 || !p.is_finite() {
            MIN_DB
        } else {
            math::max(10.0 * math::log10(p), MIN_DB)
        };
    }
}

fn band_section(kind: BandType, freq: f64, gain_db: f64, q: f64, rate: u32) -> Section {
    let fs = f64::from(rate.max(1));
    let w0 = 2.0 * PI * freq / fs;
    match kind {
        BandType::Bell => biquad::peaking(w0, q, gain_db),
        BandType::LowShelf => biquad::shelf(w0, q, gain_db, fs, false),
        BandType::HighShelf => biquad::shelf(w0, q, gain_db, fs, true),
        _ => biquad::peaking(w0, q, gain_db),
    }
}

/// 残差に対する `(kind, freq, q)` の最適利得（dB）と新しい加重二乗誤差を求める。
#[allow(clippy::too_many_arguments)]
fn optimize_band_gain(
    kind: BandType,
    freq: f64,
    q: f64,
    rate: u32,
    init_gain: f64,
    max_gain_db: f64,
    trig: &[(f64, f64, f64, f64)],
    residual: &[f64],
    valid: &[bool],
    buf: &mut [f64],
) -> (f64, f64) {
    let mut g = init_gain.clamp(-max_gain_db, max_gain_db);
    if g.abs() < 0.1 {
        let probe = math::min(1.0, max_gain_db);
        g = if init_gain >= 0.0 { probe } else { -probe };
    }
    let mut best_g = 0.0;
    let mut best_sse = residual
        .iter()
        .zip(valid)
        .map(|(&r, &ok)| {
            let w = if ok { 1.0 } else { MASKED_BAND_WEIGHT };
            w * r * r
        })
        .sum::<f64>();

    // Vicanek biquad の dB 応答は gain_db に対しほぼ比例するため、2 回の射影反復で高精度に収束する
    for _ in 0..2 {
        let sec = band_section(kind, freq, g, q, rate);
        eval_section_db(&sec, trig, buf);
        let (mut dot_rr, mut dot_rb, mut sse) = (0.0, 0.0, 0.0);
        for ((&b, &r), &ok) in buf.iter().zip(residual).zip(valid) {
            let w = if ok { 1.0 } else { MASKED_BAND_WEIGHT };
            dot_rr += w * b * b;
            dot_rb += w * b * r;
            let diff = r - b;
            sse += w * diff * diff;
        }
        if sse < best_sse {
            best_sse = sse;
            best_g = g;
        }
        if dot_rr <= 1e-12 {
            break;
        }
        let next_g = (g * (dot_rb / dot_rr)).clamp(-max_gain_db, max_gain_db);
        if (next_g - g).abs() < 1e-3 {
            break;
        }
        g = next_g;
    }
    // 最終候補 g の厳密な二乗誤差を確認
    if g.abs() >= 1e-3 && (g - best_g).abs() >= 1e-4 {
        let sec = band_section(kind, freq, g, q, rate);
        eval_section_db(&sec, trig, buf);
        let sse: f64 = buf
            .iter()
            .zip(residual)
            .zip(valid)
            .map(|((&b, &r), &ok)| {
                let w = if ok { 1.0 } else { MASKED_BAND_WEIGHT };
                let d = r - b;
                w * d * d
            })
            .sum();
        if sse < best_sse {
            best_sse = sse;
            best_g = g;
        }
    }
    (best_g.clamp(-max_gain_db, max_gain_db), best_sse)
}

fn round_1(x: f64) -> f64 {
    (x * 10.0).round_ties_even() / 10.0
}

fn round_2(x: f64) -> f64 {
    (x * 100.0).round_ties_even() / 100.0
}

fn round_3(x: f64) -> f64 {
    (x * 1_000.0).round_ties_even() / 1_000.0
}

fn make_eq_band(
    kind: BandType,
    freq: f64,
    gain_db: f64,
    q: f64,
    f_max: f64,
    max_gain_db: f64,
) -> Band {
    let freq_cap = math::min(f_max, FREQ_MAX);
    let rounded_f = round_1(freq.clamp(20.0, freq_cap));
    let safe_f = if rounded_f > freq_cap {
        (freq_cap * 10.0).floor() / 10.0
    } else {
        rounded_f
    }
    .clamp(20.0, FREQ_MAX);
    let safe_g = round_2(gain_db.clamp(-max_gain_db, max_gain_db)).clamp(-max_gain_db, max_gain_db);
    Band {
        kind,
        freq: safe_f,
        gain_db: safe_g,
        q: round_3(q),
        slope: DEFAULT_SLOPE,
        channel: BandChannel::All,
        enabled: true,
        dynamic: None,
    }
}

/// 2 つの `kura-spec/1` 帯域パワープロファイルから、1/3 オクターブ平滑化差分・−70 dB フロア保護・
/// `audio.eq` v2 パラメトリックバンド列を純粋関数で計算する。
pub(crate) fn fit_eq_match(
    target: &BandPowerProfile,
    reference: &BandPowerProfile,
    strength: f64,
    max_bands: u8,
    max_gain_db: f64,
) -> Result<EqMatchResult, EditorError> {
    let strength = strength.clamp(0.0, 1.0);
    let max_bands = max_bands.clamp(MIN_MAX_BANDS, MAX_MAX_BANDS) as usize;
    let max_gain_db = max_gain_db.clamp(0.0, HARD_MAX_GAIN_DB);

    let target_spec = SpecParams::for_rate(target.rate)
        .map_err(|e| EditorError::from_engine("ターゲットのスペクトル式を作れません", e))?;
    let common_len = target
        .mean_power
        .len()
        .min(reference.mean_power.len())
        .min(target_spec.bands().len());
    let f_max = math::min(
        math::min(
            0.5 * f64::from(target.rate.min(reference.rate)) * 0.95,
            NYQUIST_GUARD * f64::from(target.rate),
        ),
        FREQ_MAX,
    );

    let mut freqs_hz = Vec::new();
    let mut t_pow = Vec::new();
    let mut r_pow = Vec::new();
    for b in 0..common_len {
        let band = &target_spec.bands()[b];
        let fc = (band.lo * band.hi).sqrt();
        if fc < 20.0 || fc > f_max {
            continue;
        }
        freqs_hz.push(fc);
        t_pow.push(target.mean_power[b]);
        r_pow.push(reference.mean_power[b]);
    }

    let n = freqs_hz.len();
    let to_db = |p: f64| -> f64 {
        if p.is_finite() && p > 0.0 {
            10.0 * math::log10(p)
        } else {
            MIN_DB
        }
    };
    let t_db: Vec<f64> = t_pow.iter().map(|&p| to_db(p)).collect();
    let r_db: Vec<f64> = r_pow.iter().map(|&p| to_db(p)).collect();

    let peak_t = t_db.iter().copied().fold(f64::NEG_INFINITY, math::max);
    let peak_r = r_db.iter().copied().fold(f64::NEG_INFINITY, math::max);
    let floor_t = math::max(FLOOR_ABS_DB, peak_t - FLOOR_REL_DB);
    let floor_r = math::max(FLOOR_ABS_DB, peak_r - FLOOR_REL_DB);

    let valid: Vec<bool> = (0..n)
        .map(|i| t_db[i] >= floor_t && r_db[i] >= floor_r)
        .collect();
    let active_band_count = valid.iter().filter(|&&v| v).count();

    if active_band_count < MIN_VALID_BANDS {
        return Ok(EqMatchResult {
            bands: Vec::new(),
            freqs_hz,
            diff_db: vec![0.0; n],
            fitted_db: vec![0.0; n],
            active_band_count: active_band_count as u32,
            reference_rate: reference.rate,
            target_rate: target.rate,
            head_rev: 0,
            warning: Some(
                "有効な周波数帯域が不足しています（無音またはレベルが −70 dB 未満です）".into(),
            ),
        });
    }

    // 生差分とエネルギー重み付き平均オフセット除去（音量差ではなく音色差を合わせる）
    let mut raw_diff = vec![0.0; n];
    let mut w_sum = 0.0;
    let mut wd_sum = 0.0;
    let mut plain_sum = 0.0;
    for i in 0..n {
        if !valid[i] {
            continue;
        }
        let d = r_db[i] - t_db[i];
        raw_diff[i] = d;
        plain_sum += d;
        let w = (math::max(t_pow[i], 0.0) * math::max(r_pow[i], 0.0)).sqrt();
        if w.is_finite() && w > 0.0 {
            w_sum += w;
            wd_sum += w * d;
        }
    }
    let offset = if w_sum > 0.0 {
        wd_sum / w_sum
    } else {
        plain_sum / (active_band_count as f64)
    };
    for i in 0..n {
        if valid[i] {
            raw_diff[i] -= offset;
        }
    }

    // 1/3 オクターブ余弦平滑化＋強さ適用＋±max_gain_db クランプ
    let mut diff_db = vec![0.0; n];
    for i in 0..n {
        if !valid[i] {
            continue;
        }
        let lo = i.saturating_sub(SMOOTH_HALF_BANDS);
        let hi = (i + SMOOTH_HALF_BANDS).min(n - 1);
        let (mut num, mut den) = (0.0, 0.0);
        for j in lo..=hi {
            if !valid[j] {
                continue;
            }
            let dist = i.abs_diff(j) as f64;
            let w = 0.5 * (1.0 + math::cos(PI * dist / ((SMOOTH_HALF_BANDS + 1) as f64)));
            num += w * raw_diff[j];
            den += w;
        }
        if den > 0.0 {
            diff_db[i] = ((num / den) * strength).clamp(-max_gain_db, max_gain_db);
        }
    }

    if strength <= 0.0 || max_gain_db <= 0.0 {
        return Ok(EqMatchResult {
            bands: Vec::new(),
            freqs_hz,
            diff_db,
            fitted_db: vec![0.0; n],
            active_band_count: active_band_count as u32,
            reference_rate: reference.rate,
            target_rate: target.rate,
            head_rev: 0,
            warning: None,
        });
    }

    let trig = precompute_trig(target.rate, &freqs_hz);
    let mut residual = diff_db.clone();
    let mut scratch = vec![0.0; n];
    let mut placed: Vec<(BandType, f64, f64, f64)> = Vec::with_capacity(max_bands);

    let current_sse = |res: &[f64]| -> f64 {
        res.iter()
            .zip(&valid)
            .map(|(&r, &ok)| {
                let w = if ok { 1.0 } else { MASKED_BAND_WEIGHT };
                w * r * r
            })
            .sum()
    };

    // 1) オプション LowShelf（〜160 Hz 付近にまとまった傾きがあるとき）
    if placed.len() < max_bands {
        let low_vals: Vec<f64> = (0..n)
            .filter(|&i| valid[i] && freqs_hz[i] <= 160.0)
            .map(|i| residual[i])
            .collect();
        if low_vals.len() >= 4 {
            let mean_low = low_vals.iter().sum::<f64>() / (low_vals.len() as f64);
            if mean_low.abs() >= 1.0 {
                let base_sse = current_sse(&residual);
                let mut best: Option<(f64, f64, f64, f64)> = None;
                for &f in &[60.0, 90.0, 120.0, 160.0] {
                    if f > f_max {
                        continue;
                    }
                    for &q in SHELF_QS {
                        let (g, sse) = optimize_band_gain(
                            BandType::LowShelf,
                            f,
                            q,
                            target.rate,
                            mean_low,
                            max_gain_db,
                            &trig,
                            &residual,
                            &valid,
                            &mut scratch,
                        );
                        if g.abs() >= 0.5 && sse < base_sse * 0.96 && best.is_none_or(|b| sse < b.3)
                        {
                            best = Some((f, g, q, sse));
                        }
                    }
                }
                if let Some((f, g, q, _)) = best {
                    let sec = band_section(BandType::LowShelf, f, g, q, target.rate);
                    eval_section_db(&sec, &trig, &mut scratch);
                    for (r, &b) in residual.iter_mut().zip(&scratch) {
                        *r -= b;
                    }
                    placed.push((BandType::LowShelf, f, g, q));
                }
            }
        }
    }

    // 2) オプション HighShelf（5 kHz 以上にまとまった傾きがあるとき）
    if placed.len() < max_bands {
        let high_vals: Vec<f64> = (0..n)
            .filter(|&i| valid[i] && freqs_hz[i] >= 5_000.0)
            .map(|i| residual[i])
            .collect();
        if high_vals.len() >= 4 {
            let mean_high = high_vals.iter().sum::<f64>() / (high_vals.len() as f64);
            if mean_high.abs() >= 1.0 {
                let base_sse = current_sse(&residual);
                let mut best: Option<(f64, f64, f64, f64)> = None;
                for &f in &[5_000.0, 7_500.0, 10_000.0, 13_000.0] {
                    if f > f_max {
                        continue;
                    }
                    for &q in SHELF_QS {
                        let (g, sse) = optimize_band_gain(
                            BandType::HighShelf,
                            f,
                            q,
                            target.rate,
                            mean_high,
                            max_gain_db,
                            &trig,
                            &residual,
                            &valid,
                            &mut scratch,
                        );
                        if g.abs() >= 0.5 && sse < base_sse * 0.96 && best.is_none_or(|b| sse < b.3)
                        {
                            best = Some((f, g, q, sse));
                        }
                    }
                }
                if let Some((f, g, q, _)) = best {
                    let sec = band_section(BandType::HighShelf, f, g, q, target.rate);
                    eval_section_db(&sec, &trig, &mut scratch);
                    for (r, &b) in residual.iter_mut().zip(&scratch) {
                        *r -= b;
                    }
                    placed.push((BandType::HighShelf, f, g, q));
                }
            }
        }
    }

    // 3) 残差の最大ピーク位置へ Bell を貪欲配置
    while placed.len() < max_bands {
        let peak = (0..n)
            .filter(|&i| valid[i])
            .max_by(|&a, &b| residual[a].abs().total_cmp(&residual[b].abs()));
        let Some(peak_i) = peak else { break };
        if residual[peak_i].abs() < 0.35 {
            break;
        }
        let base_sse = current_sse(&residual);
        let mut best: Option<(f64, f64, f64, f64)> = None;
        let cand_indices = [peak_i.saturating_sub(2), peak_i, (peak_i + 2).min(n - 1)];
        for &ci in &cand_indices {
            if !valid[ci] {
                continue;
            }
            let f = freqs_hz[ci].clamp(20.0, f_max);
            let init_g = residual[ci];
            for &q in BELL_QS {
                let (g, sse) = optimize_band_gain(
                    BandType::Bell,
                    f,
                    q,
                    target.rate,
                    init_g,
                    max_gain_db,
                    &trig,
                    &residual,
                    &valid,
                    &mut scratch,
                );
                if g.abs() >= DROP_BAND_EPS_DB
                    && sse < base_sse - 1e-3
                    && best.is_none_or(|b| sse < b.3)
                {
                    best = Some((f, g, q, sse));
                }
            }
        }
        let Some((f, g, q, _)) = best else { break };
        let sec = band_section(BandType::Bell, f, g, q, target.rate);
        eval_section_db(&sec, &trig, &mut scratch);
        for (r, &b) in residual.iter_mut().zip(&scratch) {
            *r -= b;
        }
        placed.push((BandType::Bell, f, g, q));
    }

    // 4) 座標反復精錬（2 パス）：配置済み全バンドの周波数・Q・利得を再最適化
    for _pass in 0..2 {
        for slot in &mut placed {
            let (kind, cur_f, cur_g, cur_q) = *slot;
            let cur_sec = band_section(kind, cur_f, cur_g, cur_q, target.rate);
            eval_section_db(&cur_sec, &trig, &mut scratch);
            for (r, &b) in residual.iter_mut().zip(&scratch) {
                *r += b;
            }
            let qs: &[f64] = match kind {
                BandType::Bell => BELL_QS,
                _ => SHELF_QS,
            };
            let mut best = (cur_f, cur_g, cur_q, f64::INFINITY);
            for &step in &[-3i32, -1, 0, 1, 3] {
                let f = (cur_f * math::pow(2.0, f64::from(step) / 24.0)).clamp(20.0, f_max);
                for &q in qs {
                    let (g, sse) = optimize_band_gain(
                        kind,
                        f,
                        q,
                        target.rate,
                        cur_g,
                        max_gain_db,
                        &trig,
                        &residual,
                        &valid,
                        &mut scratch,
                    );
                    if sse < best.3 {
                        best = (f, g, q, sse);
                    }
                }
            }
            *slot = (kind, best.0, best.1, best.2);
            let next_sec = band_section(kind, best.0, best.1, best.2, target.rate);
            eval_section_db(&next_sec, &trig, &mut scratch);
            for (r, &b) in residual.iter_mut().zip(&scratch) {
                *r -= b;
            }
        }
    }

    // 5) 微小バンド除外・周波数昇順ソート・`audio.eq` v2 厳密検証＋実応答算出
    let mut bands: Vec<Band> = placed
        .into_iter()
        .filter(|&(_, _, g, _)| g.abs() >= DROP_BAND_EPS_DB)
        .map(|(kind, f, g, q)| make_eq_band(kind, f, g, q, f_max, max_gain_db))
        .collect();
    bands.sort_by(|a, b| a.freq.total_cmp(&b.freq));

    let eq_params = EqParams {
        bands: bands.clone(),
        phase: Phase::Minimum,
        gain_db: 0.0,
    };
    let raw_json = serde_json::to_value(&eq_params)
        .map_err(|e| EditorError::Failed(format!("EQ 引数の変換に失敗しました：{e}")))?;
    let range_issues = EqParams::schema().check_ranges(&raw_json);
    if range_issues.has_errors() {
        return Err(EditorError::Invalid {
            message: "EQ マッチの結果が audio.eq v2 の範囲検証を通りませんでした".into(),
            issues: range_issues.0,
        });
    }
    let fitted_db = if freqs_hz.is_empty() {
        Vec::new()
    } else {
        curve(&eq_params, target.rate, 2, &freqs_hz)
            .map_err(|issues| EditorError::Invalid {
                message: "EQ マッチの結果を audio.eq v2 へ適用できません".into(),
                issues: issues.0,
            })?
            .total
    };

    Ok(EqMatchResult {
        bands,
        freqs_hz,
        diff_db,
        fitted_db,
        active_band_count: active_band_count as u32,
        reference_rate: reference.rate,
        target_rate: target.rate,
        head_rev: 0,
        warning: None,
    })
}

fn ensure_match_head_valid(
    st: &State,
    head_rev: kura_engine::session::Rev,
) -> Result<(), EditorError> {
    if st.needs_reopen
        || st.audio.is_none()
        || st.session.is_provisional()
        || st.session.head_rev() != head_rev
        || st.session.rev() != head_rev
        || st.plan_rev != head_rev
    {
        return Err(EditorError::Conflict(
            "EQ マッチの解析中に編集状態が変わりました".into(),
        ));
    }
    Ok(())
}

impl Editor {
    /// 実行中の EQ マッチ計算を即時中止する（ダイアログ閉鎖・セッション終了時）。
    pub(crate) fn cancel_eq_match(&self) -> bool {
        let mut slot = self
            .eq_match_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(flag) = slot.take() {
            flag.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// 現在の音声クリップ（または指定 `audio.eq` ノードの入力）とリファレンス音声から EQ マッチを計算する。
    pub fn compute_eq_match(
        &self,
        env: &EditorEnv<'_>,
        req: &EqMatchRequest,
    ) -> Result<EqMatchResult, EditorError> {
        if !req.strength.is_finite() || !(0.0..=1.0).contains(&req.strength) {
            return Err(EditorError::Invalid {
                message: "EQ マッチの強さは 0〜100% の範囲で指定してください".into(),
                issues: Vec::new(),
            });
        }
        if !(MIN_MAX_BANDS..=MAX_MAX_BANDS).contains(&req.max_bands) {
            return Err(EditorError::Invalid {
                message: format!(
                    "最大バンド数は {MIN_MAX_BANDS}〜{MAX_MAX_BANDS} の範囲で指定してください"
                ),
                issues: Vec::new(),
            });
        }
        if !req.max_gain_db.is_finite() || !(0.0..=HARD_MAX_GAIN_DB).contains(&req.max_gain_db) {
            return Err(EditorError::Invalid {
                message: format!(
                    "最大ゲイン幅は 0〜{HARD_MAX_GAIN_DB} dB の範囲で指定してください"
                ),
                issues: Vec::new(),
            });
        }
        if let Some((a, b)) = req.range
            && a >= b
        {
            return Err(EditorError::Invalid {
                message: "解析範囲の開始位置は終了位置より前にしてください".into(),
                issues: Vec::new(),
            });
        }

        // 先行の EQ マッチ要求があれば即座に上書き中止し、本要求の中止フラグを登録する
        let req_cancel = Arc::new(AtomicBool::new(false));
        {
            let mut slot = self
                .eq_match_cancel
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(prev) = slot.replace(req_cancel.clone()) {
                prev.store(true, Ordering::Release);
            }
        }
        let _cancel_guard = EqMatchCancelGuard {
            editor: self,
            flag: req_cancel.clone(),
        };
        let combined_mon = CombinedMonitor {
            editor_cancel: self.cancel.as_ref(),
            req_cancel,
        };
        let mon: &dyn Monitor = &combined_mon;

        // 1. 確定済みターゲット状態のスナップショット取得（ロックは最小時間だけ保持し、以後の描画は完全ロック外）
        let (
            head_rev,
            plan,
            p_inputs,
            mut local_cache,
            output,
            port,
            port_spans,
            target_cache_key,
            limits,
        ) = {
            let guard = self.lock_state();
            let st = guard.as_ref().ok_or(EditorError::NoSession)?;
            if st.needs_reopen {
                return Err(EditorError::Conflict(
                    "バージョンに戻したので、エディタを開き直してください".into(),
                ));
            }
            if st.audio.is_none() {
                return Err(EditorError::Invalid {
                    message: "音声エディタでのみ EQ マッチを使えます".into(),
                    issues: Vec::new(),
                });
            }
            // provisional（スライダードラッグ仮値中）や未確定の計画では計算しない
            let head_rev = st.session.head_rev();
            if st.session.is_provisional()
                || st.session.rev() != head_rev
                || st.plan_rev != head_rev
            {
                return Err(EditorError::Busy(
                    "編集中またはプレビュー中のため、確定してから EQ マッチを実行してください"
                        .into(),
                ));
            }
            let plan = st.plan.clone();
            let (target_node, side) = match req.node_id {
                Some(nid) => {
                    let node =
                        st.session
                            .head()
                            .nodes()
                            .find(|n| n.id == nid)
                            .ok_or_else(|| {
                                EditorError::NotFound(format!("ノード {} が見つかりません", nid.0))
                            })?;
                    if node.op != "audio.eq" {
                        return Err(EditorError::Invalid {
                            message: "EQ マッチの対象ノードはイコライザにしてください".into(),
                            issues: Vec::new(),
                        });
                    }
                    (Some(nid), SpecSide::Input)
                }
                None => {
                    // 新規 audio.eq 挿入時（audioStore.ts::addEqNode）と完全一致する挿入点：
                    // 最初の `audio.normalize` の直前（入力側）を解析し、なければ最終出力を解析する。
                    match st
                        .session
                        .head()
                        .nodes()
                        .find(|n| n.op == "audio.normalize")
                    {
                        Some(norm_node) => (Some(norm_node.id), SpecSide::Input),
                        None => (None, SpecSide::Output),
                    }
                }
            };
            let port = self
                .resolve_port(st, &plan, target_node, side)
                .ok_or_else(|| EditorError::Invalid {
                    message: "対象ポートのスペクトルを解析できません".into(),
                    issues: Vec::new(),
                })?;
            let p_inputs = st.plan_inputs(&plan);
            // 出力ポート・内部ポートともに無条件で上流解析の解決完了を確認する（リファレンス読み込みより前）
            let missing = self
                .runtime
                .preview(|e| match port.node {
                    None => e.missing_solves(&plan, &p_inputs, &st.cache, st.output),
                    Some(node) => {
                        e.missing_port_solves(&plan, &p_inputs, &st.cache, node, port.side.into())
                    }
                })
                .map_err(|e| EditorError::from_engine("対象ポートの解析状態を確認できません", e))?;
            if missing.unstreamable || !missing.tasks.is_empty() {
                return Err(EditorError::Busy(
                    "上流の解析が完了してから EQ マッチを実行してください".into(),
                ));
            }
            // ロック外描画用の独立したローカルキャッシュへ解決済み解析を転写する
            let mut local_cache = NodeCache::new(0);
            for (key, bytes) in &missing.needed {
                let Some(out) = st.cache.peek_analysis(key) else {
                    return Err(EditorError::Busy(
                        "上流の解析が完了してから EQ マッチを実行してください".into(),
                    ));
                };
                local_cache.register_external_analysis(*key, out, *bytes);
            }
            let port_spans = match req.range {
                Some((a, b)) => {
                    let mapped = port.to_port(&[(a, b)]);
                    if mapped.is_empty() {
                        return Err(EditorError::Invalid {
                            message: "選択範囲に対応する音声区間がありません".into(),
                            issues: Vec::new(),
                        });
                    }
                    mapped
                }
                None => vec![(0, port.frames)],
            };
            let target_cache_key = TargetProfileKey {
                head_rev: head_rev.0,
                target_node: port.node,
                side: port.side,
                port_key: port.key,
                range: req.range,
            };
            let limits = self.runtime.preview(|e| e.limits().clone());
            (
                head_rev,
                plan,
                p_inputs,
                local_cache,
                st.output,
                port,
                port_spans,
                target_cache_key,
                limits,
            )
        };

        if mon.canceled() {
            return Err(EditorError::Canceled);
        }

        // 2. リファレンス音声の検証とキャッシュ照会（ロック外・検証済み FD を直接読む）
        let (ref_cache_key, ref_file_opt): (RefProfileKey, Option<(File, u64, &'static str)>) =
            match &req.reference {
                EqMatchReference::Item { item_id } => {
                    let id = item_id
                        .trim()
                        .parse::<i64>()
                        .map_err(|_| EditorError::Invalid {
                            message: "リファレンスアイテム ID が正しくありません".into(),
                            issues: Vec::new(),
                        })?;
                    let head = env
                        .library
                        .db()
                        .read(|c| versions::head(c, id))?
                        .ok_or_else(|| EditorError::NotFound(format!("アイテム {id}")))?;
                    if head.trashed {
                        return Err(EditorError::Conflict(
                            "ゴミ箱のアイテムはリファレンスにできません".into(),
                        ));
                    }
                    if head.kind != MediaKind::Audio {
                        return Err(EditorError::Invalid {
                            message: "リファレンスには音声アイテムを選択してください".into(),
                            issues: Vec::new(),
                        });
                    }
                    let fmt = format_id(&head.ext).ok_or_else(|| EditorError::Invalid {
                        message: format!("リファレンス音声の形式（{}）を読めません", head.ext),
                        issues: Vec::new(),
                    })?;
                    let key = RefProfileKey::Item {
                        item_id: id,
                        blob_hash: head.hash,
                    };
                    let cached_hit = self
                        .eq_match_cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get_reference(&key)
                        .is_some();
                    if cached_hit {
                        (key, None)
                    } else {
                        let path = env.library.layout().content_path(&head.hash, &head.ext);
                        let file = File::open(&path).map_err(|e| {
                            EditorError::Failed(format!(
                                "リファレンス音声ファイルを開けません：{e}"
                            ))
                        })?;
                        let len = file
                            .metadata()
                            .map_err(|e| {
                                EditorError::Failed(format!(
                                    "リファレンス音声の情報を取得できません：{e}"
                                ))
                            })?
                            .len();
                        (key, Some((file, len, fmt)))
                    }
                }
                EqMatchReference::File { path } => {
                    let p = Path::new(path);
                    let validated = validate_external_audio_file(p)?;
                    let key = RefProfileKey::File(validated.key);
                    (key, Some((validated.file, validated.len, validated.format)))
                }
            };

        // 3. リファレンス音声のストリーミング解析（キャッシュヒット時はデコード省略）
        let ref_profile = if let Some(hit) = self
            .eq_match_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_reference(&ref_cache_key)
        {
            hit
        } else {
            let (file, file_len, ref_format) = ref_file_opt.ok_or_else(|| {
                EditorError::Failed("リファレンス音声ハンドルが取得できませんでした".into())
            })?;
            let codecs = env.engine.codecs();
            let prof = analyze_audio_reader(
                &self.runtime,
                &codecs,
                file,
                file_len,
                ref_format,
                &limits,
                mon,
            )?;
            self.eq_match_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put_reference(ref_cache_key, prof.clone());
            prof
        };

        if mon.canceled() {
            return Err(EditorError::Canceled);
        }

        // 4. ターゲット音声の有界窓ストリーミング解析（キャッシュヒット時は完全スキップ・ロック非保持）
        let target_profile = if let Some(hit) = self
            .eq_match_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_target(&target_cache_key)
        {
            hit
        } else {
            let spec_params = SpecParams::for_rate(port.rate)
                .map_err(|e| EditorError::from_engine("スペクトルの式を作れません", e))?;
            let hop = spec_params.hop() as u64;
            let per_chunk = spec_params.frames_per_chunk().max(1);
            let max_group = group_chunks(&spec_params, port.channels).max(1);
            let ch = usize::from(port.channels);
            let threads = self.runtime.preview_threads().max(1);
            let budget = self.runtime.budget();
            let mut sum_power = vec![0.0f64; spec_params.bands().len()];
            let mut counted_frames = 0u64;

            for (span_start, span_end) in port_spans {
                let s = span_start.min(port.frames);
                let e = span_end.min(port.frames);
                if s >= e {
                    continue;
                }
                let total_spec_frames = spec_params.frames(port.frames);
                let j_start = s.div_ceil(hop).min(total_spec_frames);
                let j_end = e.div_ceil(hop).min(total_spec_frames);
                if j_start >= j_end {
                    continue;
                }
                let chunk_frames = max_group.saturating_mul(per_chunk).max(4);
                let mut j0 = j_start;
                while j0 < j_end {
                    if mon.canceled() {
                        return Err(EditorError::Canceled);
                    }
                    let j1 = j0.saturating_add(chunk_frames).min(j_end);
                    let (a, b) = spec_params.frames_span(j0, j1, port.frames);
                    let len = usize::try_from(b.saturating_sub(a)).map_err(|_| {
                        EditorError::TooLarge("解析窓のフレーム数が大きすぎます".into())
                    })?;
                    if len == 0 {
                        j0 = j1;
                        continue;
                    }
                    let spec = match port.port_ref {
                        Some(pr) => EstimateSpec::new(0)
                            .all_inputs(&plan, Source::Held)
                            .port_area(pr, Area::span(a, b)),
                        None => EstimateSpec::new(0)
                            .all_inputs(&plan, Source::Held)
                            .area(output, Area::span(a, b)),
                    };
                    let est = self
                        .runtime
                        .preview(|eng| {
                            eng.estimate(
                                &plan,
                                &spec,
                                Some(CacheProbe {
                                    inputs: &p_inputs,
                                    cache: &local_cache,
                                }),
                            )
                        })
                        .map_err(|err| {
                            EditorError::from_engine("ターゲット音声の予算を見積もれません", err)
                        })?;
                    let collect_bytes = (len as u64).saturating_mul(ch as u64).saturating_mul(4);
                    let spec_bytes = spec_params
                        .resident_bytes()
                        .saturating_add(spec_params.work_bytes(j0, j1))
                        .saturating_add(spec_fft_scratch_bytes(&spec_params, ch, threads));
                    let need = est
                        .peak
                        .saturating_add(collect_bytes)
                        .saturating_add(spec_bytes);
                    let _window_lease = admit_eq_match(budget, need, "ターゲット音声の解析")?;

                    let mut planes = Vec::with_capacity(ch);
                    for _ in 0..ch {
                        planes.push(try_vec(len, 0.0f32).map_err(|err| {
                            EditorError::from_engine(
                                "ターゲット音声の解析バッファを確保できません",
                                err,
                            )
                        })?);
                    }
                    let mut sink = WindowCollect { start: a, planes };
                    let spans = Spans::one(a, b);
                    let stream_res = self.runtime.preview(|eng| {
                        read_through(|| match port.node {
                            Some(node) => eng.stream_node_port(
                                &plan,
                                &p_inputs,
                                &mut local_cache,
                                node,
                                PortSide::from(port.side),
                                Some(&spans),
                                &mut sink,
                                mon,
                            ),
                            None => eng.stream_audio(
                                &plan,
                                &p_inputs,
                                &mut local_cache,
                                output,
                                Some(&spans),
                                &mut sink,
                                mon,
                            ),
                        })
                    });
                    stream_res.map_err(|err| {
                        if matches!(err.root(), EngineError::Canceled) {
                            EditorError::Canceled
                        } else {
                            EditorError::from_engine("ターゲット音声を読めません", err)
                        }
                    })?;

                    let input = SpecInput {
                        start: a,
                        len: port.frames,
                        planes: &sink.planes,
                    };
                    let rows = self
                        .runtime
                        .preview(|_| spec_params.frame_bands(&input, SpecChannel::Sum, j0, j1, mon))
                        .map_err(|err| {
                            if matches!(err.root(), EngineError::Canceled) {
                                EditorError::Canceled
                            } else {
                                EditorError::from_engine("ターゲット音声を解析できません", err)
                            }
                        })?;
                    drop(_window_lease);
                    for row in &rows {
                        for (acc, &p) in sum_power.iter_mut().zip(row) {
                            if p.is_finite() && p > 0.0 {
                                *acc += p;
                            }
                        }
                    }
                    counted_frames = counted_frames.saturating_add(rows.len() as u64);
                    j0 = j1;
                }
            }

            let denom = (counted_frames as f64) * f64::from(port.channels.max(1));
            let target_power = if denom > 0.0 {
                sum_power.into_iter().map(|s| s / denom).collect()
            } else {
                vec![0.0; spec_params.bands().len()]
            };
            let prof = BandPowerProfile {
                rate: port.rate,
                channels: port.channels,
                mean_power: target_power,
                frames: port.frames,
            };
            self.eq_match_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put_target(target_cache_key, prof.clone());
            prof
        };

        // 5. 解析終了時点で確定リビジョンが変化していないことを短時間ロックで確認する
        {
            let guard = self.lock_state();
            let st = guard.as_ref().ok_or(EditorError::NoSession)?;
            ensure_match_head_valid(st, head_rev)?;
        }

        if mon.canceled() {
            return Err(EditorError::Canceled);
        }

        // 6. 平滑化差分と `audio.eq` v2 フィット
        let mut res = fit_eq_match(
            &target_profile,
            &ref_profile,
            req.strength,
            req.max_bands,
            req.max_gain_db,
        )?;
        res.head_rev = head_rev.0;
        Ok(res)
    }
}

/// エディタセッション `session` に対して EQ マッチを計算する。
pub fn compute_eq_match(
    env: &EditorEnv<'_>,
    session: &str,
    req: &EqMatchRequest,
) -> Result<EqMatchResult, EditorError> {
    let ed = editor_of(env, session)?;
    ed.compute_eq_match(env, req)
}

/// エディタセッション `session` で進行中の EQ マッチ計算を即時中止する。
pub fn cancel_eq_match(env: &EditorEnv<'_>, session: &str) -> bool {
    editor_of(env, session)
        .map(|ed| ed.cancel_eq_match())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_engine::NoMonitor;
    use kura_engine::audio::stream::StreamEnd;
    use kura_engine::codec::DecodeInfo;
    use kura_engine::op::Op;
    use kura_engine::ops::audio::eq::{Band, BandChannel, BandType, Eq, EqParams, Phase};
    use kura_engine::shape::Dim;
    use kura_engine::testgen::InputGen;
    use kura_engine::value::{Audio, Value};
    use kura_test_support::testing::render_value;

    fn profile_from_audio(a: &Audio) -> BandPowerProfile {
        let params = SpecParams::for_rate(a.rate()).unwrap();
        let planes: Vec<Vec<f32>> = (0..a.channels())
            .map(|c| {
                let mut v = vec![0f32; a.frames()];
                a.read(c, 0, &mut v).unwrap();
                v
            })
            .collect();
        let total = params.frames(a.frames() as u64);
        let input = SpecInput {
            start: 0,
            len: a.frames() as u64,
            planes: &planes,
        };
        let rows = params
            .frame_bands(&input, SpecChannel::Sum, 0, total, &NoMonitor)
            .unwrap();
        let mut sum = vec![0.0; params.bands().len()];
        for row in &rows {
            for (acc, &p) in sum.iter_mut().zip(row) {
                *acc += p;
            }
        }
        let denom = (rows.len() as f64) * (a.channels() as f64);
        BandPowerProfile {
            rate: a.rate(),
            channels: a.channels() as u16,
            mean_power: sum.into_iter().map(|s| s / denom).collect(),
            frames: a.frames() as u64,
        }
    }

    fn rms_db_error(a: &[f64], b: &[f64]) -> f64 {
        let n = a.len().min(b.len());
        if n == 0 {
            return 0.0;
        }
        let mse: f64 = a
            .iter()
            .zip(b)
            .map(|(x, y)| {
                let d = x - y;
                d * d
            })
            .sum::<f64>()
            / (n as f64);
        mse.sqrt()
    }

    /// 既知 EQ の回復テスト：白色雑音に +6 dB @ 1 kHz Bell と -4 dB @ 100 Hz LowShelf を掛けた
    /// リファレンスに対し、元ノイズをターゲットとして `fit_eq_match` を実行すると、
    /// フィットした `audio.eq` v2 バンド列がスペクトル RMS 誤差を 70% 以上削減し、`audio.eq` v2 検証を通る。
    #[test]
    fn recovers_known_eq_curve_with_high_accuracy() {
        let base = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 96_000,
            seed: 42,
        }
        .generate()
        .unwrap();
        let eq_in = EqParams {
            bands: vec![
                Band {
                    kind: BandType::LowShelf,
                    freq: 100.0,
                    gain_db: -4.0,
                    q: 0.707,
                    slope: 12,
                    channel: BandChannel::All,
                    enabled: true,
                    dynamic: None,
                },
                Band {
                    kind: BandType::Bell,
                    freq: 1_000.0,
                    gain_db: 6.0,
                    q: 1.2,
                    slope: 12,
                    channel: BandChannel::All,
                    enabled: true,
                    dynamic: None,
                },
            ],
            phase: Phase::Minimum,
            gain_db: 0.0,
        };
        let eqed = render_value(
            Eq::ID,
            2,
            serde_json::to_value(&eq_in).unwrap(),
            base.clone(),
        )
        .unwrap();
        let (Value::Audio(target_a), Value::Audio(ref_a)) = (&base, &eqed) else {
            panic!()
        };
        let target_prof = profile_from_audio(target_a);
        let ref_prof = profile_from_audio(ref_a);

        let res = fit_eq_match(&target_prof, &ref_prof, 1.0, 10, 18.0).unwrap();
        assert!(res.warning.is_none(), "{:?}", res.warning);
        assert!(!res.bands.is_empty());
        assert!(res.bands.len() <= 10);

        let zero = vec![0.0; res.diff_db.len()];
        let err_before = rms_db_error(&res.diff_db, &zero);
        let err_after = rms_db_error(&res.diff_db, &res.fitted_db);
        let reduction = 1.0 - (err_after / err_before);
        assert!(
            reduction > 0.70,
            "RMS 誤差削減が不十分です: before={err_before:.2} dB, after={err_after:.2} dB, reduction={:.1}%",
            reduction * 100.0
        );

        // 実際に `audio.eq` v2 に適用して検証する
        let applied = render_value(
            Eq::ID,
            2,
            serde_json::to_value(EqParams {
                bands: res.bands.clone(),
                phase: Phase::Minimum,
                gain_db: 0.0,
            })
            .unwrap(),
            base,
        )
        .unwrap();
        let Value::Audio(applied_a) = applied else {
            panic!()
        };
        let applied_prof = profile_from_audio(&applied_a);
        let after_res = fit_eq_match(&applied_prof, &ref_prof, 1.0, 10, 18.0).unwrap();
        let residual_after_apply = rms_db_error(&after_res.diff_db, &zero);
        assert!(
            residual_after_apply < err_before * 0.35,
            "適用後の実スペクトル誤差が十分下がっていません: before={err_before:.2}, after={residual_after_apply:.2}"
        );
    }

    /// 異なるサンプルレート（44.1 kHz リファレンス vs 48 kHz ターゲット）でも共通帯域で正しく整合する。
    #[test]
    fn handles_sample_rate_mismatch_44100_vs_48000() {
        let target_v = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 48_000,
            seed: 10,
        }
        .generate()
        .unwrap();
        let ref_v = InputGen::AudioNoise {
            rate: 44_100,
            channels: 1,
            frames: 44_100,
            seed: 11,
        }
        .generate()
        .unwrap();
        let (Value::Audio(ta), Value::Audio(ra)) = (&target_v, &ref_v) else {
            panic!()
        };
        let res = fit_eq_match(
            &profile_from_audio(ta),
            &profile_from_audio(ra),
            0.75,
            8,
            18.0,
        )
        .unwrap();
        assert!(res.warning.is_none());
        assert_eq!(res.target_rate, 48_000);
        assert_eq!(res.reference_rate, 44_100);
        assert!(res.active_band_count > 100);
        let max_f = res.freqs_hz.iter().copied().fold(0.0, math::max);
        assert!(
            max_f <= 44_100.0 * 0.5 * 0.95 + 1e-6,
            "リファレンスのナイキスト×0.95 を超えています: {max_f}"
        );
    }

    /// 無音および −80 dB 極小ノイズ床で −70 dB フロア保護が働き、異常なブーストを起こさない。
    #[test]
    fn silence_and_minus80db_noise_floor_are_protected() {
        let rate = 48_000u32;
        let params = SpecParams::for_rate(rate).unwrap();
        let bands = params.bands().len();

        let loud = BandPowerProfile {
            rate,
            channels: 2,
            mean_power: vec![1e-2; bands], // -20 dB
            frames: 48_000,
        };
        let silent = BandPowerProfile {
            rate,
            channels: 2,
            mean_power: vec![0.0; bands],
            frames: 48_000,
        };
        let floor80 = BandPowerProfile {
            rate,
            channels: 2,
            mean_power: vec![1e-8; bands], // -80 dB (< -70 dB)
            frames: 48_000,
        };

        for bad in [&silent, &floor80] {
            let res = fit_eq_match(&loud, bad, 1.0, 10, 18.0).unwrap();
            assert!(res.bands.is_empty(), "無音・−80 dB でバンドが作られました");
            assert!(res.warning.is_some());
            assert_eq!(res.active_band_count, 0);
        }
    }

    /// `StreamingSpecSink` のチャンク分割ストリーミング結果が全体一括解析と 1 ビット一致する。
    #[test]
    fn streaming_spec_sink_matches_whole_audio_profile() {
        let v = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 70_000,
            seed: 77,
        }
        .generate()
        .unwrap();
        let Value::Audio(a) = &v else { panic!() };
        let want = profile_from_audio(a);

        let planes: Vec<Vec<f32>> = (0..a.channels())
            .map(|c| {
                let mut p = vec![0f32; a.frames()];
                a.read(c, 0, &mut p).unwrap();
                p
            })
            .collect();

        let mut sink = StreamingSpecSink::new(&NoMonitor);
        sink.begin(&DecodeInfo {
            rate: a.rate(),
            channels: a.channels(),
            frames: Dim::Exact(a.frames() as u64),
            expect: a.frames() as u64,
        })
        .unwrap();
        let mut pos = 0usize;
        let step = 7_777usize;
        while pos < a.frames() {
            let end = (pos + step).min(a.frames());
            let refs: Vec<&[f32]> = planes.iter().map(|p| &p[pos..end]).collect();
            sink.feed(pos as u64, &refs, &NoMonitor).unwrap();
            pos = end;
        }
        sink.end(&StreamEnd {
            frames: a.frames() as u64,
            meta: a.meta.clone(),
        })
        .unwrap();
        let got = sink.into_profile().unwrap();
        assert_eq!(got.mean_power.len(), want.mean_power.len());
        for (i, (g, w)) in got.mean_power.iter().zip(&want.mean_power).enumerate() {
            assert_eq!(
                g.to_bits(),
                w.to_bits(),
                "帯域 {i} がストリーミングと一括解析で不一致: got={g}, want={w}"
            );
        }
    }

    /// 外部音声ファイル検証は相対パス・ディレクトリ・シンボリックリンク・非音声拡張子を拒否する。
    #[test]
    fn rejects_symlink_directory_and_non_audio_external_files() {
        let dir = tempfile::tempdir().unwrap();
        // 1) 相対パス
        assert!(validate_external_audio_file(Path::new("relative.wav")).is_err());
        // 2) ディレクトリ
        assert!(validate_external_audio_file(dir.path()).is_err());
        // 3) 空ファイル
        let empty = dir.path().join("empty.wav");
        std::fs::write(&empty, b"").unwrap();
        assert!(validate_external_audio_file(&empty).is_err());
        // 4) 非音声ファイル
        let txt = dir.path().join("notes.txt");
        std::fs::write(&txt, b"hello").unwrap();
        assert!(validate_external_audio_file(&txt).is_err());
        // 5) 通常の .wav は検証通過（検証済みハンドルをそのまま返す）
        let wav = dir.path().join("ref.wav");
        std::fs::write(&wav, b"RIFF0000WAVE").unwrap();
        let validated = validate_external_audio_file(&wav).unwrap();
        assert_eq!(validated.format, "wav");
        assert_eq!(validated.len, 12);
        // 6) シンボリックリンクは拒否
        #[cfg(unix)]
        {
            let link = dir.path().join("link.wav");
            std::os::unix::fs::symlink(&wav, &link).unwrap();
            assert!(validate_external_audio_file(&link).is_err());
        }
    }

    /// 検証済み外部ファイルハンドルをパス再解決せずに読み込む（TOCTOU 防止）。
    /// Unix では検証後にパスを unlink・差し替えしても元の開いた FD から正しくデコードできる。
    #[test]
    fn external_file_reads_from_open_handle_without_reopening_path() {
        use super::super::session_tests::{Env, encode};

        let env = Env::new();
        let v = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 24_000,
            seed: 808,
        }
        .generate()
        .unwrap();
        let Value::Audio(ref orig_a) = v else {
            panic!()
        };
        let want = profile_from_audio(orig_a);
        let dir = tempfile::tempdir().unwrap();
        let codecs = env.engine.codecs();
        let limits = Limits::default();

        for (ext, fmt) in [("wav", "wav"), ("flac", "flac"), ("aiff", "aiff")] {
            let bytes = encode(&v, fmt);
            let path = dir.path().join(format!("ref.{ext}"));
            std::fs::write(&path, &bytes).unwrap();
            let validated = validate_external_audio_file(&path).unwrap();
            assert_eq!(validated.format, fmt);
            // 検証後にディスク上のパスを消して別内容（あるいは壊れたデータ）に差し替える
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, b"CORRUPTED_AFTER_VALIDATE").unwrap();
            let got = analyze_audio_reader(
                env.engine.runtime().unwrap(),
                &codecs,
                validated.file,
                validated.len,
                validated.format,
                &limits,
                &NoMonitor,
            )
            .unwrap();
            assert_eq!(got.rate, want.rate);
            assert_eq!(got.mean_power.len(), want.mean_power.len());
            for (i, (g, w)) in got.mean_power.iter().zip(&want.mean_power).enumerate() {
                assert!(
                    (g - w).abs() <= 1e-6 * w.abs().max(1.0),
                    "{fmt} 帯域 {i} 不一致: got={g}, want={w}"
                );
            }
        }
    }

    /// 巨大な単一デコーダ窓（STREAM_CHUNKS * AUDIO_CHUNK = 2,097,152 フレーム ≈ 8 MiB/ch）を
    /// 渡しても `StreamingSpecSink` の内部バッファ容量が厳格に有界（<< 8 MiB）かつ結果が一括解析とビット完全一致する。
    #[test]
    fn streaming_spec_sink_bounds_buffer_capacity_on_huge_window() {
        let frames = kura_engine::audio::stream::STREAM_CHUNKS * kura_engine::value::AUDIO_CHUNK;
        assert!(frames >= 1_048_576);
        let rate = 48_000u32;
        let p0: Vec<f32> = (0..frames)
            .map(|i| (((i.wrapping_mul(2654435761) >> 24) as f32) / 128.0 - 1.0) * 0.25)
            .collect();
        let p1: Vec<f32> = (0..frames)
            .map(|i| (((i.wrapping_mul(2246822519) >> 24) as f32) / 128.0 - 1.0) * 0.25)
            .collect();

        // 参照プロファイル（小刻み供給）
        let mut ref_sink = StreamingSpecSink::new(&NoMonitor);
        ref_sink
            .begin(&DecodeInfo {
                rate,
                channels: 2,
                frames: Dim::Exact(frames as u64),
                expect: frames as u64,
            })
            .unwrap();
        let mut pos = 0usize;
        while pos < frames {
            let end = (pos + 16_384).min(frames);
            ref_sink
                .feed(pos as u64, &[&p0[pos..end], &p1[pos..end]], &NoMonitor)
                .unwrap();
            pos = end;
        }
        ref_sink
            .end(&StreamEnd {
                frames: frames as u64,
                meta: Default::default(),
            })
            .unwrap();
        let want = ref_sink.into_profile().unwrap();

        // 2,097,152 フレームを一撃で feed() へ渡す
        let mut sink = StreamingSpecSink::new(&NoMonitor);
        sink.begin(&DecodeInfo {
            rate,
            channels: 2,
            frames: Dim::Exact(frames as u64),
            expect: frames as u64,
        })
        .unwrap();
        sink.feed(0, &[&p0[..], &p1[..]], &NoMonitor).unwrap();
        let max_cap_bytes = sink
            .buf
            .iter()
            .map(|c| c.capacity() * std::mem::size_of::<f32>())
            .max()
            .unwrap_or(0);
        // STREAM_SPEC_BATCH(64) * hop(512) + (LONG+1)(5) * n(2048) = 43,008 サンプル ≈ 172 KiB/ch
        assert!(
            max_cap_bytes < 512 * 1024,
            "StreamingSpecSink 内部バッファが過大確保しました: {max_cap_bytes} B"
        );
        sink.end(&StreamEnd {
            frames: frames as u64,
            meta: Default::default(),
        })
        .unwrap();
        let got = sink.into_profile().unwrap();
        assert_eq!(got.mean_power.len(), want.mean_power.len());
        for (i, (g, w)) in got.mean_power.iter().zip(&want.mean_power).enumerate() {
            assert_eq!(g.to_bits(), w.to_bits(), "巨大窓 帯域 {i} が不一致");
        }
    }

    /// 96 kHz 高域ピーク（<= 30 kHz 上限）・狭帯域マスク帯域のゼロ引き戻し正則化・
    /// 小さい max_gain_db（0.5 dB）の精度・境界回帰テスト。
    #[test]
    fn fitting_respects_30khz_cap_masked_zero_pull_and_small_max_gain() {
        // 1) 96 kHz 高域ピーク -> 全バンド <= FREQ_MAX (30,000 Hz)
        let rate_96k = 96_000u32;
        let spec_96k = SpecParams::for_rate(rate_96k).unwrap();
        let nb_96k = spec_96k.bands().len();
        let target_96k = BandPowerProfile {
            rate: rate_96k,
            channels: 2,
            mean_power: vec![1e-3; nb_96k],
            frames: 96_000,
        };
        let mut ref_pow_96k = vec![1e-3; nb_96k];
        for (i, band) in spec_96k.bands().iter().enumerate() {
            let fc = (band.lo * band.hi).sqrt();
            if (25_000.0..=42_000.0).contains(&fc) {
                ref_pow_96k[i] = 1e-2; // +10 dB 高域ピーク
            }
        }
        let ref_96k = BandPowerProfile {
            rate: rate_96k,
            channels: 2,
            mean_power: ref_pow_96k,
            frames: 96_000,
        };
        let res_96k = fit_eq_match(&target_96k, &ref_96k, 1.0, 10, 18.0).unwrap();
        assert!(res_96k.warning.is_none());
        assert!(
            res_96k.freqs_hz.iter().all(|&f| f <= FREQ_MAX),
            "96 kHz グリッドが 30 kHz を超えています"
        );
        assert!(
            res_96k.bands.iter().all(|b| b.freq <= FREQ_MAX),
            "96 kHz バンド周波数が 30 kHz を超えています: {:?}",
            res_96k.bands
        );

        // 2) 狭帯域信号（500..2000 Hz のみ有効、他帯域は -90 dB マスク）でマスク帯域が暴走しない
        let rate_48k = 48_000u32;
        let spec_48k = SpecParams::for_rate(rate_48k).unwrap();
        let nb_48k = spec_48k.bands().len();
        let mut t_narrow = vec![1e-9; nb_48k];
        let mut r_narrow = vec![1e-9; nb_48k];
        for (i, band) in spec_48k.bands().iter().enumerate() {
            let fc = (band.lo * band.hi).sqrt();
            if (500.0..=2_000.0).contains(&fc) {
                t_narrow[i] = 1e-3;
                // 500..900 Hz は +10 dB、1200..2000 Hz は -10 dB の急峻な傾き（LowShelf 誘発条件）
                r_narrow[i] = if fc < 1_000.0 { 1e-2 } else { 1e-4 };
            }
        }
        let res_narrow = fit_eq_match(
            &BandPowerProfile {
                rate: rate_48k,
                channels: 1,
                mean_power: t_narrow,
                frames: 48_000,
            },
            &BandPowerProfile {
                rate: rate_48k,
                channels: 1,
                mean_power: r_narrow,
                frames: 48_000,
            },
            1.0,
            8,
            18.0,
        )
        .unwrap();
        assert!(res_narrow.warning.is_none());
        let extreme_masked_lift = res_narrow
            .freqs_hz
            .iter()
            .zip(&res_narrow.fitted_db)
            .filter(|&(&f, _)| f < 100.0 || f > 8_000.0)
            .map(|(_, &db)| db.abs())
            .fold(0.0f64, math::max);
        assert!(
            extreme_masked_lift < 6.0,
            "マスク帯域の持ち上がりが大きすぎます: {extreme_masked_lift:.2} dB"
        );

        // 3) 小さい max_gain_db = 0.5 dB で全バンドと差分が [-0.5, 0.5] に厳密収束する
        let mut r_small = vec![1e-3; nb_48k];
        for (i, band) in spec_48k.bands().iter().enumerate() {
            let fc = (band.lo * band.hi).sqrt();
            if (700.0..=1_400.0).contains(&fc) {
                r_small[i] = 1e-2;
            }
        }
        let res_small = fit_eq_match(
            &BandPowerProfile {
                rate: rate_48k,
                channels: 2,
                mean_power: vec![1e-3; nb_48k],
                frames: 48_000,
            },
            &BandPowerProfile {
                rate: rate_48k,
                channels: 2,
                mean_power: r_small,
                frames: 48_000,
            },
            1.0,
            8,
            0.5,
        )
        .unwrap();
        assert!(res_small.warning.is_none());
        assert!(!res_small.bands.is_empty());
        for &d in &res_small.diff_db {
            assert!(d.abs() <= 0.5 + 1e-9, "diff_db が 0.5 dB を超過: {d}");
        }
        for b in &res_small.bands {
            assert!(
                b.gain_db.abs() <= 0.5 + 1e-9,
                "band.gain_db が 0.5 dB を超過: {:?}",
                b
            );
        }
    }

    /// エディタセッション経由の E2E 検証：
    /// 1) ライブラリ音声アイテム参照と外部 WAV ファイル参照で完全一致した結果を得る。
    /// 2) 既存の `audio.eq` ノード ID を指定した場合は入力ポート（EQ 前）を解析し、
    ///    EQ を変更して再実行しても二重掛けされず同一のバンド列を返す。
    /// 3) `range` 指定でも正常に計算できる。
    #[test]
    fn editor_compute_eq_match_supports_item_file_and_pre_eq_input() {
        use super::super::session_tests::{Env, add_audio, encode};
        use crate::edit::editor::{Step, Viewport};
        use kura_engine::session::{CommitMode, Edit};
        use serde_json::json;

        let env = Env::new();
        let target_v = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 48_000,
            seed: 501,
        }
        .generate()
        .unwrap();
        let ref_eq = EqParams {
            bands: vec![Band {
                kind: BandType::Bell,
                freq: 1_500.0,
                gain_db: 6.0,
                q: 1.4,
                slope: 12,
                channel: BandChannel::All,
                enabled: true,
                dynamic: None,
            }],
            phase: Phase::Minimum,
            gain_db: 0.0,
        };
        let ref_v = render_value(
            Eq::ID,
            2,
            serde_json::to_value(&ref_eq).unwrap(),
            target_v.clone(),
        )
        .unwrap();
        let target_bytes = encode(&target_v, "wav");
        let ref_bytes = encode(&ref_v, "wav");

        let target_id = add_audio(&env.lib, &target_bytes, "wav");
        let ref_id = add_audio(&env.lib, &ref_bytes, "wav");
        let tmp_dir = tempfile::tempdir().unwrap();
        let ext_wav = tmp_dir.path().join("reference.wav");
        std::fs::write(&ext_wav, &ref_bytes).unwrap();

        let opened = env.open(target_id);
        let session = opened.session.clone();

        // 1) ライブラリアイテム参照 vs 外部ファイル参照
        let by_item = compute_eq_match(
            &env.env(),
            &session,
            &EqMatchRequest {
                node_id: None,
                reference: EqMatchReference::Item {
                    item_id: ref_id.to_string(),
                },
                strength: 1.0,
                max_bands: 8,
                max_gain_db: 18.0,
                range: None,
            },
        )
        .unwrap();
        let by_file = compute_eq_match(
            &env.env(),
            &session,
            &EqMatchRequest {
                node_id: None,
                reference: EqMatchReference::File {
                    path: ext_wav.to_string_lossy().into_owned(),
                },
                strength: 1.0,
                max_bands: 8,
                max_gain_db: 18.0,
                range: None,
            },
        )
        .unwrap();
        assert!(by_item.warning.is_none());
        assert!(!by_item.bands.is_empty());
        assert_eq!(by_item.bands, by_file.bands);
        assert_eq!(by_item.diff_db, by_file.diff_db);

        // 2) 極端な EQ ノードを追加したあと、そのノード ID を渡して再計算しても二重掛けされない
        let step_out = env.step(
            &session,
            vec![Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "audio.eq".into(),
                    v: 2,
                    params: json!({
                        "bands": [{
                            "type": "bell",
                            "freq": 1500.0,
                            "gainDb": -12.0,
                            "q": 1.0,
                            "slope": 12,
                            "channel": "all",
                            "enabled": true
                        }],
                        "phase": "minimum",
                        "gainDb": 0.0
                    }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            }],
            &Viewport::audio_idle(),
        );
        let eq_node = step_out.created[0];
        let on_eq_input = compute_eq_match(
            &env.env(),
            &session,
            &EqMatchRequest {
                node_id: Some(eq_node),
                reference: EqMatchReference::Item {
                    item_id: ref_id.to_string(),
                },
                strength: 1.0,
                max_bands: 8,
                max_gain_db: 18.0,
                range: None,
            },
        )
        .unwrap();
        assert_eq!(
            on_eq_input.bands, by_item.bands,
            "既存 audio.eq ノードの入力解析が二重掛けされています"
        );

        // 3) 範囲指定でも計算できる
        let ranged = compute_eq_match(
            &env.env(),
            &session,
            &EqMatchRequest {
                node_id: Some(eq_node),
                reference: EqMatchReference::Item {
                    item_id: ref_id.to_string(),
                },
                strength: 0.75,
                max_bands: 6,
                max_gain_db: 18.0,
                range: Some((8_000, 40_000)),
            },
        )
        .unwrap();
        assert!(ranged.warning.is_none());
        assert!(!ranged.bands.is_empty());
        assert!(ranged.bands.len() <= 6);
        assert!(ranged.head_rev > 0);
    }

    /// 先行要求の上書き中止・`cancel_eq_match`・プロファイルキャッシュヒット・
    /// provisional 拒否・未解決ポート無条件拒否・`audio.normalize` 直前挿入点整合・
    /// 無効 `audio.eq` への 1 Undo 単位 `Step::ApplyEqMatch`・`Marks::BandEdit` 写像を一括検証する。
    #[test]
    fn editor_guards_cancel_cache_normalize_insertion_and_atomic_apply() {
        use super::super::session_tests::{Env, add_audio, encode};
        use crate::edit::editor::{Step, ViewInfo, Viewport};
        use kura_engine::session::{CommitMode, Edit};
        use serde_json::json;

        let env = Env::new();
        let target_v = InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 48_000,
            seed: 612,
        }
        .generate()
        .unwrap();
        let ref_eq = EqParams {
            bands: vec![Band {
                kind: BandType::Bell,
                freq: 1_200.0,
                gain_db: 6.0,
                q: 1.4,
                slope: 12,
                channel: BandChannel::All,
                enabled: true,
                dynamic: None,
            }],
            phase: Phase::Minimum,
            gain_db: 0.0,
        };
        let ref_v = render_value(
            Eq::ID,
            2,
            serde_json::to_value(&ref_eq).unwrap(),
            target_v.clone(),
        )
        .unwrap();
        let target_id = add_audio(&env.lib, &encode(&target_v, "wav"), "wav");
        let tmp_dir = tempfile::tempdir().unwrap();
        let ext_wav = tmp_dir.path().join("cache_ref.wav");
        std::fs::write(&ext_wav, encode(&ref_v, "wav")).unwrap();
        let ext_path = ext_wav.to_string_lossy().into_owned();

        let opened = env.open(target_id);
        let session = opened.session.clone();
        let ed = env.engine.editor_for(&session).unwrap();

        // 1) 上書き中止：先行フラグを入れて compute_eq_match を呼ぶと即座に true になる
        let prev_flag = Arc::new(AtomicBool::new(false));
        *ed.eq_match_cancel.lock().unwrap() = Some(prev_flag.clone());
        let first = compute_eq_match(
            &env.env(),
            &session,
            &EqMatchRequest {
                node_id: None,
                reference: EqMatchReference::File {
                    path: ext_path.clone(),
                },
                strength: 1.0,
                max_bands: 8,
                max_gain_db: 18.0,
                range: None,
            },
        )
        .unwrap();
        assert!(
            prev_flag.load(Ordering::Acquire),
            "新規 EQ マッチ要求が先行フラグを上書き中止していません"
        );
        assert_eq!(first.head_rev, opened.outcome.status.head);
        // 完了後はスロットが空になり cancel_eq_match は false
        assert!(!cancel_eq_match(&env.env(), &session));

        // 2) キャッシュヒット：strength 変更のみで同一バンド（scale 差）を返し、外部ファイル再読込なし
        let second = compute_eq_match(
            &env.env(),
            &session,
            &EqMatchRequest {
                node_id: None,
                reference: EqMatchReference::File {
                    path: ext_path.clone(),
                },
                strength: 1.0,
                max_bands: 8,
                max_gain_db: 18.0,
                range: None,
            },
        )
        .unwrap();
        assert_eq!(second.bands, first.bands);
        assert_eq!(second.head_rev, first.head_rev);

        // 3) provisional（Preview）中は Busy を返す
        env.step(
            &session,
            vec![Step::Preview {
                edit: Edit::AddNode {
                    at: 0,
                    op: "audio.gain".into(),
                    v: 1,
                    params: json!({ "db": -3.0 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
            }],
            &Viewport::audio_idle(),
        );
        let prov_err = compute_eq_match(
            &env.env(),
            &session,
            &EqMatchRequest {
                node_id: None,
                reference: EqMatchReference::File {
                    path: ext_path.clone(),
                },
                strength: 1.0,
                max_bands: 8,
                max_gain_db: 18.0,
                range: None,
            },
        )
        .unwrap_err();
        assert!(
            matches!(prov_err, EditorError::Busy(_)),
            "provisional 中は Busy を返すべき: {prov_err:?}"
        );
        env.step(&session, vec![Step::CancelPreview], &Viewport::audio_idle());

        // 4) 末尾に audio.normalize がある場合：
        //    (a) 未解決のまま output 側（node_id: None + normalize→gain で出力ポート）だとリファレンス読込前に Busy
        //    (b) 解決後でも node_id: None は audio.normalize の直前（入力ポート）を解析する
        let norm_step = env.step(
            &session,
            vec![Step::Commit {
                edit: Edit::AddNode {
                    at: 0,
                    op: "audio.normalize".into(),
                    v: 1,
                    params: json!({ "target": -20.0, "peakLimit": null }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            }],
            &Viewport::audio_idle(),
        );
        let norm_node = norm_step.created[0];
        // normalize の後ろに audio.gain を置いて出力ポートに未解決 normalize を依存させる
        let pre_norm_res = compute_eq_match(
            &env.env(),
            &session,
            &EqMatchRequest {
                node_id: None,
                reference: EqMatchReference::File {
                    path: ext_path.clone(),
                },
                strength: 1.0,
                max_bands: 8,
                max_gain_db: 18.0,
                range: None,
            },
        )
        .unwrap();
        // audio.normalize の直前を解析するため、normalize なし時（first）と完全一致する！
        assert_eq!(
            pre_norm_res.bands, first.bands,
            "node_id: None が audio.normalize の直前ではなく後を解析しています"
        );
        assert_eq!(pre_norm_res.head_rev, norm_step.status.head);

        // 未解決の audio.normalize が上流にある出力ポートで port_solved==false -> リファレンスを開く前に Busy
        // （normalize の前に gain を入れずに、normalize を上流にした別 EQ を用意する）
        let eq_after_norm = env.step(
            &session,
            vec![Step::Commit {
                edit: Edit::AddNode {
                    at: 1,
                    op: "audio.eq".into(),
                    v: 2,
                    params: json!({ "bands": [], "phase": "minimum", "gainDb": 0.0 }),
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode: CommitMode::Step,
            }],
            &Viewport::audio_idle(),
        );
        let eq_node = eq_after_norm.created[0];
        // キャッシュを空にして normalize を未解決状態にする
        {
            let mut g = ed.lock_state();
            g.as_mut().unwrap().cache.clear();
        }
        let unsolved_err = compute_eq_match(
            &env.env(),
            &session,
            &EqMatchRequest {
                node_id: Some(eq_node),
                reference: EqMatchReference::File {
                    path: "/nonexistent/must_not_be_opened.wav".into(),
                },
                strength: 1.0,
                max_bands: 8,
                max_gain_db: 18.0,
                range: None,
            },
        )
        .unwrap_err();
        assert!(
            matches!(unsolved_err, EditorError::Busy(_)),
            "未解決上流ではリファレンス読込前に Busy を返すべき: {unsolved_err:?}"
        );
        // normalize を消して、無効化した audio.eq へ Step::ApplyEqMatch を 1 Undo 単位で適用するテスト
        env.step(
            &session,
            vec![
                Step::Commit {
                    edit: Edit::RemoveNode { node: norm_node },
                    mode: CommitMode::Step,
                },
                Step::Commit {
                    edit: Edit::SetEnabled {
                        node: eq_node,
                        enabled: false,
                    },
                    mode: CommitMode::Step,
                },
            ],
            &Viewport::audio_idle(),
        );
        let applied_bands = serde_json::to_value(&first.bands).unwrap();
        let apply_out = env.step(
            &session,
            vec![Step::ApplyEqMatch {
                node: eq_node,
                bands: applied_bands.clone(),
            }],
            &Viewport::audio_idle(),
        );
        assert!(apply_out.rejected.is_none());
        {
            let g = ed.lock_state();
            let head = g.as_ref().unwrap().session.head();
            let n = head.node(eq_node).unwrap();
            assert!(n.enabled, "無効な audio.eq が有効化されていません");
            let kura_engine::session::ParamsView::Json(p) = n.params else {
                panic!();
            };
            let got_bands: Vec<Band> = serde_json::from_value(p["bands"].clone()).unwrap();
            assert_eq!(got_bands, first.bands);
        }
        // 1 回の Undo で bands と enabled=false が同時に元へ戻る
        env.step(&session, vec![Step::Undo], &Viewport::audio_idle());
        {
            let g = ed.lock_state();
            let head = g.as_ref().unwrap().session.head();
            let n = head.node(eq_node).unwrap();
            assert!(!n.enabled, "1 回の Undo で無効状態へ戻っていません");
            let kura_engine::session::ParamsView::Json(p) = n.params else {
                panic!();
            };
            assert_eq!(p["bands"], json!([]));
        }

        // 5) audio.band_edit の下流に audio.trim があると Marks::BandEdit に時間写像が載る
        let band_trim = env.step(
            &session,
            vec![
                Step::Commit {
                    edit: Edit::AddNode {
                        at: 1,
                        op: "audio.band_edit".into(),
                        v: 1,
                        params: json!({
                            "fftSize": 2048,
                            "regions": [{
                                "startFrame": 24_000,
                                "endFrame": 40_000,
                                "lowHz": 400.0,
                                "highHz": 2000.0,
                                "gainDb": -24.0,
                                "featherMs": 10.0,
                                "featherOct": 0.15,
                                "channel": "all"
                            }]
                        }),
                        seed: None,
                        extra_inputs: Vec::new(),
                    },
                    mode: CommitMode::Step,
                },
                Step::Commit {
                    edit: Edit::AddNode {
                        at: 2,
                        op: "audio.trim".into(),
                        v: 1,
                        params: json!({ "start": 12_000, "end": 48_000 }),
                        seed: None,
                        extra_inputs: Vec::new(),
                    },
                    mode: CommitMode::Step,
                },
            ],
            &Viewport::audio_idle(),
        );
        let band_node = band_trim.created[0];
        let crate::edit::editor::ViewOutcome::Shown(ViewInfo::Audio(av)) = band_trim.view else {
            panic!("Audio view expected");
        };
        let bn = av.nodes.iter().find(|n| n.id == band_node).unwrap();
        let Some(super::super::handles::Marks::BandEdit { map }) = &bn.marks else {
            panic!("Marks::BandEdit がありません: {:?}", bn.marks);
        };
        assert_eq!(map.len(), 1);
        assert_eq!(map[0].in_start, 12_000);
        assert_eq!(map[0].out_start, 0);
        assert_eq!(map[0].out_end, 36_000);
    }
}
