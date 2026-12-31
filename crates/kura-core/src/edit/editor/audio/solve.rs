//! 長い音声のストリーミング求解（M17 段 3。docs/editing.md §18.3・§12.12）。
//!
//! 状態を運ぶ操作（`audio.eq`）や正規化は、引数・上流が変わるたびに申告した解析（状態の表・ゲートの計測）を入力の全体に
//! 流し直す。その推定時間（`Analysis::solve_ns_per_frame` の和）が [`SYNC_SOLVE_NS`] を超えるか、出力が 32 MiB を超える
//! （`is_short` でない）ときは、編集操作ごとにロックの中で解かず：
//!
//! - ストリーミング求解は、ヘッドの計画の要る結果のキーの列で見分ける処理（[`SolveRun`]。`PresolveJob`）にして、`work: true` の要求の
//!   区切り（`WORK_SLICE`）で進める（操作中でも進める）。同じキーの列を要る間は続け、違えば作り直す（最新の編集操作だけ）。
//! - 解き終えるまでは、最後に公開した rev の計画（[`Held`]。その計画の申告した解析の結果をキャッシュの外の解析として保持する）
//!   で要求された区間を描き、同じ古い rev で公開する（表示と試聴の先読みを途切れさせない）。波形のレベル・計測は進めない。
//!   バックグラウンドの要求では、保持用の計画の表示を先に描き、区切りの残りの時間でストリーミング求解を進める（区間が替わったときの描き直しも
//!   区切りの締め切りの内に数える。M18 段 6）。
//! - 解き終えたら今の計画で描いて新しい rev を公開し（前の表示からの `changed` で今の交差フェード）、保持用の計画を替える。
//!
//! 前に公開した表示がない（開いた直後）・保持用の計画の結果がそろっていない・ストリーミングで解けない解析があるときは、今までどおりロックの
//! 中で解く。
//!
//! 重いカーネル（M17 段 7。直線位相のイコライザ）：申告した解析はないが、描くこと自体が重いカーネル（`Op::kernel_ns_per_frame`）の編集操作は、
//! 表示の範囲を描く推定（`Engine::kernel_render_ns`。キャッシュにヒットするノードは数えない）が [`SYNC_SOLVE_NS`] を超え、保持する
//! 計画が使えるとき、**操作中（ドラッグの途中）の編集操作の要求だけ**保持用の計画で描く（[`Editor::kernel_gate`]。ストリーミング求解の間と同じ
//! 応答：古い rev・`solving`）。操作が止まった要求（操作中でない）とバックグラウンドの要求（`work`。フロントは `solving` の間、止まって
//! 150 ms で出す）は、今の計画をロックの中で描く。

use std::time::Instant;

use kura_engine::audio::source::read_through;
use kura_engine::render::Plan;
use kura_engine::render::cache::Fingerprint;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::presolve::{MissingSolves, PresolveJob};
use kura_engine::render::region::Area;
use kura_engine::session::Snapshot;
use kura_engine::{EngineError, Monitor};

use super::super::{Editor, State, settle};
use super::is_short;
use super::slice::{Limit, Pace, WorkProgress};

/// 編集操作ごとにロックの中で解くストリーミング求解の推定時間の上限（ns）：NFR-11 のエンジンの中の 25 ms（段 2 の実測で決めた境。
/// docs/editing.md §18.5 の「編集操作ごとに正で描く境」）。
pub const SYNC_SOLVE_NS: f64 = 25_000_000.0;

/// 1 回の step に渡すチャンクの数の上限（ストリームの窓 1 つ。区切りの中で何度か step する。区切りの前の確保の見積もりと同じ
/// 大きさにする）。
const MAX_STEP_CHUNKS: u64 = kura_engine::audio::stream::STREAM_CHUNKS as u64;

