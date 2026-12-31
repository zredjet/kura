//! スキーマのマイグレーション。`PRAGMA user_version` に適用済みの数を記録する（docs/data-model.md §5）。
//!
//! - `Plain`：1 つのトランザクションで適用する。
//! - `Rebuild`：ほかの表から外部キーで参照される表を作り直す。トランザクションの外で `foreign_keys` を切り、
//!   1 つのトランザクションで適用し、`PRAGMA foreign_key_check` に新しい違反がないことを確認してからコミットし、
//!   成功しても失敗しても `foreign_keys` を必ず戻す。違反があったときだけ、いったん戻して「適用する前からあった違反」を数え、
//!   新しい違反がなければ再適用する（前からの違反は許して警告を出す）。
//!
//! どちらも `BEGIN IMMEDIATE` で始め、トランザクションの中でバージョンを読み直す（別のプロセスが同じライブラリを同時に開くと、
//! バージョンを読んでから適用するまでの間に先に適用していることがある）。すでに適用されていればスキップし、1 つ前のバージョンでなければ拒否する
//! （再適用してバージョンを下げない）。

use std::time::Instant;

use rusqlite::{Connection, TransactionBehavior};

use crate::{CoreError, Result};

/// マイグレーションの適用方法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 1 つのトランザクションで適用する。
    Plain,
    /// 参照される表の作り直し（外部キーを切って適用し、違反を確認する）。
    Rebuild,
}

/// マイグレーション 1 つ。
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub name: &'static str,
    pub sql: &'static str,
    pub kind: Kind,
}

const fn plain(name: &'static str, sql: &'static str) -> Migration {
    Migration {
        name,
        sql,
        kind: Kind::Plain,
    }
}

const fn rebuild(name: &'static str, sql: &'static str) -> Migration {
    Migration {
        name,
        sql,
        kind: Kind::Rebuild,
    }
}

/// マイグレーションの一覧（連番順）。適用済みのファイルは編集しない。
pub const MIGRATIONS: &[Migration] = &[
    plain("0001_init", include_str!("../../migrations/0001_init.sql")),
    plain(
        "0002_thumb_pending_index",
        include_str!("../../migrations/0002_thumb_pending_index.sql"),
    ),
    plain(
        "0003_proxy_todo_index",
        include_str!("../../migrations/0003_proxy_todo_index.sql"),
    ),
    plain(
        "0004_playlist_generation",
        include_str!("../../migrations/0004_playlist_generation.sql"),
    ),
    plain(
        "0005_export_job",
        include_str!("../../migrations/0005_export_job.sql"),
    ),
    plain(
        "0006_unit_order_reverse",
        include_str!("../../migrations/0006_unit_order_reverse.sql"),
    ),
    rebuild(
        "0007_blobs_and_kinds",
        include_str!("../../migrations/0007_blobs_and_kinds.sql"),
    ),
    plain(
        "0008_jobs_named_checks",
        include_str!("../../migrations/0008_jobs_named_checks.sql"),
    ),
    plain(
        "0009_analysis",
        include_str!("../../migrations/0009_analysis.sql"),
    ),
    plain(
        "0010_items_blob_id",
        include_str!("../../migrations/0010_items_blob_id.sql"),
    ),
    plain(
        "0011_edit_versions",
        include_str!("../../migrations/0011_edit_versions.sql"),
    ),
    plain(
        "0012_batch",
        include_str!("../../migrations/0012_batch.sql"),
    ),
    plain(
        "0013_item_sources",
        include_str!("../../migrations/0013_item_sources.sql"),
    ),
    plain(
        "0014_credits",
        include_str!("../../migrations/0014_credits.sql"),
    ),
    plain(
        "0015_projects",
        include_str!("../../migrations/0015_projects.sql"),
    ),
    plain(
        "0016_export_files",
        include_str!("../../migrations/0016_export_files.sql"),
    ),
    plain(
        "0017_retire_job",
        include_str!("../../migrations/0017_retire_job.sql"),
    ),
    plain(
        "0018_fixed_inputs",
        include_str!("../../migrations/0018_fixed_inputs.sql"),
    ),
    plain(
        "0019_ml_assets",
        include_str!("../../migrations/0019_ml_assets.sql"),
    ),
    plain(
        "0020_project_sync_links",
        include_str!("../../migrations/0020_project_sync_links.sql"),
    ),
    plain(
        "0021_perceptual_hashes",
        include_str!("../../migrations/0021_perceptual_hashes.sql"),
    ),
    plain(
        "0022_project_sync_intents",
        include_str!("../../migrations/0022_project_sync_intents.sql"),
    ),
    plain(
        "0023_recipe_ml_inputs",
        include_str!("../../migrations/0023_recipe_ml_inputs.sql"),
    ),
];

/// 適用したマイグレーション 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct AppliedMigration {
    pub name: &'static str,
    /// かかった時間（ミリ秒）。
    pub ms: f64,
}

