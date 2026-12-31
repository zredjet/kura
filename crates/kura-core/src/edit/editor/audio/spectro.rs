//! スペクトログラムの要求（M17 段 8。docs/editing.md §18.4・§12.12、docs/design.md「スペクトログラム」）。
//!
//! 式とタイルはスペクトルの面と同じ（`kura-spec/1`。ストア・配信は [`super::spec`]）。違うのは、見えている区間を丸ごと、
//! 時間の縮小のレベルで作ること。
//!
//! - 表示の要求（`AudioViewport::spectro`）が、ポート（ノードの入力・出力。なければ出力）・チャンネルの選び方（分ける・1 つ）・
//!   面の幅（CSS の画素）・作り始め位置（再生位置か、止まっていればカーソル。出力のフレーム）を指す。
//! - レベル：見えている区間（`AudioViewport::visible`。なければ全体）をポートのフレームに写像し（下流の resample・trim の写像を
//!   通す）、「1 画素に 1 列以上」の最も粗いレベルを選ぶ（[`pick_level`]：1 列のサンプル f_l·hop × 幅 ≤ 区間のサンプル）。要求する量
//!   （レベル l 以上の列 × チャンネル。[`chunk_bytes`]）が [`SPECTRO_BYTES`] を超えれば 1 レベルずつ粗くし、いちばん粗いレベルでも
//!   超えれば作り始め位置から遠いタイルを切る（切ったタイルは `ready`・`pending` に入らない）。
//! - 作る順：レベル l のタイル（f_l チャンク）を作り始め位置に近い順に並べ、ストアに欠けたチャンクを続いたまとまり（
//!   `group_chunks` まで）ごとに作る。1 つのまとまりはポートを 1 回だけ流し、要るチャンネルをすべて式に通して、レベル l 以上の
//!   列をストア（アナライザと分け合う。面はどちらか一方）に入れる。
//! - 1 回の要求で作る量：バックグラウンドの要求は区切りの締め切りで（波形のレベル・計測が残っていれば半分。`Limit::split`）、ほかの要求
//!   （編集操作・表示・ストリーミング求解の間の表示）は `INLINE_CHUNKS` チャンクまで。速さの見積もりはアナライザと分ける（1 チャンクで
//!   流すのは同じでも、通すチャンネルの数が違う）。操作中は、前の要求からキーが変わったポートを作らない（画面は前のキーの画像のまま。
//!   アナライザと同じ規則）。
//! - 部分の作り直し：文書の出力は、アナライザと同じキーの移り（`Lineage`）で、変わった区間に掛からないチャンクの列を前のキーから
//!   全レベルでコピーする。

use std::collections::BTreeSet;
use std::time::Instant;

use kura_engine::audio::spec::{SpecChannel, SpecInput, SpecParams};
use kura_engine::doc::NodeId;
use kura_engine::render::Plan;
use kura_engine::render::region::PartialValue;
use kura_engine::value::AUDIO_CHUNK;
use kura_engine::{EngineError, Monitor};

use super::super::view::AudioViewport;
use super::super::{Editor, State};
use super::slice::{Limit, Pace, WorkProgress};
use super::spec::{
    INLINE_CHUNKS, Port, PortMeta, SPEC_STORE_BYTES, SpecSide, chan_code, group_chunks, key_hex,
    runs,
};
use super::timeline::SourcePiece;

/// 1 回の要求で作る列の量の上限（バイト。ストアの半分：残りは前のキーの列と、アナライザの列のため）。
pub const SPECTRO_BYTES: u64 = SPEC_STORE_BYTES / 2;

/// スペクトログラムのチャンネルの選び方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpectroChannels {
    /// チャンネルごとのレーン（波形と同じ。モノラルは 1 レベル）。
    Split,
    /// 1 つ（和・M・S・各チャンネル）。
    One(SpecChannel),
}

impl SpectroChannels {
    /// `channels` チャンネルのポートで作るチャンネル（選べなければ空）。
    pub fn resolve(self, channels: u16) -> Vec<SpecChannel> {
        match self {
            Self::Split => (0..channels).map(SpecChannel::Index).collect(),
            Self::One(c) if c.valid_for(usize::from(channels)) => vec![c],
            Self::One(_) => Vec::new(),
        }
    }
}

/// スペクトログラムの要求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpectroRequest {
    /// ノード（None は文書の出力）。
    pub node: Option<NodeId>,
    pub side: SpecSide,
    pub channels: SpectroChannels,
    /// 面の幅（CSS の画素。レベルを選ぶ。0 は 1 として扱う）。
    pub width: u32,
    /// 作り始め位置（再生位置か、止まっていればカーソル。出力のフレーム）。None は見えている区間の先頭から。
    pub anchor: Option<u64>,
}

