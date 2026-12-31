//! ライブラリの DB を新しいバージョンにするとき（docs/data-model.md §5）の、空き容量の確認と通知（M11 の決定 1）。
//!
//! - 適用する前に、DB の大きさから要る空きを見積もり（[`space_needed`]）、足りなければバックアップも取らずに拒否する
//!   （`UpgradeError::NoSpace`。ライブラリは変えない）。空きはアプリが渡す（[`UpgradeHooks::free_space`]。macOS は
//!   kura-mac の `volume_capacity`。渡さなければ確認しない）。
//! - 始まり・終わり・失敗を [`UpgradeHooks::notify`] で通知する（アプリはイベントにしてフロントへ送り、フロントは 300ms を
//!   超えたら「ライブラリを更新しています」を出す）。始まりを通知したら、終わりか失敗のどちらかを必ず 1 つ通知する。
//!   新しい DB（バージョン 0）と、適用するものがない DB では何も通知しない（新しいバージョンの DB で拒否するときも、始まりがないので通知しない。
//!   理由は開く処理の戻り値で返る）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::Connection;

use crate::{Result, UpgradeError};

/// 見積もりの余裕（小さな DB でも、SQLite の一時の領域とバックアップのストアの部分を見る）。
pub const SPACE_MARGIN: u64 = 64 << 20;

/// ボリュームの使える空き（バイト）を返す関数。分からなければ None（確認しない）。
pub type FreeSpaceFn = dyn Fn(&Path) -> Option<u64> + Send + Sync;

/// 通知を受ける関数。開く処理のスレッドで同期に呼ぶので、すぐ返すこと。
pub type UpgradeNotifyFn = dyn Fn(&UpgradeEvent) + Send + Sync;

/// DB を新しいバージョンにするときにアプリから渡すもの（どちらも省ける）。
#[derive(Clone, Default)]
pub struct UpgradeHooks {
    /// `path`（ライブラリのフォルダ）のあるボリュームの使える空き。
    pub free_space: Option<Arc<FreeSpaceFn>>,
    /// 始まり・終わり・失敗の通知。
    pub notify: Option<Arc<UpgradeNotifyFn>>,
}

impl UpgradeHooks {
    /// 通知する（受け手がなければ何もしない）。
    pub(crate) fn notify(&self, event: &UpgradeEvent) {
        if let Some(notify) = &self.notify {
            notify(event);
        }
    }

    /// 適用する前に空きを確認する。足りなければ `UpgradeError::NoSpace`。
    pub(crate) fn ensure_space(&self, root: &Path, db_bytes: u64) -> Result<()> {
        let Some(free_space) = &self.free_space else {
            return Ok(());
        };
        let needed = space_needed(db_bytes);
        match free_space(root) {
            Some(available) if available < needed => {
                tracing::warn!(
                    db_bytes,
                    needed,
                    available,
                    "空き容量が足りないので、ライブラリを新しいバージョンにしません"
                );
                Err(UpgradeError::NoSpace { needed, available }.into())
            }
            Some(_) => Ok(()),
            None => {
                tracing::warn!(path = %root.display(), "ボリュームの空きを読めないので、確認せずに適用します");
                Ok(())
            }
        }
    }
}

/// DB を新しいバージョンにする通知。`path` はライブラリのフォルダ、`from`・`to` はスキーマのバージョン（user_version）。
#[derive(Debug, Clone)]
pub enum UpgradeEvent {
    /// 適用し始めた（空きの確認とバックアップの前）。`db_bytes` は DB の大きさ（ページの数 × ページの大きさ）。
    Started {
        path: PathBuf,
        from: usize,
        to: usize,
        db_bytes: u64,
    },
    /// 適用し終えた（バックアップ・マイグレーション・WAL を空にするまで。`ms` は始まりからの時間）。
    Finished {
        path: PathBuf,
        from: usize,
        to: usize,
        ms: f64,
    },
    /// 適用できなかった（失敗した 1 つは戻り、それより前に適用したものは残る。今のバージョンは `error` が持つ。`ms` は始まりからの時間）。
    Failed {
        path: PathBuf,
        from: usize,
        to: usize,
        ms: f64,
        error: UpgradeError,
    },
}

/// 適用するのに要る空きの見積もり：適用する前のバックアップ（DB と同じ大きさ）＋作り直す表（DB の中と WAL に 1 つずつ。合わせて
/// 多くて DB の 2 倍）＋[`SPACE_MARGIN`]。10 万件の seed（DB 51.8MB）で測った最大の増え方は 119.6MB（DB の 2.31 倍：
/// バックアップ 51.8MB、DB の伸び 34.1MB、WAL の伸び 33.7MB）。
pub fn space_needed(db_bytes: u64) -> u64 {
    db_bytes.saturating_mul(3).saturating_add(SPACE_MARGIN)
}