/// マイグレーションを適用した結果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MigrationReport {
    /// 適用する前のバージョン（user_version）。
    pub from: usize,
    /// 適用したあとのバージョン。
    pub to: usize,
    /// 適用したもの（順に）。
    pub applied: Vec<AppliedMigration>,
    /// Rebuild で許した、適用する前からあった外部キーの違反の数。
    pub tolerated_violations: usize,
    /// 適用する前のフック（バックアップ）にかかった時間（ミリ秒。`Db::open_with` だけが入れる）。
    pub before_ms: f64,
    /// 適用したあとに WAL を空にする（`wal_checkpoint(TRUNCATE)`）のにかかった時間（ミリ秒。`Db::open_with` だけが入れる）。
    pub checkpoint_ms: f64,
}

impl MigrationReport {
    /// 既存の DB（バージョン 1 以上）を新しいバージョンにした（更新後の初回。NFR-01 の外として記録する）。
    pub fn upgraded(&self) -> bool {
        self.from > 0 && !self.applied.is_empty()
    }

    /// バックアップ・各マイグレーション・WAL を空にするまでの時間の合計（ミリ秒）。
    pub fn total_ms(&self) -> f64 {
        self.before_ms + self.applied.iter().map(|a| a.ms).sum::<f64>() + self.checkpoint_ms
    }
}

/// 適用済みの数（user_version）。
pub fn applied(conn: &Connection) -> Result<usize> {
    let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    Ok(usize::try_from(v).unwrap_or(0))
}

/// 未適用のマイグレーションがあるか。DB の方が新しければ Conflict。
pub fn pending(conn: &Connection) -> Result<bool> {
    let current = applied(conn)?;
    newer_check(current, MIGRATIONS.len())?;
    Ok(current < MIGRATIONS.len())
}

fn newer_check(current: usize, latest: usize) -> Result<()> {
    if current > latest {
        return Err(CoreError::Conflict(format!(
            "このライブラリは新しいバージョンの Kura で作られています（スキーマ {current}、対応 {latest}）"
        )));
    }
    Ok(())
}

/// 未適用のマイグレーションを順に適用する。DB の方が新しければエラー。
pub fn migrate(conn: &mut Connection) -> Result<MigrationReport> {
    migrate_until(conn, MIGRATIONS.len())
}

/// `count` 番目までのマイグレーションを適用する（テストと kura-devtools の bench で前のバージョンのスキーマを作るのにも使う）。
#[doc(hidden)]
pub fn migrate_until(conn: &mut Connection, count: usize) -> Result<MigrationReport> {
    run(conn, MIGRATIONS, count).map_err(|failure| failure.error)
}

/// 適用する途中の失敗（[`run`]）。
#[derive(Debug)]
pub(super) struct RunFailure {
    /// 失敗したマイグレーションの番号（バージョンを読む前の失敗は None）。
    pub index: Option<usize>,
    pub error: CoreError,
    /// 失敗したときのバージョン（失敗した 1 つは戻り、それより前に適用したものは残る）。
    pub reached: usize,
}

/// `list` の `count` 番目までを適用する。失敗したら、失敗したマイグレーションの番号・エラー・そのときのバージョンを返す。
pub(super) fn run(
    conn: &mut Connection,
    list: &[Migration],
    count: usize,
) -> std::result::Result<MigrationReport, RunFailure> {
    let early = |error| RunFailure {
        index: None,
        error,
        reached: 0,
    };
    let current = applied(conn).map_err(early)?;
    newer_check(current, list.len()).map_err(early)?;
    let mut report = MigrationReport {
        from: current,
        to: current,
        ..MigrationReport::default()
    };
    for (index, m) in list.iter().enumerate().take(count) {
        let version = index + 1;
        if version <= current {
            continue;
        }
        let started = Instant::now();
        let result = match m.kind {
            Kind::Plain => apply_plain(conn, m, version),
            Kind::Rebuild => apply_rebuild(conn, m, version),
        };
        let outcome = result.map_err(|error| RunFailure {
            index: Some(index),
            error,
            reached: report.to,
        })?;
        match outcome {
            Outcome::Applied { tolerated } => {
                report.tolerated_violations += tolerated;
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                tracing::info!(migration = m.name, ms, "マイグレーションを適用しました");
                report.applied.push(AppliedMigration { name: m.name, ms });
            }
            Outcome::AlreadyApplied => {
                tracing::info!(
                    migration = m.name,
                    "ほかの接続（同じライブラリを開いた別のプロセス）が適用し終えていたのでスキップしました"
                );
            }
        }
        report.to = version;
    }
    Ok(report)
}

/// 1 つのマイグレーションを適用しようとした結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// 適用した（`tolerated` は Rebuild で許した、適用する前からあった外部キーの違反の数）。
    Applied { tolerated: usize },
    /// ほかの接続が先に適用していた（何もしていない）。
    AlreadyApplied,
}

fn user_version(version: usize) -> i64 {
    i64::try_from(version).unwrap_or(i64::MAX)
}