/// スペクトログラムの状態（表示の情報）。
#[derive(Debug, Clone, PartialEq)]
pub struct SpectroInfo {
    pub node: Option<NodeId>,
    pub side: SpecSide,
    /// ポートのチャンネルの数。
    pub port_channels: u16,
    /// 作るチャンネル（分けるなら各チャンネルの番号）。選べないチャンネル（ステレオでない M・S、ない番号）を要求すれば空で、
    /// 何も作らない（通知なしに別のチャンネルにしない。フロントが選び直す）。
    pub channels: Vec<SpecChannel>,
    /// ポートのキー（指紋の先頭 16 バイトの 16 進。配信の URL に入れる）。
    pub key: String,
    /// ポートのレート・長さ（サンプル）。
    pub rate: u32,
    pub frames: u64,
    /// 式の窓の大きさ・hop・帯域の数（`kura-spec/1`）。
    pub n: u32,
    pub hop: u32,
    pub bands: u32,
    /// 出力のフレーム → ポートのフレームの写像の区分（`in` がポート）。
    pub map: Vec<SourcePiece>,
    /// 選んだ時間の縮小のレベルと、その 1 列の STFT のフレームの数 f_l（レベルのタイル 1 枚は f_l チャンク）。
    pub level: u8,
    pub per_column: u64,
    /// ストアにあるレベルのタイルの番号の区間（半開。どのチャンネルもそろったもの）。
    pub ready: Vec<(u64, u64)>,
    /// 要求したタイルのうち、まだ作っていないものがある。
    pub pending: bool,
    /// 要求したチャンクの数と、そのうちストアにそろっている数（作っている間の n%）。
    pub wanted: u64,
    pub built: u64,
}

/// セッションのスペクトログラムの処理（`SpecJob` の中）。
#[derive(Default)]
pub(crate) struct SpectroJob {
    /// 1 チャンクを作る速さ（ポートを流してチャンネルをすべて通す。アナライザと分ける）。
    pub(crate) pace: Pace,
    /// 前の要求のポートとそのキー（操作中に、キーが変わったポートを作らないため）。
    last: Option<(Option<NodeId>, SpecSide, [u8; 16])>,
    /// テスト：ポートを流した回数。
    #[cfg(test)]
    pub(crate) streams: u64,
}

impl SpectroJob {
    /// ポートの前のキーを `key` に替え、前の要求と同じポートで同じキーだったか（初めて・ほかのポートなら偽）。
    fn same_key(&mut self, node: Option<NodeId>, side: SpecSide, key: [u8; 16]) -> bool {
        let same = self.last == Some((node, side, key));
        self.last = Some((node, side, key));
        same
    }
}

/// レベルを選ぶ：1 列のサンプル（f_l·hop）× 幅 `width` が区間のサンプルの数 `span` 以下の、最も粗いレベル（レベル 0 でも収まらなければ 0）。
pub fn pick_level(params: &SpecParams, span: u64, width: u32) -> u8 {
    let (hop, width) = (params.hop() as u64, u64::from(width.max(1)));
    let mut level = 0;
    for l in 1..params.levels() {
        match params.level_frames(l) {
            Some(f) if f.saturating_mul(hop).saturating_mul(width) <= span => level = l,
            _ => break,
        }
    }
    level
}

/// 1 チャンク・1 チャンネルのレベル `level` 以上の列の量（バイト。ストアに入れる量）。
pub fn chunk_bytes(params: &SpecParams, level: u8) -> u64 {
    let (per, bands) = (params.frames_per_chunk(), params.bands().len() as u64);
    (level..params.levels())
        .filter_map(|l| params.level_frames(l))
        .map(|f| per.div_ceil(f.max(1)).saturating_mul(bands))
        .fold(0, u64::saturating_add)
}

/// 区間（ポートのサンプルの区間の列）に掛かる、f チャンクずつのタイル（チャンクの数 `total` の内）を、タイル `from` に近い順に
/// 並べる（同じ近さは前を先に）。
fn tiles_near(spans: &[(u64, u64)], f: u64, total: u64, from: u64) -> Vec<u64> {
    let (size, f) = (AUDIO_CHUNK as u64, f.max(1));
    let mut set = BTreeSet::new();
    for &(a, b) in spans {
        let (c0, c1) = (a / size, b.div_ceil(size).min(total));
        if a >= b || c0 >= c1 {
            continue;
        }
        set.extend(c0 / f..=(c1 - 1) / f);
    }
    let mut out: Vec<u64> = set.into_iter().collect();
    out.sort_by_key(|t| (t.abs_diff(from), *t));
    out
}

