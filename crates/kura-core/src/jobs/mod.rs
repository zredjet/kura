//! 長い処理（取り込み・サムネイル・プロキシ・ダウンロード・キャプチャ・書き出し・解析・編集の保存）を jobs テーブル経由で動かす。
//!
//! - 種類ごとに同時実行数を決める（docs/architecture.md §5）。
//! - 譲る相手（[`JobKind::yields_to`]）が動いている・待っている間は取り出さず、動いていれば区切りで譲らせる
//!   （`JobEnd::Yield` で queued に戻る。一時停止にはしない）。
//! - 進捗はイベントとして 200ms 以上の間隔で送る。
//! - アプリが落ちて `running` のまま残ったジョブは、次に開いたときに `queued` に戻して再開する。

mod manager;
mod store;
mod throttle;

pub use manager::{Control, EventSink, JobContext, JobEnd, JobHandler, JobManager};
pub use store::{JobFilter, JobRecord, save_partial};
pub use throttle::Throttle;

use serde::{Deserialize, Serialize};

/// ジョブの ID（jobs.id）。
pub type JobId = i64;

/// ジョブの種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobKind {
    Import,
    Thumbnail,
    Proxy,
    Download,
    Capture,
    /// 書き出し（FR-SYS-02）。
    Export,
    /// 解析（M11。画像・音声の事実と波形のレベル。取り込み・サムネイル・保存に譲る）。
    Analyze,
    /// 編集の保存（M12 の段 2。上書き・別名・元に戻す。1 本ずつ。利用者が待つので誰にも譲らない）。
    Edit,
    /// 置き換えたバージョンのファイルと孤立した文書の部品・アンカーの片付け（M12 の段 3。`edit::gc`。1 本ずつ。取り込み・サムネイル・
    /// 保存・解析・書き出し・ダウンロード・キャプチャ・一括に譲る）。
    Gc,
    /// 一括加工（M14 段 4。`edit::batch`。1 本ずつ。保存に譲る）。
    Batch,
    /// 登録したプロジェクトの再照合（M15 段 2。`project::scan`。1 本ずつ。取り込みに譲る）。
    Project,
    /// 退役する読み取り側の記録をアンカーへ移す（M16 段 5。`edit::retire`。1 本ずつ。GC と同じ相手と GC に譲る）。
    Retire,
    /// 知覚ハッシュのバックフィル（M30。`near_dup::job`。1 本ずつ。取り込み・サムネイル・編集・解析等に譲る）。
    Phash,
}

impl JobKind {
    /// すべての種類（テストと一覧用）。
    pub const ALL: [Self; 13] = [
        Self::Import,
        Self::Thumbnail,
        Self::Proxy,
        Self::Download,
        Self::Capture,
        Self::Export,
        Self::Analyze,
        Self::Edit,
        Self::Gc,
        Self::Batch,
        Self::Project,
        Self::Retire,
        Self::Phash,
    ];

