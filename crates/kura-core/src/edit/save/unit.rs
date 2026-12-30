//! 保存 1 件の場（M14 段 2）：保存の手順（上書き・別名で保存・版に戻す、GC の照合の作り直し）が頼るものを、ジョブの文脈から
//! 切り離す。保存のジョブは自分の文脈を [`JobUnit`] で包んで渡し、一括のジョブ（M14 段 4）はアイテムごとの場を作って渡す。
//!
//! 1 件の手順は 2 つに分かれる（[`Saver`](super::Saver)）：準備（段 0〜5。読む・描く・staging に書く。DB は読むだけで、
//! 書くのは OS のデコーダの印だけ）と、コミット（段 6〜8。台帳の門を持って予告 → 配置 → トランザクション 2）。結果の記録
//! （[`Record`]）は呼び手が渡し、トランザクション 2 の中で書く（保存のジョブは途中経過の `committed`、一括はアイテムの行）。
//! 後のジョブ（サムネイル・解析・プロキシ・GC）を積むのは呼び手。

use std::sync::Arc;

use kura_engine::Monitor;
use rusqlite::Connection;

use crate::Result;
use crate::import::MediaKind;
use crate::jobs::{Control, JobContext};
use crate::library::Library;

/// 保存 1 件の場（描画のプールの中から止める指示を読むので `Sync`）。
pub(crate) trait UnitCx: Sync {
    /// 開いているライブラリ。
    fn library(&self) -> &Library;
    /// 止める指示（一時停止・中止）。
    fn control(&self) -> Control;
    /// 1 件の中の進み（割合 0〜1 と一言。DB には書かない）。
    fn progress(&self, progress: f64, message: &str);
    /// ログの 1 行。
    fn log(&self, line: &str);
    /// 途中の印（OS のデコーダで読む前後の `decoding`）をコミットする。進みと一言は画面へ送るだけ。印は 1 件ごとの置き場に
    /// 書き、読み直す側（保存のジョブは段 0）がその 1 件で落ちたことを見分ける（並べて準備する 1 件ずつが同じ置き場に書くと、
    /// 互いの印を消す）。保存のジョブはジョブの途中経過に書く。
    fn mark(&self, result_json: &str, progress: f64, message: &str) -> Result<()>;
    /// 持ち主のジョブ：台帳の予告（`ledger_pending.job_id`）・下書きの `after_job` の持ち主。トランザクション 2 は、この 1 件が
    /// 書いた予告の行だけを消す（予告のあとでやめるときの片付け `undo_placement` は、持ち主の予告のうち台帳にない中身を
    /// まとめて片付ける）。1 本のジョブで何件もコミットしてよい（版の持ち主は [`UnitCx::version_job`]）。
    fn job(&self) -> i64;
    /// 版の `job_id` に書く持ち主。既定は [`UnitCx::job`]（保存のジョブの 1 ジョブ 1 版）。1 本のジョブで何件もコミットする
    /// 一括は None（版は一括の対象の行 `batch_items.version_id` で引く。ADR-192 (1)）。
    fn version_job(&self) -> Option<i64> {
        Some(self.job())
    }
    /// `edit_job_blobs` の行スコープ識別子（既定 `-1` は単発保存ジョブ、一括加工は `batch_items.ord >= 0`。M32a）。
    fn row_ord(&self) -> i64 {
        -1
    }
    /// staging に書いたファイルを、置く前に同期する（電源断で台帳に中身のないファイルが載らないように）。既定は `sync_all`
    /// （macOS では F_FULLFSYNC。保存のジョブ）。一括は fsync だけにし、まとまりのコミットの前に区切りの同期を 1 回取る
    /// （`Durability`。ADR-190 (2)・ADR-193）。
    fn sync_file(&self, file: &std::fs::File) -> std::io::Result<()> {
        file.sync_all()
    }
    /// 試験の強制終了を写す段（移し替えの 1 件が、置いたあとに後始末を通らずに誤りを返す。M16 段 5）。
    #[cfg(test)]
    fn fault(&self) -> Option<super::Fault> {
        None
    }
    /// staging の書きかけの名前に入れる印（`edit-<印>-out.<拡張子>.part`・`edit-<印>-anchor.<拡張子>.part`）。既定は持ち主の
    /// ジョブの ID。並べて準備する 1 件ずつは別の印にする（同じ書きかけに書くと、ハッシュを取ったあとで中身が入れ替わる）。
    fn tag(&self) -> String {
        self.job().to_string()
    }
}

/// 保存のジョブの文脈を 1 件の場にする（書きかけの印は既定のジョブの ID）。
pub(crate) struct JobUnit<'a>(pub(crate) &'a JobContext);

impl UnitCx for JobUnit<'_> {
    fn library(&self) -> &Library {
        self.0.library()
    }

    fn control(&self) -> Control {
        self.0.control()
    }

    fn progress(&self, progress: f64, message: &str) {
        self.0.progress(progress, message);
    }

    fn log(&self, line: &str) {
        self.0.log(line);
    }

    fn mark(&self, result_json: &str, progress: f64, message: &str) -> Result<()> {
        self.0.mark(result_json, progress, message)
    }

    fn job(&self) -> i64 {
        self.0.id()
    }
}

/// 止める指示（一時停止・中止）をエンジンの中止に写す。
pub(crate) struct UnitMonitor<'a>(pub(crate) &'a dyn UnitCx);

impl Monitor for UnitMonitor<'_> {
    fn canceled(&self) -> bool {
        self.0.control() != Control::Continue
    }
}

/// 結果の記録：トランザクション 2 の中で、書いた版の結果（`outcome`）を呼び手の行に書く（保存のジョブは途中経過の
/// `committed`）。誤りを返すと、トランザクション 2 ごと戻り、置いたファイルと予告も片付ける（版は残らない）。
pub(crate) type Record = Arc<dyn Fn(&Connection, &serde_json::Value) -> Result<()> + Send + Sync>;

/// 1 件のコミットの結果。
#[derive(Debug, Clone)]
pub(crate) struct Committed {
    /// 結果（保存のジョブの `result_json`。`outcome` は `saved`・`unchanged`・`existing`）。
    pub(crate) outcome: serde_json::Value,
    /// 一言（ログに書いたもの。保存のジョブの終わりの言葉）。
    pub(crate) message: String,
    /// 版を足したアイテムの種類（後のジョブを積む）。同じ中身のアイテムがあって版を足さなかったら None。
    pub(crate) saved: Option<MediaKind>,
}