/// 適用するトランザクションの中でバージョンを読み直し、`version` を適用するか決める。すでに適用されていれば false、1 つ前のバージョンでなければ
/// Conflict（別のプロセスが同時に開いても、バージョンを読んでから適用するまでの間に適用したものを再適用してバージョンを下げない）。
fn due(tx: &Connection, m: &Migration, version: usize) -> Result<bool> {
    let now = applied(tx)?;
    if now >= version {
        return Ok(false);
    }
    if now + 1 != version {
        return Err(CoreError::Conflict(format!(
            "{}：今のバージョンが {now} なので適用できません（バージョン {} のあとに適用するもの）",
            m.name,
            version.saturating_sub(1)
        )));
    }
    Ok(true)
}

fn apply_plain(conn: &mut Connection, m: &Migration, version: usize) -> Result<Outcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !due(&tx, m, version)? {
        return Ok(Outcome::AlreadyApplied);
    }
    tx.execute_batch(m.sql)?;
    tx.pragma_update(None, "user_version", user_version(version))?;
    tx.commit()?;
    Ok(Outcome::Applied { tolerated: 0 })
}

/// `PRAGMA foreign_key_check` の行（表, rowid, 親の表, 外部キーの番号）。
pub type Violation = (String, Option<i64>, String, i64);

/// 外部キーの違反の一覧（並べたもの）。
pub fn violations(conn: &Connection) -> Result<Vec<Violation>> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    let mut v: Vec<Violation> = rows.collect::<std::result::Result<_, _>>()?;
    v.sort();
    Ok(v)
}

/// 参照される表を作り直す（モジュールの冒頭）。適用したら、許した前からの違反の数を返す。
pub(crate) fn apply_rebuild(
    conn: &mut Connection,
    m: &Migration,
    version: usize,
) -> Result<Outcome> {
    if !conn.is_autocommit() {
        return Err(CoreError::Invalid(format!(
            "{}：トランザクションの中では作り直せません",
            m.name
        )));
    }
    // 古い名前を参照し続ける古い ALTER の振る舞いでは、子の REFERENCES が書き換わってしまう
    let legacy: bool = conn.pragma_query_value(None, "legacy_alter_table", |r| r.get(0))?;
    if legacy {
        return Err(CoreError::Invalid(format!(
            "{}：legacy_alter_table が有効なので作り直せません",
            m.name
        )));
    }
    let was_on: bool = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
    conn.pragma_update(None, "foreign_keys", false)?;
    let result = rebuild_without_foreign_keys(conn, m, version);
    // 成功しても失敗しても戻す（失敗したトランザクションはロールバック済み）
    let restored = conn.pragma_update(None, "foreign_keys", was_on);
    let outcome = result?;
    restored?;
    Ok(outcome)
}

fn rebuild_without_foreign_keys(
    conn: &mut Connection,
    m: &Migration,
    version: usize,
) -> Result<Outcome> {
    let off: bool = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
    if off {
        return Err(CoreError::Invalid(format!(
            "{}：外部キーを切れませんでした",
            m.name
        )));
    }
    let after = {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !due(&tx, m, version)? {
            return Ok(Outcome::AlreadyApplied);
        }
        tx.execute_batch(m.sql)?;
        let after = violations(&tx)?;
        if after.is_empty() {
            tx.pragma_update(None, "user_version", user_version(version))?;
            tx.commit()?;
            return Ok(Outcome::Applied { tolerated: 0 });
        }
        // 違反があるときだけ：いったん戻して、適用する前からあったものかを数える
        tx.rollback()?;
        after
    };
    let new = new_violations(&violations(conn)?, &after);
    if let Some(first) = new.first() {
        return Err(CoreError::Conflict(format!(
            "{}：外部キーの食い違いが {} 件できるので適用しません（例：{} の行 {:?} が {} を参照）",
            m.name,
            new.len(),
            first.0,
            first.1,
            first.2
        )));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 戻している間に、ほかの接続が適用したかもしれない
    if !due(&tx, m, version)? {
        return Ok(Outcome::AlreadyApplied);
    }
    tx.execute_batch(m.sql)?;
    tx.pragma_update(None, "user_version", user_version(version))?;
    tx.commit()?;
    tracing::warn!(
        migration = m.name,
        violations = after.len(),
        "適用する前からあった外部キーの食い違いを残したまま適用しました"
    );
    Ok(Outcome::Applied {
        tolerated: after.len(),
    })
}

/// `after` のうち `before` になかったもの（同じ行が複数あれば数で比べる。どちらも並べたもの）。
fn new_violations<'a>(before: &[Violation], after: &'a [Violation]) -> Vec<&'a Violation> {
    let mut rest = before.iter().peekable();
    let mut new = Vec::new();
    for v in after {
        while rest.next_if(|b| *b < v).is_some() {}
        if rest.next_if(|b| *b == v).is_none() {
            new.push(v);
        }
    }
    new
}

#[cfg(test)]
#[path = "migrate_tests.rs"]
mod tests;