    /// DB に保存する名前。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Thumbnail => "thumbnail",
            Self::Proxy => "proxy",
            Self::Download => "download",
            Self::Capture => "capture",
            Self::Export => "export",
            Self::Analyze => "analyze",
            Self::Edit => "edit",
            Self::Gc => "gc",
            Self::Batch => "batch",
            Self::Project => "project",
            Self::Retire => "retire",
            Self::Phash => "phash",
        }
    }

    /// DB の名前から戻す。
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "import" => Self::Import,
            "thumbnail" => Self::Thumbnail,
            "proxy" => Self::Proxy,
            "download" => Self::Download,
            "capture" => Self::Capture,
            "export" => Self::Export,
            "analyze" => Self::Analyze,
            "edit" => Self::Edit,
            "gc" => Self::Gc,
            "batch" => Self::Batch,
            "project" => Self::Project,
            "retire" => Self::Retire,
            "phash" => Self::Phash,
            _ => return None,
        })
    }

    /// 同時に動かす数（download 2、ほかは 1）。サムネイルは 1 本のジョブの中でコア数の並列にする
    /// （未作成のものをまとめて処理するので、複数動かすと同じアイテムを取り合う）。解析も 1 本（書き込み側を 1 つにする）。
    /// 保存も 1 本（一括のプールとメモリの予算を使い、台帳のゲートを書きの側で持つ。M12）、GC も 1 本。
    pub fn concurrency(self) -> usize {
        match self {
            Self::Download => 2,
            Self::Import
            | Self::Thumbnail
            | Self::Proxy
            | Self::Capture
            | Self::Export
            | Self::Analyze
            | Self::Edit
            | Self::Gc
            | Self::Batch
            | Self::Project
            | Self::Retire
            | Self::Phash => 1,
        }
    }

    /// 譲る相手：この種類のジョブが（登録されていて）動いている・待っている間は、この種類を取り出さず、動いていれば
    /// `JobContext::should_yield` で通知して区切りで `JobEnd::Yield` を返させる。解析は取り込み（NFR-05）とサムネイル
    /// （NFR-04）と保存（M12。同じ一括のプールと予算を使い、利用者が待っている）に譲る。ダウンロードはネットワーク待ちなので
    /// 譲らない。保存は利用者が待つので誰にも譲らない。GC（M12 の段 3）は急がない片付けなので、取り込み・サムネイル・保存・
    /// 解析・書き出し・ダウンロード・キャプチャに譲る（照合の作り直しは一括のプールと予算を使い、消すときは台帳のゲートを書きの
    /// 側で持つので、取り込み・ダウンロード・キャプチャを待たせない。プロキシは再生の都合で動くので譲らない）。種類を足したら
    /// 必ずここに書く（網羅の match。M14 の一括も同じ一括のプールと予算を使うので、足すときに解析・GC が譲るかを決める）。
    pub fn yields_to(self) -> &'static [JobKind] {
        match self {
            Self::Analyze => &[Self::Import, Self::Thumbnail, Self::Edit, Self::Batch],
            Self::Gc => &[
                Self::Import,
                Self::Thumbnail,
                Self::Edit,
                Self::Analyze,
                Self::Export,
                Self::Download,
                Self::Capture,
                Self::Batch,
            ],
            // 一括は利用者の保存（その場で待っている）に譲る（同じ一括のプールと予算・台帳のゲートを使う。M14 段 4）
            Self::Batch => &[Self::Edit],
            // プロジェクトの再照合はファイルを読んでハッシュするので、取り込み（NFR-05）に譲る（M15 段 2）
            Self::Project => &[Self::Import],
            // 退役する読み取り側の移し替えは急がない（段 10 の前に 1 度回ればよい）ので、GC と同じ相手と GC に譲る（元を読み直して
            // アンカーを書き、台帳のゲートを書きの側で持つ。M16 段 5）
            Self::Retire => &[
                Self::Import,
                Self::Thumbnail,
                Self::Edit,
                Self::Analyze,
                Self::Export,
                Self::Download,
                Self::Capture,
                Self::Batch,
                Self::Gc,
            ],
            // 知覚ハッシュ計算はバックグラウンド整理用なので、取り込み・サムネイル・編集・解析・書き出し等に譲る（M30）
            Self::Phash => &[
                Self::Import,
                Self::Thumbnail,
                Self::Edit,
                Self::Analyze,
                Self::Export,
                Self::Download,
                Self::Capture,
                Self::Batch,
            ],
            Self::Import
            | Self::Thumbnail
            | Self::Proxy
            | Self::Download
            | Self::Capture
            | Self::Export
            | Self::Edit => &[],
        }
    }

    /// 一時停止中のこの種類のジョブがあるとき、`ensure_queued` で新しく投入しない（利用者の一時停止を、次の取り込みが
    /// 勝手に外さない）。解析だけ（ほかは取り込みのたびに再投入する今の振る舞いのまま）。
    pub fn keeps_pause(self) -> bool {
        match self {
            Self::Analyze => true,
            Self::Import
            | Self::Thumbnail
            | Self::Proxy
            | Self::Download
            | Self::Capture
            | Self::Export
            | Self::Edit
            | Self::Gc
            | Self::Batch
            | Self::Project
            | Self::Retire
            | Self::Phash => false,
        }
    }
}

/// ジョブの状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
    Canceled,
}

impl JobState {
    /// DB に保存する名前。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }

    /// DB の名前から戻す。
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "paused" => Self::Paused,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "canceled" => Self::Canceled,
            _ => return None,
        })
    }

    /// 終わった状態か（done / failed / canceled）。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Canceled)
    }
}