/// 中止・予算の拒否のほかのエラー（ソースの読み・上限など）が 1 つの処理でこの回数になったら、処理を捨ててロックの中で解く今までの経路に
/// 戻す（エラーを表示の失敗として通知する。同じキーの列の間は戻さない）。
const MAX_SOLVE_ERRORS: u32 = 3;

/// 最後に公開した rev の計画と、その計画の申告した解析の結果（キャッシュに外の解析として入れて保持する）。
pub(crate) struct Held {
    pub(crate) rev: u64,
    pub(crate) plan: Plan,
    /// その rev の文書（表示の情報のノード・元のコピーを作る）。
    pub(crate) doc: Snapshot,
    pub(crate) samples_id: String,
    /// 保持している結果（キー・結果・数える大きさ）。キャッシュを空にしたあとも入れ直せるように持つ。
    pub(crate) tables: Vec<(Fingerprint, kura_engine::analysis::AnyOutput, u64)>,
    /// 計画の要る結果をすべて保持できた（古い計画の経路に使える）。
    pub(crate) complete: bool,
}

/// バックグラウンドで進めるストリーミング求解（ヘッドの計画の要る結果のキーの列で見分ける）。
pub(crate) struct SolveRun {
    pub(crate) needed: Vec<Fingerprint>,
    pub(crate) job: PresolveJob,
    pub(crate) pace: Pace,
    /// この処理のエラーの数（エラーのあと、その処理は最初から流し直すので、進んでも戻さない）。
    pub(crate) errors: u32,
}

impl SolveRun {
    /// 進み（0〜1。流し終えたフレームの割合）。
    pub(crate) fn progress(&self) -> f64 {
        let (done, total) = self.job.progress();
        if total == 0 {
            1.0
        } else {
            done as f64 / total as f64
        }
    }
}

/// 表示をどう描くか。
pub(crate) enum Gate {
    /// 今の計画で描く（要る結果がそろっている・境の内・保持用の計画がない）。
    Now,
    /// ストリーミング求解をバックグラウンドで進め、保持用の計画で描く。
    Background,
}

/// 区切りの結果。
pub(crate) enum Advanced {
    /// 解き終えた（今の計画で描ける）。
    Done,
    /// 続きがある。
    Pending,
    /// エラーが続いた：処理を捨てて、ロックの中で解く今までの経路で描く（エラーはそこで通知する）。
    Failed,
}

impl Editor {
    /// 表示を今の計画で描くか、ストリーミング求解をバックグラウンドにして保持用の計画で描くか（モジュールの説明）。処理を作り直す・捨てるのもここ。
    pub(in crate::edit::editor) fn solve_gate(
        &self,
        st: &mut State,
        full: &kura_engine::Shape,
    ) -> Gate {
        let missing = match self
            .runtime
            .preview(|e| e.missing_solves(&st.plan, &st.inputs, &st.cache, st.output))
        {
            Ok(m) => m,
            Err(err) => {
                // エラーは今の計画の描画で通知する
                tracing::debug!(%err, "要る解析を求められません");
                self.drop_solve(st);
                return Gate::Now;
            }
        };
        if missing.tasks.is_empty() || missing.unstreamable {
            self.drop_solve(st);
            return Gate::Now;
        }
        let heavy = !is_short(full) || missing.estimated_ns() > SYNC_SOLVE_NS;
        let usable = st
            .audio
            .as_ref()
            .and_then(|a| a.held.as_ref())
            .is_some_and(|h| h.complete && h.rev != st.session.rev().0);
        let needed: Vec<Fingerprint> = missing.needed.iter().map(|(k, _)| *k).collect();
        // エラーが続いて捨てたキーの列の間は、ロックの中で解く経路（エラーを通知する）。列が変われば忘れる
        let failed = st.audio.as_mut().is_some_and(|a| {
            if a.solve_failed.as_ref().is_some_and(|f| *f != needed) {
                a.solve_failed = None;
            }
            a.solve_failed.is_some()
        });
        if !heavy || !usable || failed {
            self.drop_solve(st);
            return Gate::Now;
        }
        let Some(a) = st.audio.as_mut() else {
            return Gate::Now;
        };
        if a.solve.as_ref().is_none_or(|s| s.needed != needed) {
            let mut job = PresolveJob::new(MissingSolves {
                needed: missing.needed.clone(),
                ..missing
            });
            // キャッシュにある上流の結果は処理の中の表にも持つ（追い出されても入れ子に解き直さない）
            job.seed(&missing.needed, &st.cache);
            let mut pace = Pace::default();
            if let Some(mut old) = a.solve.take() {
                // 同じキーを流している途中なら引き継ぐ（下流の申告を足した編集操作などで上流の作りかけを捨てない）
                if job.adopt(&mut old.job) {
                    pace = old.pace;
                }
            }
            a.solve = Some(SolveRun {
                needed,
                job,
                pace,
                errors: 0,
            });
        }
        Gate::Background
    }