/// DB の大きさ（ページの数 × ページの大きさ。WAL にあるページを含む。バックアップはこの大きさになる）。
pub(crate) fn db_bytes(conn: &Connection) -> Result<u64> {
    let pages: i64 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let size: i64 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
    Ok(u64::try_from(pages)
        .unwrap_or(0)
        .saturating_mul(u64::try_from(size).unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::library::{Library, backup};
    use crate::{CoreError, UpgradeError};

    /// 0006 の DB（すべての表に行がある）を持つライブラリのフォルダを作る。
    fn v6_library(root: &Path) {
        std::fs::create_dir_all(root).unwrap();
        let mut conn = Connection::open(root.join(crate::library::DB_FILE)).unwrap();
        crate::db::apply_pragmas(&conn).unwrap();
        crate::db::migrate_until(&mut conn, 6).unwrap();
        crate::db::testing::fill_v6(&conn);
    }

    fn version_of(root: &Path) -> usize {
        crate::db::applied(&Connection::open(root.join(crate::library::DB_FILE)).unwrap()).unwrap()
    }

    /// 通知を保持する。
    fn recording(free: Option<u64>) -> (UpgradeHooks, Arc<Mutex<Vec<UpgradeEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let hooks = UpgradeHooks {
            free_space: free.map(|free| Arc::new(move |_: &Path| Some(free)) as Arc<FreeSpaceFn>),
            notify: Some(Arc::new(move |e: &UpgradeEvent| {
                seen.lock().unwrap().push(e.clone());
            })),
        };
        (hooks, events)
    }

    /// 既存のライブラリを新しいバージョンにするときは、始まりと終わりを 1 つずつ通知する。新しいライブラリ・適用済みのライブラリでは
    /// 何も通知しない。
    #[test]
    fn upgrading_tells_started_then_finished() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("L.kuralib");
        v6_library(&root);
        let (hooks, events) = recording(Some(u64::MAX));
        let lib = Library::open_with(&root, &hooks).unwrap();
        let to = crate::db::MIGRATIONS.len();
        {
            let events = events.lock().unwrap();
            match events.as_slice() {
                [
                    UpgradeEvent::Started {
                        path,
                        from: 6,
                        to: t1,
                        db_bytes,
                    },
                    UpgradeEvent::Finished {
                        path: p2,
                        from: 6,
                        to: t2,
                        ms,
                    },
                ] => {
                    assert_eq!((path, p2), (&root, &root));
                    assert_eq!((*t1, *t2), (to, to));
                    assert!(*db_bytes > 0);
                    assert!(*ms > 0.0);
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(lib.migration().upgraded());
        assert!(lib.migration().total_ms() > 0.0);
        drop(lib);

        events.lock().unwrap().clear();
        let lib = Library::open_with(&root, &hooks).unwrap();
        assert!(!lib.migration().upgraded());
        drop(lib);
        drop(Library::create(&dir.path().join("New")).unwrap());
        assert!(events.lock().unwrap().is_empty());
    }

    /// 空きが見積もりに足りなければ、バックアップも取らずに拒否し（バージョンはそのまま）、失敗を通知する。空きができれば開ける。
    #[test]
    fn short_space_refuses_before_the_backup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("L.kuralib");
        v6_library(&root);
        let (hooks, events) = recording(Some(1 << 20));
        let err = Library::open_with(&root, &hooks).err().unwrap();
        match &err {
            CoreError::Upgrade(e @ UpgradeError::NoSpace { needed, available }) => {
                assert_eq!(e.kind(), "noSpace");
                assert_eq!(*available, 1 << 20);
                assert!(*needed > SPACE_MARGIN);
            }
            other => panic!("{other}"),
        }
        assert_eq!(version_of(&root), 6);
        assert!(
            backup::list(&crate::library::Layout::new(&root))
                .unwrap()
                .is_empty()
        );
        {
            let events = events.lock().unwrap();
            assert!(
                matches!(
                    events.as_slice(),
                    [
                        UpgradeEvent::Started { from: 6, .. },
                        UpgradeEvent::Failed {
                            from: 6,
                            error: UpgradeError::NoSpace { .. },
                            ..
                        }
                    ]
                ),
                "{events:?}"
            );
        }

        let (hooks, _) = recording(Some(u64::MAX));
        let lib = Library::open_with(&root, &hooks).unwrap();
        assert_eq!(lib.migration().from, 6);
        assert_eq!(backup::list(lib.layout()).unwrap().len(), 1);
    }

    /// 後ろのマイグレーションで失敗したら、それより前に適用したものは残ってバージョンは途中まで上がる。言葉はそれを言い（前のバージョンの
    /// Kura では開けない・適用する前のバックアップがある）、「前のバージョンのまま」と言わない。SQL の本文は入れない（D2）。原因を
    /// 取り除けば、続きを適用して開ける。
    #[test]
    fn a_late_failure_says_the_library_is_now_at_a_middle_version() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("L.kuralib");
        v6_library(&root);
        // 0009 の CREATE TABLE media_facts を失敗させる（実際にはディスクの空きや I/O のエラー）
        Connection::open(root.join(crate::library::DB_FILE))
            .unwrap()
            .execute_batch("CREATE TABLE media_facts (x);")
            .unwrap();
        let (hooks, events) = recording(None);
        let err = Library::open_with(&root, &hooks).err().unwrap();
        assert_eq!(version_of(&root), 8, "0007・0008 は残る");
        let text = err.to_string();
        assert!(!text.contains("前のバージョンのまま"), "{text}");
        assert!(text.contains("スキーマ 8"), "{text}");
        assert!(text.contains("前のバージョンの Kura"), "{text}");
        assert!(text.contains("バックアップ"), "{text}");
        assert!(text.contains("0009_analysis"), "{text}");
        assert!(text.contains("media_facts already exists"), "{text}");
        assert!(
            !text.contains("CREATE TABLE"),
            "SQL の本文を入れない：{text}"
        );
        assert!(text.chars().count() < 400, "{text}");
        {
            let events = events.lock().unwrap();
            match events.as_slice() {
                [
                    UpgradeEvent::Started { from: 6, .. },
                    UpgradeEvent::Failed { from: 6, error, .. },
                ] => assert_eq!(error.to_string(), text),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(
            backup::list(&crate::library::Layout::new(&root))
                .unwrap()
                .len(),
            1
        );
        // 原因を取り除けば、続き（0009）を適用して開ける
        Connection::open(root.join(crate::library::DB_FILE))
            .unwrap()
            .execute_batch("DROP TABLE media_facts;")
            .unwrap();
        let lib = Library::open(&root).unwrap();
        assert_eq!(
            (lib.migration().from, lib.migration().to),
            (8, crate::db::MIGRATIONS.len())
        );
    }

    /// 適用する途中の失敗も通知する（理由はそのまま）。
    #[test]
    fn a_failed_migration_tells_failed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("L.kuralib");
        v6_library(&root);
        Connection::open(root.join(crate::library::DB_FILE))
            .unwrap()
            .execute_batch("CREATE TABLE blobs (x);")
            .unwrap();
        let (hooks, events) = recording(None);
        assert!(Library::open_with(&root, &hooks).is_err());
        let events = events.lock().unwrap();
        assert!(
            matches!(
                events.as_slice(),
                [
                    UpgradeEvent::Started { .. },
                    UpgradeEvent::Failed {
                        error: UpgradeError::Apply { .. },
                        ..
                    }
                ]
            ),
            "{events:?}"
        );
        assert_eq!(version_of(&root), 6);
    }

    /// 別のプロセス（Kura を 2 つ動かした・開発版と本番版）が同じ前のバージョンのライブラリを同時に開いても、どちらも開け、バージョンは
    /// 最新のまま（下がらない）で、次もふつうに開ける（D1。ここではスレッドごとの接続で 2 つのプロセスの代わりにする。
    /// アプリの中のキー `AppState::opening` は通らない）。2 つ目を 0〜4 ms 遅らせ、先に開いた側が適用している途中にバージョンを読ませる。
    /// ふだんはライブラリのロック（`library.lock`）が 2 つ目を拒否するので、ここでは flock が使えないファイルシステムと同じく
    /// ロックなしで開く（`LibraryLock::unlocked`。そのときはマイグレーションの読み直しだけが守る）。
    #[test]
    fn two_processes_opening_the_same_library_at_once_both_open_and_keep_the_version() {
        let latest = crate::db::MIGRATIONS.len();
        for round in 0..40u64 {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("L.kuralib");
            v6_library(&root);
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let handles: Vec<_> = (0..2)
                .map(|i| {
                    let (root, barrier) = (root.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        barrier.wait();
                        if i == 1 {
                            std::thread::sleep(std::time::Duration::from_millis(round % 5));
                        }
                        crate::library::LibraryLock::unlocked(&root)
                            .and_then(|lock| Library::open_locked(lock, &UpgradeHooks::default()))
                            .map(|lib| lib.migration().to)
                            .map_err(|e| e.to_string().chars().take(200).collect::<String>())
                    })
                })
                .collect();
            for handle in handles {
                assert_eq!(handle.join().unwrap(), Ok(latest), "round {round}");
            }
            assert_eq!(
                version_of(&root),
                latest,
                "round {round}：バージョンが下がった"
            );
            let lib = Library::open(&root).unwrap();
            assert!(lib.migration().applied.is_empty(), "round {round}");
            let tags: i64 = lib
                .db()
                .read(|c| Ok(c.query_row("SELECT count(*) FROM item_tags", [], |r| r.get(0))?))
                .unwrap();
            assert_eq!(tags, 3, "round {round}");
            // 適用する前の内容（バージョン 6）のバックアップが残る。遅れた側が先の側の適用している途中のバージョンを読んだときは、秒がずれれば
            // そのバージョンのバックアップも残る（同じ秒ならバージョン 6 のものを置き換えない）
            let versions: Vec<usize> = backup::list(lib.layout())
                .unwrap()
                .iter()
                .map(|b| crate::db::applied(&Connection::open(&b.path).unwrap()).unwrap())
                .collect();
            assert!(versions.contains(&6), "round {round}: {versions:?}");
            assert!(
                versions.iter().all(|v| *v < latest),
                "round {round}: {versions:?}"
            );
        }
    }

    /// ほかのアプリがライブラリのロックを持っていれば、前のバージョンのライブラリでも `LibraryInUse` で拒否し、何もしない：通知しない・
    /// フォルダを作り直さない・空きを確認しない・バックアップを取らない・適用しない。放せば、ふつうに新しいバージョンにして開ける。
    #[test]
    fn a_library_held_by_another_app_is_refused_before_anything_happens() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("L.kuralib");
        v6_library(&root);
        assert!(!root.join("thumbs").exists());
        let other = crate::library::LibraryLock::acquire(&root).unwrap();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (mut hooks, events) = recording(Some(u64::MAX));
        let seen = asked.clone();
        hooks.free_space = Some(Arc::new(move |_| {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(u64::MAX)
        }));
        let err = Library::open_with(&root, &hooks).err().unwrap();
        assert!(matches!(err, CoreError::LibraryInUse), "{err}");
        assert!(events.lock().unwrap().is_empty());
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(!root.join("thumbs").exists(), "フォルダを作り直さない");
        assert!(
            backup::list(&crate::library::Layout::new(&root))
                .unwrap()
                .is_empty()
        );
        assert_eq!(version_of(&root), 6);

        drop(other);
        let lib = Library::open_with(&root, &hooks).unwrap();
        assert_eq!(lib.migration().from, 6);
        assert!(root.join("thumbs").is_dir());
        assert_eq!(backup::list(lib.layout()).unwrap().len(), 1);
        assert_eq!(events.lock().unwrap().len(), 2);
        // 開いている間は、同じプロセスで開き直そうとしても拒否する
        assert!(matches!(
            Library::open(&root).err(),
            Some(CoreError::LibraryInUse)
        ));
    }

    /// 新しいバージョンの Kura の DB は、適用し始めないので通知せず、理由を戻り値で返す。
    #[test]
    fn a_newer_schema_is_refused_without_starting() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("L.kuralib");
        drop(Library::create(&root).unwrap());
        Connection::open(root.join(crate::library::DB_FILE))
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        let (hooks, events) = recording(Some(0));
        let err = Library::open_with(&root, &hooks).err().unwrap();
        assert!(
            matches!(
                err,
                CoreError::Upgrade(UpgradeError::Newer { found: 99, .. })
            ),
            "{err}"
        );
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn space_needed_covers_the_backup_and_the_rebuild() {
        assert_eq!(space_needed(0), SPACE_MARGIN);
        // 10 万件の seed で測った増え方（119.6MB）を覆う
        let seed = 51_834_880;
        assert!(space_needed(seed) > 119_631_728 + (8 << 20));
        assert_eq!(space_needed(u64::MAX), u64::MAX);
    }

    #[test]
    fn db_bytes_counts_pages() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (zeroblob(100000));")
            .unwrap();
        let size: i64 = conn
            .pragma_query_value(None, "page_size", |r| r.get(0))
            .unwrap();
        let bytes = db_bytes(&conn).unwrap();
        assert!(bytes >= 100_000, "{bytes}");
        assert_eq!(bytes % u64::try_from(size).unwrap(), 0);
    }

    #[test]
    fn ensure_space_refuses_only_when_the_volume_says_it_is_short() {
        let root = Path::new("/lib");
        let with = |free: Option<u64>| UpgradeHooks {
            free_space: Some(Arc::new(move |_| free)),
            notify: None,
        };
        assert!(UpgradeHooks::default().ensure_space(root, 1 << 40).is_ok());
        assert!(with(None).ensure_space(root, 1 << 40).is_ok());
        let needed = space_needed(1 << 20);
        assert!(with(Some(needed)).ensure_space(root, 1 << 20).is_ok());
        let err = with(Some(needed - 1))
            .ensure_space(root, 1 << 20)
            .unwrap_err();
        match err {
            CoreError::Upgrade(e) => {
                assert_eq!(e.kind(), "noSpace");
                assert!(e.to_string().contains("空き容量"), "{e}");
            }
            other => panic!("{other:?}"),
        }
    }
}