/// フロントへ送る進捗（`job://progress`）。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobEvent {
    pub id: JobId,
    pub kind: JobKind,
    pub state: JobState,
    /// 0.0〜1.0。わからなければ None。
    pub progress: Option<f64>,
    /// 画面に出す一行（例：「38 / 122 項目」）。
    pub message: Option<String>,
    /// 終わったときの結果（種類ごとの JSON）。
    pub result_json: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ALL` がすべての種類を持つこと（種類を足したら、ここの match で気づく）。
    fn listed(kind: JobKind) -> bool {
        match kind {
            JobKind::Import
            | JobKind::Thumbnail
            | JobKind::Proxy
            | JobKind::Download
            | JobKind::Capture
            | JobKind::Export
            | JobKind::Analyze
            | JobKind::Edit
            | JobKind::Gc
            | JobKind::Batch
            | JobKind::Project
            | JobKind::Retire
            | JobKind::Phash => JobKind::ALL.contains(&kind),
        }
    }

    #[test]
    fn names_round_trip() {
        for kind in JobKind::ALL {
            assert!(listed(kind));
            assert_eq!(JobKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(JobKind::parse("analyze"), Some(JobKind::Analyze));
        assert_eq!(JobKind::parse("edit"), Some(JobKind::Edit));
        assert_eq!(JobKind::parse("gc"), Some(JobKind::Gc));
        assert_eq!(JobKind::parse("batch"), Some(JobKind::Batch));
        assert_eq!(JobKind::parse("retire"), Some(JobKind::Retire));
        assert_eq!(JobKind::parse("phash"), Some(JobKind::Phash));
        assert_eq!(JobKind::parse("merge"), None);
        for state in [
            JobState::Queued,
            JobState::Running,
            JobState::Paused,
            JobState::Done,
            JobState::Failed,
            JobState::Canceled,
        ] {
            assert_eq!(JobState::parse(state.as_str()), Some(state));
        }
    }

    #[test]
    fn concurrency_follows_architecture() {
        assert_eq!(JobKind::Import.concurrency(), 1);
        assert_eq!(JobKind::Download.concurrency(), 2);
        assert_eq!(JobKind::Thumbnail.concurrency(), 1);
        assert_eq!(JobKind::Analyze.concurrency(), 1);
        assert_eq!(JobKind::Edit.concurrency(), 1);
        assert_eq!(JobKind::Gc.concurrency(), 1);
        assert_eq!(JobKind::Batch.concurrency(), 1);
        assert_eq!(JobKind::Project.concurrency(), 1);
        assert_eq!(JobKind::Retire.concurrency(), 1);
        assert_eq!(JobKind::Phash.concurrency(), 1);
    }

    /// 譲る相手の表（解析は取り込み・サムネイル・保存に、GC は取り込み・サムネイル・保存・解析・書き出し・ダウンロード・
    /// キャプチャに、プロジェクトの再照合は取り込みに譲る）。自分に譲らず、譲り合いの輪がない。
    #[test]
    fn yields_to_table() {
        let table: Vec<(JobKind, &[JobKind])> =
            JobKind::ALL.iter().map(|k| (*k, k.yields_to())).collect();
        assert_eq!(
            table,
            vec![
                (JobKind::Import, &[][..]),
                (JobKind::Thumbnail, &[][..]),
                (JobKind::Proxy, &[][..]),
                (JobKind::Download, &[][..]),
                (JobKind::Capture, &[][..]),
                (JobKind::Export, &[][..]),
                (
                    JobKind::Analyze,
                    &[
                        JobKind::Import,
                        JobKind::Thumbnail,
                        JobKind::Edit,
                        JobKind::Batch
                    ][..]
                ),
                (JobKind::Edit, &[][..]),
                (
                    JobKind::Gc,
                    &[
                        JobKind::Import,
                        JobKind::Thumbnail,
                        JobKind::Edit,
                        JobKind::Analyze,
                        JobKind::Export,
                        JobKind::Download,
                        JobKind::Capture,
                        JobKind::Batch,
                    ][..]
                ),
                (JobKind::Batch, &[JobKind::Edit][..]),
                (JobKind::Project, &[JobKind::Import][..]),
                (
                    JobKind::Retire,
                    &[
                        JobKind::Import,
                        JobKind::Thumbnail,
                        JobKind::Edit,
                        JobKind::Analyze,
                        JobKind::Export,
                        JobKind::Download,
                        JobKind::Capture,
                        JobKind::Batch,
                        JobKind::Gc,
                    ][..]
                ),
                (
                    JobKind::Phash,
                    &[
                        JobKind::Import,
                        JobKind::Thumbnail,
                        JobKind::Edit,
                        JobKind::Analyze,
                        JobKind::Export,
                        JobKind::Download,
                        JobKind::Capture,
                        JobKind::Batch,
                    ][..]
                ),
            ]
        );
        for kind in JobKind::ALL {
            assert!(!kind.yields_to().contains(&kind), "{kind:?}");
            for other in kind.yields_to() {
                assert!(!other.yields_to().contains(&kind), "{kind:?} ⇄ {other:?}");
            }
        }
        let keeps: Vec<JobKind> = JobKind::ALL
            .into_iter()
            .filter(|k| k.keeps_pause())
            .collect();
        assert_eq!(keeps, vec![JobKind::Analyze]);
    }
}