    /// 重いカーネルのゲート（モジュールの説明）：表示の範囲 `area` を今の計画で描く推定が [`SYNC_SOLVE_NS`] を超え、保持用の計画（結果が
    /// そろい、今の rev でない）があれば true。操作中の編集操作の要求でだけ呼ぶ。見込めなければ false（今の計画で描いてエラーを
    /// 通知する）。
    pub(in crate::edit::editor) fn kernel_gate(&self, st: &State, area: &Area) -> bool {
        let usable = st
            .audio
            .as_ref()
            .and_then(|a| a.held.as_ref())
            .is_some_and(|h| h.complete && h.rev != st.session.rev().0);
        if !usable {
            return false;
        }
        match self.runtime.preview(|e| {
            e.kernel_render_ns(&st.plan, &st.inputs, &st.cache, st.output, area.clone())
        }) {
            Ok(ns) => ns > SYNC_SOLVE_NS,
            Err(err) => {
                tracing::debug!(%err, "カーネルの重さを見込めません");
                false
            }
        }
    }

    /// ストリーミング求解の処理を捨てる。
    pub(in crate::edit::editor) fn drop_solve(&self, st: &mut State) {
        if let Some(a) = st.audio.as_mut() {
            a.solve = None;
        }
    }

    /// ストリーミング求解を 1 回の区切り（`limit`）だけ進める。中止は `Canceled`（呼び出し側が Superseded か Canceled に）。予算の拒否・
    /// エラーは `progress.blocked`（次の区切りで続きから）。保持用の計画の表示が区切りを使い切っても、少なくとも 1 チャンク進める
    /// （表示が重いときもストリーミング求解が止まらない。M18 段 6）。
    pub(in crate::edit::editor) fn advance_solve(
        &self,
        st: &mut State,
        limit: &mut Limit,
        progress: &mut WorkProgress,
        mon: &dyn Monitor,
    ) -> Result<Advanced, EngineError> {
        let Some(mut run) = st.audio.as_mut().and_then(|a| a.solve.take()) else {
            return Ok(Advanced::Done);
        };
        let plan = st.plan.clone();
        let r = self.advance_run(st, &plan, &mut run, limit, progress, mon, true);
        if let Some(a) = st.audio.as_mut() {
            a.solve = Some(run);
        }
        r
    }