/// 要求するレベルとタイル：[`pick_level`] のレベルから、要求する量が [`SPECTRO_BYTES`] に収まるまで粗くし、それでも超えればタイルを切る。
fn plan_tiles(
    params: &SpecParams,
    spans: &[(u64, u64)],
    width: u32,
    total: u64,
    from_chunk: u64,
    channels: u64,
) -> (u8, u64, Vec<u64>) {
    let span: u64 = spans.iter().map(|(a, b)| b.saturating_sub(*a)).sum();
    let mut level = pick_level(params, span, width);
    loop {
        let f = params.level_frames(level).unwrap_or(1).max(1);
        let mut tiles = tiles_near(spans, f, total, from_chunk / f);
        let per_tile = f
            .saturating_mul(chunk_bytes(params, level))
            .saturating_mul(channels.max(1));
        let fits = (tiles.len() as u64).saturating_mul(per_tile) <= SPECTRO_BYTES;
        if fits || level + 1 >= params.levels() {
            let cap = (SPECTRO_BYTES / per_tile.max(1)).max(1);
            tiles.truncate(usize::try_from(cap).unwrap_or(usize::MAX));
            return (level, f, tiles);
        }
        level += 1;
    }
}

impl Editor {
    /// 表示の要求のスペクトログラム（モジュールの説明）：`plan` は表示の計画、`shown` はその表示の値、`out_frames` は出力の
    /// 長さ。`limit` はバックグラウンド処理の区切り（None は編集操作・表示の要求）。要求がない・ポートを解けなければ None（フロントは出力に
    /// 戻す）。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::edit::editor) fn advance_spectro(
        &self,
        st: &mut State,
        plan: &Plan,
        shown: &PartialValue,
        avp: &AudioViewport,
        out_frames: u64,
        mut limit: Option<&mut Limit>,
        progress: &mut WorkProgress,
        mon: &dyn Monitor,
    ) -> Option<SpectroInfo> {
        let req = avp.spectro.as_ref()?;
        let port = self.resolve_port(st, plan, req.node, req.side)?;
        let params = st.audio.as_mut()?.spec.params(port.rate).ok()?;
        let channels = req.channels.resolve(port.channels);
        let codes: Vec<u16> = channels.iter().map(|c| chan_code(*c)).collect();
        let size = AUDIO_CHUNK as u64;
        let total = port.frames.div_ceil(size);
        // 見えている区間（なければ全体）と作り始め位置をポートに写像する
        let spans = port.to_port(&[avp.visible.unwrap_or((0, out_frames))]);
        let from = req
            .anchor
            .and_then(|x| port.to_port(&[(x, x.saturating_add(1))]).first().copied())
            .or_else(|| spans.first().copied())
            .map_or(0, |s| s.0);
        // タイルの割り方はフロントと同じ：サンプル x は中心が近いフレームの列（x + hop/2 のチャンク）に入る
        let half = params.hop() as u64 / 2;
        let tiled: Vec<(u64, u64)> = spans
            .iter()
            .map(|&(a, b)| (a.saturating_add(half), b.saturating_add(half)))
            .collect();
        let (level, f, tiles) = plan_tiles(
            &params,
            &tiled,
            req.width,
            total,
            from / size,
            codes.len() as u64,
        );
        let chunks_of =
            |t: u64| t.saturating_mul(f)..t.saturating_add(1).saturating_mul(f).min(total);
        let wanted: Vec<u64> = if codes.is_empty() {
            Vec::new()
        } else {
            tiles.iter().flat_map(|&t| chunks_of(t)).collect()
        };
        let key = port.key;
        // 操作中は、前の要求からキーが変わったポートを作らない
        let same_key = st
            .audio
            .as_mut()?
            .spec
            .spectro
            .same_key(req.node, req.side, key);
        let may_build = !avp.interacting || same_key;
        // 部分の作り直し（文書の出力だけ）：前のキーの列のうち、変わった区間に掛からないものをコピーする（要求するレベル以上だけ）
        self.inherit_tiles(st, &port, &params, &codes, &wanted, level..params.levels());
        let has = |p: &super::super::Published, c: u64| {
            codes
                .iter()
                .all(|code| p.spec.contains(&(key, *code, level, c)))
        };
        let order: Vec<u64> = {
            let p = self.lock_published();
            wanted.iter().copied().filter(|c| !has(&p, *c)).collect()
        };
        let mut left: BTreeSet<u64> = order.iter().copied().collect();
        let group = group_chunks(&params, port.channels);
        let mut inline = INLINE_CHUNKS;
        let mut built_any = false;
        for &c0 in &order {
            if !may_build {
                break;
            }
            if !left.contains(&c0) {
                continue;
            }
            let want = match limit.as_deref_mut() {
                Some(l) => {
                    let pace = st
                        .audio
                        .as_ref()
                        .map(|a| a.spec.spectro.pace)
                        .unwrap_or_default();
                    l.grant(&pace, group)
                }
                None => inline.min(group),
            };
            if want == 0 {
                break;
            }
            // 先頭のチャンクから続いた欠けを want まで
            let mut c1 = c0 + 1;
            while c1 - c0 < want && left.contains(&c1) {
                c1 += 1;
            }
            let started = Instant::now();
            match self.build_spectro(
                st, plan, shown, &port, &params, &channels, level, c0, c1, mon,
            ) {
                Ok(()) => {
                    built_any = true;
                    let n = c1 - c0;
                    progress.moved = progress.moved.saturating_add(n);
                    if limit.is_none() {
                        inline = inline.saturating_sub(n);
                    }
                    if let Some(a) = st.audio.as_mut() {
                        a.spec.spectro.pace.note(n, started.elapsed());
                    }
                    for c in c0..c1 {
                        left.remove(&c);
                    }
                }
                Err(e) if matches!(e.root(), EngineError::Canceled) => break,
                Err(err) => {
                    // ポートに届く申告した解析がまだない（ストリーミング求解の前）ときは拒否される。ほかは通知する
                    if !matches!(err.root(), EngineError::Unsupported(_)) {
                        tracing::warn!(%err, "スペクトログラムのタイルを作れません");
                    }
                    progress.blocked = true;
                    break;
                }
            }
        }
        if built_any {
            Self::rebase_lineage(st, &port);
        }
        // ストアと照合して決める（作ったあとに追い出されたものは作っていないのと同じ）。配信が引けるよう、ポートの形を
        // 新しいものとして再保持する
        let (ready, built) = {
            let mut p = self.lock_published();
            p.spec.note_port(key, PortMeta::of(&params, port.frames));
            let ready: Vec<u64> = if codes.is_empty() {
                Vec::new()
            } else {
                tiles
                    .iter()
                    .copied()
                    .filter(|&t| chunks_of(t).all(|c| has(&p, c)))
                    .collect()
            };
            let built = wanted.iter().filter(|&&c| has(&p, c)).count() as u64;
            (runs(ready), built)
        };
        Some(SpectroInfo {
            node: port.node,
            side: req.side,
            port_channels: port.channels,
            channels,
            key: key_hex(&key),
            rate: port.rate,
            frames: port.frames,
            n: params.n() as u32,
            hop: params.hop() as u32,
            bands: params.bands().len() as u32,
            map: port.map.clone(),
            level,
            per_column: f,
            ready,
            pending: built < wanted.len() as u64,
            wanted: wanted.len() as u64,
            built,
        })
    }

    /// ポートのチャンク [c0, c1) を 1 回だけ流し、チャンネル `channels` を式に通して、レベル `level` 以上の列をストアに入れる。
    #[allow(clippy::too_many_arguments)]
    fn build_spectro(
        &self,
        st: &mut State,
        plan: &Plan,
        shown: &PartialValue,
        port: &Port,
        params: &SpecParams,
        channels: &[SpecChannel],
        level: u8,
        c0: u64,
        c1: u64,
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        let (a, b) = params.needed_span(c0, c1, port.frames);
        let planes = self.port_samples(st, plan, Some(shown), port, a, b, mon)?;
        #[cfg(test)]
        if let Some(au) = st.audio.as_mut() {
            au.spec.spectro.streams += 1;
        }
        let input = SpecInput {
            start: a,
            len: port.frames,
            planes: &planes,
        };
        for &chan in channels {
            let chunks = self
                .runtime
                .preview(|_| params.chunks(&input, chan, c0, c1, mon))?;
            self.keep_chunks(
                st,
                params,
                chan,
                port,
                &chunks,
                Some(level..params.levels()),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(rate: u32) -> SpecParams {
        SpecParams::for_rate(rate).unwrap()
    }

    /// レベルは「1 画素に 1 列以上」の最も粗いもの。
    #[test]
    fn levels_are_the_coarsest_with_a_column_per_pixel() {
        let p = params(48_000);
        let col = |l: u8| p.level_frames(l).unwrap() * p.hop() as u64;
        assert_eq!(pick_level(&p, 1_000 * col(0), 1_000), 0);
        assert_eq!(pick_level(&p, 1_000 * col(1) - 1, 1_000), 0);
        assert_eq!(pick_level(&p, 1_000 * col(1), 1_000), 1);
        assert_eq!(pick_level(&p, 1_000 * col(3), 1_000), 3);
        assert_eq!(pick_level(&p, u64::MAX, 1_000), 3, "いちばん粗いレベルまで");
        assert_eq!(pick_level(&p, 10, 0), 0, "幅 0 は 1");
        // 60 分の 48 kHz を 1,500 画素で：レベル 3（1 列 65,536 サンプル）
        assert_eq!(pick_level(&p, 60 * 60 * 48_000, 1_500), 3);
        // 192 kHz はレベル 2（16 フレーム）まで
        let hi = params(192_000);
        assert_eq!(hi.levels(), 3);
        assert_eq!(pick_level(&hi, u64::MAX, 1), 2);
    }

    /// 1 チャンクの量はレベル l 以上の列の和。
    #[test]
    fn chunk_bytes_sum_the_coarser_levels() {
        let p = params(48_000);
        let bands = p.bands().len() as u64;
        assert_eq!(chunk_bytes(&p, 0), (64 + 16 + 4 + 1) * bands);
        assert_eq!(chunk_bytes(&p, 3), bands);
        let lo = params(8_000);
        assert_eq!(lo.frames_per_chunk(), 512);
        assert_eq!(chunk_bytes(&lo, 4), (2 + 1) * lo.bands().len() as u64);
    }

    /// タイルは作り始め位置に近い順（同じ近さは前を先に）で、重ならない。
    #[test]
    fn tiles_start_near_the_anchor() {
        let c = AUDIO_CHUNK as u64;
        assert_eq!(
            tiles_near(&[(0, 10 * c)], 1, 100, 4),
            vec![4, 3, 5, 2, 6, 1, 7, 0, 8, 9]
        );
        assert_eq!(tiles_near(&[(0, 10 * c)], 4, 100, 0), vec![0, 1, 2]);
        assert_eq!(
            tiles_near(&[(5 * c, 6 * c), (0, 2 * c), (c, 6 * c)], 1, 100, 0),
            vec![0, 1, 2, 3, 4, 5]
        );
        assert_eq!(
            tiles_near(&[(0, 10 * c)], 1, 3, 0),
            vec![0, 1, 2],
            "長さの内"
        );
        assert!(tiles_near(&[(7, 7)], 1, 3, 0).is_empty());
    }

    /// 要求する量が上限を超えればレベルを粗くし、いちばん粗いレベルでも超えればタイルを切る。
    #[test]
    fn plans_coarsen_then_cut() {
        let p = params(48_000);
        let c = AUDIO_CHUNK as u64;
        // レベル 0 を選ぶ幅で 300 チャンク・2 チャンネル：レベル 0 は約 25 MB で収まらず、レベル 1 で収まる
        let span = [(0, 300 * c)];
        let width = u32::try_from(300 * 64).unwrap();
        assert_eq!(pick_level(&p, 300 * c, width), 0);
        let (level, f, tiles) = plan_tiles(&p, &span, width, 300, 0, 2);
        assert_eq!((level, f), (1, 4));
        assert_eq!(tiles.len(), 75);
        // いちばん粗いレベルで 1 万チャンク・8 チャンネル：タイルを切る
        let (level, f, tiles) = plan_tiles(&p, &[(0, 10_000 * c)], 1, 10_000, 0, 8);
        assert_eq!((level, f), (3, 64));
        let per_tile = 64 * chunk_bytes(&p, 3) * 8;
        assert_eq!(tiles.len() as u64, SPECTRO_BYTES / per_tile);
        assert!(tiles.len() < 157);
    }

    /// 分けるならポートのチャンネルすべて、1 つなら選べるときだけ。
    #[test]
    fn channels_resolve_per_port() {
        assert_eq!(
            SpectroChannels::Split.resolve(2),
            vec![SpecChannel::Index(0), SpecChannel::Index(1)]
        );
        assert_eq!(
            SpectroChannels::One(SpecChannel::Mid).resolve(2),
            vec![SpecChannel::Mid]
        );
        assert!(SpectroChannels::One(SpecChannel::Mid).resolve(1).is_empty());
        assert!(
            SpectroChannels::One(SpecChannel::Index(2))
                .resolve(2)
                .is_empty()
        );
        assert_eq!(
            SpectroChannels::One(SpecChannel::Sum).resolve(1),
            vec![SpecChannel::Sum]
        );
    }
}