    /// 計画 `plan` のストリーミング求解の処理 `run` を区切り `limit` だけ進める（表示と試聴の計画で分け合う。M17 段 6）。`guarantee`
    /// なら締め切りを過ぎていても最初の 1 歩は 1 チャンク（[`Limit::grant_halves`] の `floor`）。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::edit::editor) fn advance_run(
        &self,
        st: &mut State,
        plan: &kura_engine::render::Plan,
        run: &mut SolveRun,
        limit: &mut Limit,
        progress: &mut WorkProgress,
        mon: &dyn Monitor,
        guarantee: bool,
    ) -> Result<Advanced, EngineError> {
        let mut first = guarantee;
        loop {
            if run.job.is_done() {
                return Ok(Advanced::Done);
            }
            // 処理（解析 1 つ）の先頭では見積もりを再計測する（チェーンの段ごとに 1 チャンクの重さが違う。M18 段 6）
            if matches!(run.job.next_span(1), Some((_, (0, _)))) {
                run.pace = Pace::default();
            }
            // 今の処理の残りで切る（区切りの前の確保の見積もりと、step が流す量を同じにする。処理の境をまたがない）。残りの
            // 時間の半分ずつ刻む（1 チャンクの重さが信号で揺れても締め切りを大きく越えない。M18 段 6）
            let left = run.job.left_chunks();
            let n = limit.grant_halves(&run.pace, MAX_STEP_CHUNKS.min(left.max(1)), first);
            first = false;
            if n == 0 {
                return Ok(Advanced::Pending);
            }
            let n = if left == 0 { 0 } else { n };
            let Some((port, (a, b))) = run.job.next_span(n) else {
                return Ok(Advanced::Done);
            };
            let spec = EstimateSpec::new(0)
                .all_inputs(plan, Source::Held)
                .port_area(port, Area::span(a, b));
            if let Err(err) =
                self.runtime
                    .admit_preview(plan, spec, &st.inputs, &mut st.cache, &mut st.lease)
            {
                tracing::debug!(%err, "ストリーミング求解の区切りの確保が空いていないので、あとにします");
                progress.blocked = true;
                settle(st);
                return Ok(Advanced::Pending);
            }
            let started = Instant::now();
            let (inputs, cache) = (&st.inputs, &mut st.cache);
            // ストリーミングで読む読みはソースの LRU に入れない（見えている区間のチャンクを追い出さない）
            let r = self
                .runtime
                .preview(|e| read_through(|| run.job.step(e, plan, inputs, cache, n, mon)));
            settle(st);
            match r {
                Ok(p) => {
                    run.pace.note(p.chunks, started.elapsed());
                    progress.moved = progress.moved.saturating_add(p.chunks);
                    if p.done {
                        return Ok(Advanced::Done);
                    }
                }
                Err(e) if matches!(e.root(), EngineError::Canceled) => return Err(e),
                Err(err) => {
                    run.errors = run.errors.saturating_add(1);
                    if run.errors >= MAX_SOLVE_ERRORS {
                        tracing::warn!(%err, "ストリーミング求解のエラーが続いたので、ロックの中で解きます");
                        return Ok(Advanced::Failed);
                    }
                    tracing::warn!(%err, "ストリーミング求解の区切りが失敗しました（次の区切りで続きから）");
                    progress.blocked = true;
                    return Ok(Advanced::Pending);
                }
            }
        }
    }

    /// 今の rev（`rev`、出力の指紋 `samples_id`）を公開したあと、その計画の申告した解析の結果を保持する（外の解析としてキャッシュに
    /// 入れる。前に保持していたもののうち要らなくなったものは外す）。
    pub(in crate::edit::editor) fn hold_published(
        &self,
        st: &mut State,
        rev: u64,
        samples_id: &str,
    ) {
        let needed = match self
            .runtime
            .preview(|e| e.missing_solves(&st.plan, &st.inputs, &st.cache, st.output))
        {
            Ok(m) => m.needed,
            Err(err) => {
                tracing::debug!(%err, "保持する解析を求められません");
                Vec::new()
            }
        };
        let mut tables = Vec::new();
        let mut complete = true;
        for (key, bytes) in needed {
            match st.cache.peek_analysis(&key) {
                Some(out) => {
                    st.cache.register_external_analysis(key, out.clone(), bytes);
                    tables.push((key, out, bytes));
                }
                None => complete = false,
            }
        }
        let old = st.audio.as_mut().and_then(|a| a.held.take());
        if let Some(old) = old {
            for (k, _, _) in old.tables {
                // 試聴の計画が保持しているもの（M17 段 6）は外さない
                let auditioned = st
                    .audio
                    .as_ref()
                    .is_some_and(|a| a.audition.tables.iter().any(|(t, _, _)| *t == k));
                if !tables.iter().any(|(t, _, _)| *t == k) && !auditioned {
                    // ふつうの項目に戻す（取り消しで戻ったとき、追い出されていなければ解き直さない）
                    st.cache.demote_external_analysis(&k);
                }
            }
        }
        let held = Held {
            rev,
            plan: st.plan.clone(),
            doc: st.session.current().clone(),
            samples_id: samples_id.to_string(),
            tables,
            complete,
        };
        if let Some(a) = st.audio.as_mut() {
            a.held = Some(held);
            a.stale = false;
        }
        settle(st);
    }

    /// 処理が解いた結果を、キャッシュから消えていれば外の解析として入れ直す（解き終えた区切りで今の計画を描く前。保存の待機の
    /// `clear`・追い出しのあとでもロックの中で解き直さない。続く公開で保持する結果に替わる）。
    pub(in crate::edit::editor) fn restore_solved(&self, st: &mut State) {
        let solved: Vec<_> = st
            .audio
            .as_ref()
            .and_then(|a| a.solve.as_ref())
            .map(|s| s.job.finished().to_vec())
            .unwrap_or_default();
        restore_finished(st, solved);
    }

    /// エラーが続いた処理を捨て、そのキーの列を保持する（列が変わるまでロックの中で解く経路で描く）。
    pub(in crate::edit::editor) fn fail_solve(&self, st: &mut State) {
        if let Some(a) = st.audio.as_mut()
            && let Some(run) = a.solve.take()
        {
            a.solve_failed = Some(run.needed);
        }
    }

    /// キャッシュを空にしたあと（保存の待機）、保持している結果を入れ直す。
    pub(in crate::edit::editor) fn rehold(&self, st: &mut State) {
        let tables: Vec<_> = st
            .audio
            .as_ref()
            .and_then(|a| a.held.as_ref())
            .map(|h| h.tables.clone())
            .unwrap_or_default();
        for (k, out, bytes) in tables {
            st.cache.register_external_analysis(k, out, bytes);
        }
    }
}

/// 処理が解いた結果のうちキャッシュにないものを、外の解析として入れ直す（表示と試聴のストリーミング求解で分け合う）。
pub(in crate::edit::editor) fn restore_finished(
    st: &mut State,
    solved: Vec<kura_engine::render::presolve::Solved>,
) {
    for s in solved {
        if !st.cache.contains_analysis(&s.key) {
            st.cache.register_external_analysis(s.key, s.out, s.bytes);
        }
    }
}

/// 古い計画の経路でハンドルの編集操作を拒否するか：保持用の計画で描いた表示を出している間（`stale`）、その表示の計画の時間の写像の列が、
/// ハンドルをコピーする列（ヘッドの計画。切り詰めは対象を外したもの）と違えば拒否する（利用者が見ている出力の座標を、先頭のコピーで引数に
/// 戻すと違う位置になる）。
pub(in crate::edit::editor) fn handle_blocked(
    st: &State,
    chain: &[kura_engine::render::TimeLink],
) -> Option<EngineError> {
    let a = st.audio.as_ref()?;
    if !a.stale {
        return None;
    }
    let shown = st.view.as_ref()?.plan().time_chain(st.output)?;
    let same = shown.len() == chain.len()
        && shown
            .iter()
            .zip(chain)
            .all(|(x, y)| x.time == y.time && x.enabled == y.enabled && x.node == y.node);
    if same {
        None
    } else {
        Some(EngineError::Invalid(kura_engine::Issues::one(
            kura_engine::Issue::error(
                kura_engine::IssueCode::BadParams,
                "変更を反映しています。終わってから動かしてください",
            ),
        )))
    }
}
