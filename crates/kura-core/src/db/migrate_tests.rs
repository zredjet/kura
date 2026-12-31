use super::*;

fn table_names(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    stmt.query_map([], |row| row.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap()
}

#[test]
fn applies_all_migrations_to_empty_db() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn).unwrap();

    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, MIGRATIONS.len() as i64);

    let tables = table_names(&conn);
    for expected in [
        "items",
        "folders",
        "item_folders",
        "tags",
        "tag_aliases",
        "tag_parents",
        "item_tags",
        "units",
        "unit_items",
        "unit_folders",
        "unit_tags",
        "smart_folders",
        "playlists",
        "playlist_entries",
        "playlist_state",
        "play_events",
        "jobs",
        "remote_sources",
        "capture_rules",
        "settings",
        "items_fts",
    ] {
        assert!(tables.iter().any(|t| t == expected), "{expected} がない");
    }
}

#[test]
fn thumb_pending_index_keeps_existing_items() {
    // 0001 だけの DB にアイテムを入れてから 0002 を適用する
    let mut conn = Connection::open_in_memory().unwrap();
    migrate_until(&mut conn, 1).unwrap();
    conn.execute(
        "INSERT INTO items (id, hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
         VALUES (1, x'01', 'jpg', 'image', 1, 'a', 'a.jpg', 10, 10)",
        [],
    )
    .unwrap();
    migrate(&mut conn).unwrap();

    let (count, state): (i64, String) = conn
        .query_row("SELECT COUNT(*), max(thumb_state) FROM items", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((count, state.as_str()), (1, "pending"));
    let plan = crate::db::query_plan(
        &conn,
        "SELECT id FROM items WHERE thumb_state = 'pending'
         ORDER BY imported_at DESC, id DESC LIMIT 64",
    );
    assert!(plan.contains("idx_items_thumb_pending"), "{plan}");
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
}

#[test]
fn proxy_todo_index_settles_images_and_keeps_items() {
    // 0002 までの DB に画像・動画を入れてから 0003 を適用する
    let mut conn = Connection::open_in_memory().unwrap();
    migrate_until(&mut conn, 2).unwrap();
    conn.execute_batch(
        "INSERT INTO items (id, hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
         VALUES (1, x'01', 'jpg', 'image', 1, 'a', 'a.jpg', 10, 10),
                (2, x'02', 'mkv', 'video', 1, 'b', 'b.mkv', 20, 20),
                (3, x'03', 'ogg', 'audio', 1, 'c', 'c.ogg', 30, 30);",
    )
    .unwrap();
    migrate(&mut conn).unwrap();

    let states: Vec<(i64, String)> = conn
        .prepare("SELECT id, proxy_state FROM items ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(
        states,
        vec![
            (1, "not_needed".to_string()),
            (2, "unknown".to_string()),
            (3, "unknown".to_string())
        ]
    );
    for (state, index) in [
        ("unknown", "idx_items_proxy_unknown"),
        ("pending", "idx_items_proxy_pending"),
    ] {
        let plan = crate::db::query_plan(
            &conn,
            &format!(
                "SELECT id FROM items WHERE proxy_state = '{state}' AND +kind IN ('video', 'audio')
                 ORDER BY imported_at DESC, id DESC LIMIT 16"
            ),
        );
        assert!(plan.contains(index), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }
}

#[test]
fn playlist_generation_columns_keep_existing_playlists() {
    // 0003 までの DB にプレイリストと再開の状態を入れてから 0004 を適用する
    let mut conn = Connection::open_in_memory().unwrap();
    migrate_until(&mut conn, 3).unwrap();
    conn.execute_batch(
        "INSERT INTO playlists (id, name, kind, rule_json, pos, created_at, updated_at)
         VALUES (1, '夜の作業', 'manual', NULL, 1, 10, 10);
         INSERT INTO playlist_state (playlist_id, seed, slot_index, position_ms, updated_at)
         VALUES (1, 7, 3, 1500, 20);",
    )
    .unwrap();
    migrate(&mut conn).unwrap();

    let row: (String, Option<i64>, String, i64) = conn
        .query_row(
            "SELECT name, generated_at, sort_key, sort_desc FROM playlists WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(row, ("夜の作業".into(), None, "imported".into(), 1));
    let state: (i64, i64, Option<i64>) = conn
        .query_row(
            "SELECT seed, slot_index, item_id FROM playlist_state WHERE playlist_id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, (7, 3, None));
    // 並び順は決まった値だけ
    assert!(
        conn.execute("UPDATE playlists SET sort_key = 'color' WHERE id = 1", [])
            .is_err()
    );
}

#[test]
fn running_twice_is_a_no_op() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn).unwrap();
    migrate(&mut conn).unwrap();
}

#[test]
fn refuses_newer_schema() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    assert!(matches!(migrate(&mut conn), Err(CoreError::Conflict(_))));
}

#[test]
fn fts_follows_item_changes() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn).unwrap();
    conn.execute(
        "INSERT INTO items (id, hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
         VALUES (1, x'00', 'jpg', 'image', 1, '夕方の海', '夕方の海.jpg', 0, 0)",
        [],
    )
    .unwrap();
    let hits = |q: &str| -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM items_fts WHERE items_fts MATCH ?1",
            [q],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(hits("夕方の"), 1);

    conn.execute("UPDATE items SET title = '港の朝' WHERE id = 1", [])
        .unwrap();
    assert_eq!(hits("港の朝"), 1);
    assert_eq!(hits("title:夕方の"), 0);

    conn.execute("DELETE FROM items WHERE id = 1", []).unwrap();
    assert_eq!(hits("港の朝"), 0);
}

#[test]
fn unit_order_reverse_defaults_to_off_for_existing_units() {
    // 0005 までの DB にユニットを入れてから 0006 を適用する
    let mut conn = Connection::open_in_memory().unwrap();
    migrate_until(&mut conn, 5).unwrap();
    conn.execute_batch(
        "INSERT INTO units (id, kind, name, order_mode, inner_shuffle, rating, note, created_at, updated_at)
         VALUES (3, 'set', '鎌倉', 'name', 1, 4, 'メモ', 10, 20);",
    )
    .unwrap();
    migrate(&mut conn).unwrap();

    let row: (String, String, i64, i64, Option<String>, i64) = conn
        .query_row(
            "SELECT name, order_mode, inner_shuffle, rating, note, order_reverse FROM units WHERE id = 3",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        ("鎌倉".into(), "name".into(), 1, 4, Some("メモ".into()), 0)
    );
    conn.execute("UPDATE units SET order_reverse = 1 WHERE id = 3", [])
        .unwrap();
    assert!(
        conn.execute("UPDATE units SET order_reverse = 2 WHERE id = 3", [])
            .is_err()
    );
}

#[test]
fn export_job_kind_keeps_existing_jobs() {
    // 0004 までの DB にジョブを入れてから 0005 を適用する
    let mut conn = Connection::open_in_memory().unwrap();
    migrate_until(&mut conn, 4).unwrap();
    conn.execute_batch(
        "INSERT INTO jobs (id, kind, state, priority, input_json, progress, message, result_json, created_at, started_at)
         VALUES (7, 'download', 'paused', 2, '{\"url\":\"https://example.com\"}', 0.5, '途中', '{}', 100, 110),
                (8, 'import', 'done', 0, '{}', 1.0, NULL, NULL, 200, 210);",
    )
    .unwrap();
    // 前のバージョンでは書き出しのジョブは入らない
    assert!(
        conn.execute(
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('export', 'queued', '{}', 1)",
            [],
        )
        .is_err()
    );
    migrate(&mut conn).unwrap();

    type JobRow = (
        i64,
        String,
        String,
        i64,
        String,
        Option<f64>,
        Option<String>,
    );
    let rows: Vec<JobRow> = conn
        .prepare(
            "SELECT id, kind, state, priority, input_json, progress, message FROM jobs ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0],
        (
            7,
            "download".into(),
            "paused".into(),
            2,
            "{\"url\":\"https://example.com\"}".into(),
            Some(0.5),
            Some("途中".into())
        )
    );
    conn.execute(
        "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('export', 'queued', '{}', 300)",
        [],
    )
    .unwrap();
    assert!(
        conn.execute(
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('other', 'queued', '{}', 1)",
            [],
        )
        .is_err()
    );
    let plan = crate::db::query_plan(
        &conn,
        "SELECT id FROM jobs WHERE state = 'queued' ORDER BY priority DESC, created_at LIMIT 1",
    );
    assert!(plan.contains("idx_jobs_queue"), "{plan}");
}

// ===== runner：Rebuild（docs/data-model.md §5）=====

use crate::db::testing::{columns, fill_v6, h, one, snapshot, snapshot_cols, tables};

/// テスト専用の Rebuild：0006 の items を、列を 1 つ足して作り直す（索引 9 つと FTS のトリガ 3 つも作り直す）。
const TEST_REBUILD_ITEMS: &str = "
CREATE TABLE items_new (
  id              INTEGER PRIMARY KEY,
  hash            BLOB    NOT NULL UNIQUE,
  ext             TEXT    NOT NULL,
  kind            TEXT    NOT NULL CHECK (kind IN ('image','video','audio')),
  mime            TEXT,
  size_bytes      INTEGER NOT NULL,
  width           INTEGER,
  height          INTEGER,
  duration_ms     INTEGER,
  codec_info      TEXT,
  title           TEXT    NOT NULL,
  original_name   TEXT    NOT NULL,
  original_path   TEXT,
  source_url      TEXT,
  source_site     TEXT,
  rating          INTEGER NOT NULL DEFAULT 0 CHECK (rating BETWEEN 0 AND 5),
  note            TEXT,
  captured_at     INTEGER,
  imported_at     INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL,
  trashed_at      INTEGER,
  play_count      INTEGER NOT NULL DEFAULT 0,
  last_played_at  INTEGER,
  thumb_state     TEXT    NOT NULL DEFAULT 'pending' CHECK (thumb_state IN ('pending','ready','failed')),
  proxy_state     TEXT    NOT NULL DEFAULT 'unknown' CHECK (proxy_state IN ('unknown','not_needed','pending','ready','failed')),
  test_added      INTEGER NOT NULL DEFAULT 0
);
INSERT INTO items_new (id, hash, ext, kind, mime, size_bytes, width, height, duration_ms, codec_info, title,
                       original_name, original_path, source_url, source_site, rating, note, captured_at,
                       imported_at, updated_at, trashed_at, play_count, last_played_at, thumb_state, proxy_state)
  SELECT id, hash, ext, kind, mime, size_bytes, width, height, duration_ms, codec_info, title,
         original_name, original_path, source_url, source_site, rating, note, captured_at,
         imported_at, updated_at, trashed_at, play_count, last_played_at, thumb_state, proxy_state
  FROM items;
DROP TABLE items;
ALTER TABLE items_new RENAME TO items;
CREATE INDEX idx_items_imported ON items(imported_at DESC, id DESC) WHERE trashed_at IS NULL;
CREATE INDEX idx_items_kind     ON items(kind, imported_at DESC) WHERE trashed_at IS NULL;
CREATE INDEX idx_items_rating   ON items(rating) WHERE trashed_at IS NULL;
CREATE INDEX idx_items_played   ON items(last_played_at);
CREATE INDEX idx_items_trashed  ON items(trashed_at) WHERE trashed_at IS NOT NULL;
CREATE INDEX idx_items_size     ON items(size_bytes);
CREATE INDEX idx_items_thumb_pending ON items(imported_at DESC, id DESC) WHERE thumb_state = 'pending';
CREATE INDEX idx_items_proxy_unknown ON items(imported_at DESC, id DESC) WHERE proxy_state = 'unknown';
CREATE INDEX idx_items_proxy_pending ON items(imported_at DESC, id DESC) WHERE proxy_state = 'pending';
CREATE TRIGGER items_fts_ai AFTER INSERT ON items BEGIN
  INSERT INTO items_fts(rowid, title, original_name, note, source_url)
  VALUES (new.id, new.title, new.original_name, new.note, new.source_url);
END;
CREATE TRIGGER items_fts_ad AFTER DELETE ON items BEGIN
  INSERT INTO items_fts(items_fts, rowid, title, original_name, note, source_url)
  VALUES ('delete', old.id, old.title, old.original_name, old.note, old.source_url);
END;
CREATE TRIGGER items_fts_au AFTER UPDATE OF title, original_name, note, source_url ON items BEGIN
  INSERT INTO items_fts(items_fts, rowid, title, original_name, note, source_url)
  VALUES ('delete', old.id, old.title, old.original_name, old.note, old.source_url);
  INSERT INTO items_fts(rowid, title, original_name, note, source_url)
  VALUES (new.id, new.title, new.original_name, new.note, new.source_url);
END;
";

const TEST_REBUILD: Migration = rebuild("test_rebuild_items", TEST_REBUILD_ITEMS);

/// バージョン `n` まで適用したインメモリの DB（foreign_keys は ON）。
fn at(n: usize) -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    migrate_until(&mut conn, n).unwrap();
    conn
}

/// 0006 の DB を、すべての表を埋めて作る。
fn filled_v6() -> Connection {
    let conn = at(6);
    fill_v6(&conn);
    conn
}

/// 0006 の DB に 0006 までと `extra` を並べた一覧。
fn v6_then(extra: Migration) -> Vec<Migration> {
    MIGRATIONS.iter().take(6).copied().chain([extra]).collect()
}

#[test]
fn fixture_fills_every_table() {
    // 表を足したら fill_v6 にも行を足す（空の表は「残る」ことを確認できない）
    let conn = filled_v6();
    for t in tables(&conn) {
        let n: i64 = one(&conn, &format!("SELECT count(*) FROM \"{t}\""));
        assert!(n > 0, "{t} が空");
    }
}

#[test]
fn rebuild_keeps_children_fts_indexes_and_triggers() {
    let mut conn = filled_v6();
    let cols = columns(&conn);
    let before = snapshot_cols(&conn, &cols);
    assert_eq!(before["fts integrity"], "Ok(())");
    let outcome = apply_rebuild(&mut conn, &TEST_REBUILD, 7).unwrap();
    assert_eq!(outcome, Outcome::Applied { tolerated: 0 });
    let after = snapshot_cols(&conn, &cols);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    assert_eq!(
        after.keys().filter(|k| !before.contains_key(*k)).count(),
        0,
        "増えたものはない"
    );
    assert_eq!(applied(&conn).unwrap(), 7);
    assert_eq!(one::<i64>(&conn, "PRAGMA foreign_keys"), 1);
    assert!(violations(&conn).unwrap().is_empty());
    // 足した列は最後にある
    let names: String = one(
        &conn,
        "SELECT group_concat(name, ',') FROM pragma_table_info('items')",
    );
    assert!(names.ends_with("proxy_state,test_added"), "{names}");
    // 作り直したあとも、子の CASCADE と FTS のトリガが新しい items に効く
    conn.execute("DELETE FROM items WHERE id = 1", []).unwrap();
    assert_eq!(
        one::<i64>(&conn, "SELECT count(*) FROM item_tags WHERE item_id = 1"),
        0
    );
    assert_eq!(
        one::<i64>(
            &conn,
            "SELECT count(*) FROM items_fts WHERE items_fts MATCH '\"夕方の海\"'"
        ),
        0
    );
}

#[test]
fn naive_rebuild_in_a_transaction_deletes_children() {
    // なぜ Rebuild が要るか（Plain の適用方法）。PRAGMA foreign_keys = OFF はトランザクションの中では効かない
    let mut conn = filled_v6();
    let tx = conn.transaction().unwrap();
    tx.execute_batch(&format!("PRAGMA foreign_keys = OFF;\n{TEST_REBUILD_ITEMS}"))
        .unwrap();
    tx.commit().unwrap();
    let tags: i64 = one(&conn, "SELECT count(*) FROM item_tags");
    let cover: Option<i64> = one(&conn, "SELECT cover_item_id FROM units WHERE id = 1");
    assert_eq!((tags, cover), (0, None));
}

#[test]
fn rebuild_rolls_back_and_restores_foreign_keys_when_it_would_break_references() {
    let mut conn = filled_v6();
    let before = snapshot(&conn);
    // 子（item_folders・unit_folders・playlist_entries・capture_rules）が参照するフォルダを消す
    let bad = rebuild("bad", "DELETE FROM folders WHERE id = 2;");
    let err = apply_rebuild(&mut conn, &bad, 7).unwrap_err();
    assert!(matches!(err, CoreError::Conflict(_)), "{err}");
    assert!(err.to_string().contains("bad"), "{err}");
    assert_eq!(applied(&conn).unwrap(), 6);
    assert_eq!(one::<i64>(&conn, "PRAGMA foreign_keys"), 1);
    assert_eq!(snapshot(&conn), before);
    // SQL の途中の文のエラーでも戻る
    let broken = rebuild(
        "broken",
        "DELETE FROM folders WHERE id = 2; SELECT * FROM no_such_table;",
    );
    assert!(apply_rebuild(&mut conn, &broken, 7).is_err());
    assert_eq!(one::<i64>(&conn, "PRAGMA foreign_keys"), 1);
    assert_eq!(snapshot(&conn), before);
}

#[test]
fn rebuild_tolerates_violations_that_existed_before() {
    // 外部のツールで直したなどで、適用する前から違反がある DB も開ける（新しい違反だけを拒否する）
    let broken_v6 = || {
        let conn = filled_v6();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO item_tags (tag_id, item_id) VALUES (1, 999);
             PRAGMA foreign_keys = ON;",
        )
        .unwrap();
        conn
    };
    let mut conn = broken_v6();
    let outcome = apply_rebuild(&mut conn, &TEST_REBUILD, 7).unwrap();
    assert_eq!(outcome, Outcome::Applied { tolerated: 1 });
    assert_eq!(applied(&conn).unwrap(), 7);
    assert_eq!(violations(&conn).unwrap().len(), 1);
    assert_eq!(one::<i64>(&conn, "PRAGMA foreign_keys"), 1);
    // 前からの違反と同じ形（WITHOUT ROWID なので rowid はない）でも、数が増えれば新しい違反として拒否する
    let mut conn = broken_v6();
    let more = rebuild(
        "more",
        "INSERT INTO item_tags (tag_id, item_id) VALUES (2, 999);",
    );
    assert!(matches!(
        apply_rebuild(&mut conn, &more, 7),
        Err(CoreError::Conflict(_))
    ));
    assert_eq!(applied(&conn).unwrap(), 6);
    assert_eq!(one::<i64>(&conn, "PRAGMA foreign_keys"), 1);
}

#[test]
fn rebuild_refuses_inside_a_transaction() {
    let mut conn = filled_v6();
    conn.execute_batch("BEGIN;").unwrap();
    assert!(matches!(
        apply_rebuild(&mut conn, &rebuild("x", "SELECT 1;"), 7),
        Err(CoreError::Invalid(_))
    ));
    conn.execute_batch("ROLLBACK;").unwrap();
    assert_eq!(one::<i64>(&conn, "PRAGMA foreign_keys"), 1);
    assert_eq!(applied(&conn).unwrap(), 6);
}

#[test]
fn rebuild_runs_through_the_runner_and_reports() {
    let mut conn = filled_v6();
    let list = v6_then(TEST_REBUILD);
    let report = run(&mut conn, &list, list.len()).unwrap();
    assert_eq!((report.from, report.to), (6, 7));
    assert_eq!(report.applied.len(), 1);
    assert_eq!(report.applied[0].name, "test_rebuild_items");
    assert_eq!(report.tolerated_violations, 0);
    assert_eq!(one::<i64>(&conn, "SELECT count(*) FROM item_tags"), 3);
    // 失敗したら、どのマイグレーションかを返す
    let mut conn = filled_v6();
    let bad = v6_then(rebuild("bad", "DELETE FROM folders;"));
    let failure = run(&mut conn, &bad, bad.len()).unwrap_err();
    assert_eq!(failure.index, Some(6));
    assert_eq!(failure.reached, 6, "失敗したときのバージョン");
    assert!(
        matches!(failure.error, CoreError::Conflict(_)),
        "{}",
        failure.error
    );
    assert_eq!(applied(&conn).unwrap(), 6);
}

#[test]
fn plain_migrations_never_drop_a_table_that_others_reference() {
    let mut conn = Connection::open_in_memory().unwrap();
    for (index, m) in MIGRATIONS.iter().enumerate() {
        if m.kind == Kind::Plain {
            for word in m.sql.split("DROP TABLE").skip(1) {
                let table = word
                    .split(|c: char| c == ';' || c.is_whitespace())
                    .find(|s| !s.is_empty())
                    .unwrap();
                let referenced: i64 = conn
                    .query_row(
                        "SELECT count(*) FROM sqlite_schema s, pragma_foreign_key_list(s.name) f
                          WHERE s.type = 'table' AND f.\"table\" = ?1",
                        [table],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    referenced, 0,
                    "{} が参照される {table} を DROP する（Rebuild にする）",
                    m.name
                );
            }
        }
        migrate_until(&mut conn, index + 1).unwrap();
    }
}

/// 別のプロセスが同じライブラリを同時に開くと、バージョンを読んでから適用するまでの間に、ほかの接続が先に適用していることがある。
/// 適用するトランザクションの中でバージョンを読み直し、適用済みなら何もせず（バージョンを下げない）、1 つ前のバージョンでなければ拒否する（D1）。
#[test]
fn a_migration_another_connection_applied_is_skipped_without_lowering_the_version() {
    let latest = MIGRATIONS.len();
    // 遅れた側の runner：バージョン 6 と読んだあとに、ほかの接続が最新まで適用した
    let mut conn = filled_v6();
    migrate(&mut conn).unwrap();
    crate::db::testing::fill_latest(&conn);
    let before = snapshot(&conn);
    assert_eq!(
        apply_plain(&mut conn, &MIGRATIONS[7], 8).unwrap(),
        Outcome::AlreadyApplied
    );
    assert_eq!(
        applied(&conn).unwrap(),
        latest,
        "0008 を再適用してバージョンを 8 に下げない"
    );
    assert_eq!(
        apply_rebuild(&mut conn, &MIGRATIONS[6], 7).unwrap(),
        Outcome::AlreadyApplied
    );
    assert_eq!(applied(&conn).unwrap(), latest);
    assert_eq!(snapshot(&conn), before, "何も変えない");
    assert_eq!(one::<i64>(&conn, "PRAGMA foreign_keys"), 1);
    // 1 つ前のバージョンでなければ適用しない（0009 をバージョン 6 に適用しない）
    let mut v6 = filled_v6();
    let err = apply_plain(&mut v6, &MIGRATIONS[8], 9).unwrap_err();
    assert!(matches!(err, CoreError::Conflict(_)), "{err}");
    assert_eq!(applied(&v6).unwrap(), 6);
    let err = apply_rebuild(&mut v6, &TEST_REBUILD, 8).unwrap_err();
    assert!(matches!(err, CoreError::Conflict(_)), "{err}");
    assert_eq!(applied(&v6).unwrap(), 6);
    assert_eq!(one::<i64>(&v6, "PRAGMA foreign_keys"), 1);
    // ふつうの順なら適用する
    assert_eq!(
        apply_rebuild(&mut v6, &MIGRATIONS[6], 7).unwrap(),
        Outcome::Applied { tolerated: 0 }
    );
    assert_eq!(applied(&v6).unwrap(), 7);
}

#[test]
fn reports_what_it_applied() {
    let mut conn = Connection::open_in_memory().unwrap();
    let report = migrate(&mut conn).unwrap();
    assert_eq!((report.from, report.to), (0, MIGRATIONS.len()));
    assert_eq!(
        report.applied.iter().map(|a| a.name).collect::<Vec<_>>(),
        MIGRATIONS.iter().map(|m| m.name).collect::<Vec<_>>()
    );
    let again = migrate(&mut conn).unwrap();
    assert!(again.applied.is_empty());
    assert_eq!((again.from, again.to), (MIGRATIONS.len(), MIGRATIONS.len()));
    assert!(!pending(&conn).unwrap());
}

// ===== 0007（Rebuild）：台帳 blobs と items の作り直し =====

/// 0007 のバージョン。
const V7: usize = 7;

#[test]
fn migration_0007_is_a_rebuild() {
    assert_eq!(MIGRATIONS[V7 - 1].name, "0007_blobs_and_kinds");
    assert_eq!(MIGRATIONS[V7 - 1].kind, Kind::Rebuild);
}

#[test]
fn rebuild_0007_keeps_children_fts_indexes_and_triggers() {
    let mut conn = filled_v6();
    let cols = columns(&conn);
    let before = snapshot_cols(&conn, &cols);
    let report = migrate_until(&mut conn, V7).unwrap();
    assert_eq!(report.tolerated_violations, 0);
    let after = snapshot_cols(&conn, &cols);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_blobs_size",
            "index idx_items_analysis_pending",
            "index idx_items_thumb_stale",
            "index sqlite_autoindex_blobs_1",
            "table blobs",
            "trigger items_blob_bi",
            "trigger items_blob_bu",
        ]
    );
    assert_eq!(before["fts integrity"], "Ok(())");
    // 足した列：items の最後に analysis_state と thumb_rev（動画は解析しない）
    let names: String = one(
        &conn,
        "SELECT group_concat(name, ',') FROM pragma_table_info('items')",
    );
    assert!(
        names.ends_with("thumb_state,proxy_state,analysis_state,thumb_rev"),
        "{names}"
    );
    let states: String = one(
        &conn,
        "SELECT group_concat(id || ':' || analysis_state || ':' || thumb_rev, ' ')
           FROM (SELECT id, analysis_state, thumb_rev FROM items ORDER BY id)",
    );
    assert_eq!(states, "1:pending:0 2:not_needed:0 3:pending:0 4:pending:0");
    // 外部キーは戻っていて、食い違いはない
    assert_eq!(one::<i64>(&conn, "PRAGMA foreign_keys"), 1);
    assert!(violations(&conn).unwrap().is_empty());
    // 台帳：items の 1 行に 1 つ（ゴミ箱のものも）、拡張子・サイズが同じ。作った時刻は取り込んだ時刻
    assert_eq!(
        one::<i64>(
            &conn,
            "SELECT count(*) FROM items i JOIN blobs b
                 ON b.hash = i.hash AND b.ext = i.ext AND b.size_bytes = i.size_bytes
                AND b.created_at = i.imported_at"
        ),
        4
    );
    assert_eq!(one::<i64>(&conn, "SELECT count(*) FROM blobs"), 4);
}

#[test]
fn inserting_an_item_registers_its_blob_and_rejects_a_mismatch() {
    let conn = crate::db::test_conn();
    let insert = |hash: &str, ext: &str, size: i64, at: i64| {
        conn.execute_batch(&format!(
            "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
             VALUES ({hash}, '{ext}', 'image', {size}, 't', 't.{ext}', {at}, {at})"
        ))
    };
    insert(&h(9), "png", 5, 7).unwrap();
    let (ext, size, at): (String, i64, i64) = conn
        .query_row("SELECT ext, size_bytes, created_at FROM blobs", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!((ext.as_str(), size, at), ("png", 5, 7));
    // 台帳に残った行と拡張子・サイズが違う内容は拒否する（ゴミ箱を空にすると台帳の行も消すので、ふつうは起きない）
    conn.execute("DELETE FROM items", []).unwrap();
    for (ext, size) in [("jpg", 5), ("png", 6)] {
        let err = insert(&h(9), ext, size, 8).unwrap_err().to_string();
        assert!(err.contains("items_blob_mismatch"), "{err}");
    }
    // 同じ拡張子・サイズなら台帳の行を使い回す
    insert(&h(9), "png", 5, 8).unwrap();
    assert_eq!(one::<i64>(&conn, "SELECT count(*) FROM blobs"), 1);
    assert_eq!(one::<i64>(&conn, "SELECT created_at FROM blobs"), 7);
    // 参照されている台帳の行は消せない
    assert!(conn.execute("DELETE FROM blobs", []).is_err());
    // 外部キーを切った接続（テストのツールなど）から入れても、トリガで台帳に載る
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    insert(&h(10), "png", 1, 9).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    assert!(violations(&conn).unwrap().is_empty());
    assert_eq!(one::<i64>(&conn, "SELECT count(*) FROM blobs"), 2);
}

#[test]
fn changing_hash_ext_or_size_goes_through_the_ledger() {
    let mut conn = filled_v6();
    migrate(&mut conn).unwrap();
    // M12 の保存はハッシュ・拡張子・サイズを 1 つの UPDATE で変える。台帳になければ載る
    conn.execute_batch(&format!(
        "UPDATE items SET hash = {}, ext = 'png', size_bytes = 99, updated_at = 50 WHERE id = 1",
        h(11)
    ))
    .unwrap();
    assert_eq!(
        one::<i64>(
            &conn,
            &format!(
                "SELECT count(*) FROM blobs WHERE hash = {} AND ext = 'png' AND size_bytes = 99 AND created_at = 50",
                h(11)
            )
        ),
        1
    );
    // 拡張子・サイズだけを台帳と違う値にはできない
    for sql in [
        "UPDATE items SET ext = 'jpeg' WHERE id = 1",
        "UPDATE items SET size_bytes = 98 WHERE id = 1",
    ] {
        let err = conn.execute(sql, []).unwrap_err().to_string();
        assert!(err.contains("items_blob_mismatch"), "{sql}: {err}");
    }
    // 台帳に先に同じ値を書けば通る（テストの準備で大きさを変える形）
    conn.execute_batch(&format!(
        "UPDATE blobs SET size_bytes = 98 WHERE hash = {h};
         UPDATE items SET size_bytes = 98 WHERE hash = {h};",
        h = h(11)
    ))
    .unwrap();
    assert!(violations(&conn).unwrap().is_empty());
}

#[test]
fn kinds_font_and_model_are_accepted_and_the_named_check_rejects_others() {
    let conn = crate::db::test_conn();
    for (b, ext, kind) in [(1u8, "ttf", "font"), (2, "glb", "model")] {
        conn.execute_batch(&format!(
            "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at, proxy_state)
             VALUES ({}, '{ext}', '{kind}', 1, 't', 't.{ext}', 1, 1, 'not_needed')",
            h(b)
        ))
        .unwrap();
    }
    let err = conn
        .execute("UPDATE items SET kind = 'other' WHERE id = 1", [])
        .unwrap_err()
        .to_string();
    assert!(err.contains("items_kind"), "{err}");
    for (sql, name) in [
        ("UPDATE items SET rating = 6 WHERE id = 1", "items_rating"),
        (
            "UPDATE items SET analysis_state = 'x' WHERE id = 1",
            "items_analysis_state",
        ),
        (
            "UPDATE items SET thumb_state = 'x' WHERE id = 1",
            "items_thumb_state",
        ),
        (
            "UPDATE items SET proxy_state = 'x' WHERE id = 1",
            "items_proxy_state",
        ),
    ] {
        let err = conn.execute(sql, []).unwrap_err().to_string();
        assert!(err.contains(name), "{sql}: {err}");
    }
}

#[test]
fn proxy_states_other_than_unknown_or_not_needed_are_only_for_video_and_audio() {
    let conn = crate::db::test_conn();
    // 既定（unknown）のままのフォントは入る（テストの準備で items に直接入れるもの）
    conn.execute_batch(&format!(
        "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
         VALUES ({}, 'ttf', 'font', 1, 't', 't.ttf', 1, 1)",
        h(1)
    ))
    .unwrap();
    for state in ["pending", "ready", "failed"] {
        let err = conn
            .execute("UPDATE items SET proxy_state = ?1 WHERE id = 1", [state])
            .unwrap_err()
            .to_string();
        assert!(err.contains("items_proxy_av"), "{state}: {err}");
    }
    conn.execute(
        "UPDATE items SET proxy_state = 'not_needed' WHERE id = 1",
        [],
    )
    .unwrap();
}

#[test]
fn proxy_states_that_make_no_sense_for_other_kinds_are_settled_by_0007() {
    // v6 では画像に pending などを入れられる（今のコードは入れないが、0007 を失敗させてライブラリを開けなくしないため）
    let mut conn = filled_v6();
    conn.execute("UPDATE items SET proxy_state = 'failed' WHERE id = 1", [])
        .unwrap();
    conn.execute("UPDATE items SET proxy_state = 'ready' WHERE id = 4", [])
        .unwrap();
    migrate_until(&mut conn, V7).unwrap();
    let states: String = one(
        &conn,
        "SELECT group_concat(id || ':' || proxy_state, ' ') FROM (SELECT id, proxy_state FROM items ORDER BY id)",
    );
    assert_eq!(states, "1:not_needed 2:unknown 3:pending 4:not_needed");
}

#[test]
fn thumb_rev_and_stale_survive_and_stale_uses_its_index() {
    let mut conn = filled_v6();
    migrate(&mut conn).unwrap();
    conn.execute(
        "UPDATE items SET thumb_state = 'stale', thumb_rev = thumb_rev + 1 WHERE id = 1",
        [],
    )
    .unwrap();
    assert_eq!(
        one::<String>(
            &conn,
            "SELECT thumb_state || ':' || thumb_rev FROM items WHERE id = 1"
        ),
        "stale:1"
    );
    let plan = crate::db::query_plan(
        &conn,
        "SELECT id, hash, ext, kind FROM items WHERE thumb_state = 'stale'
         ORDER BY imported_at DESC, id DESC LIMIT 64",
    );
    assert!(
        plan.contains("idx_items_thumb_stale") && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );
    // 解析のジョブの取り出しと数は部分索引だけを読む
    let plan = crate::db::query_plan(
        &conn,
        "SELECT id, hash, ext, kind FROM items WHERE analysis_state = 'pending'
         ORDER BY imported_at DESC, id DESC LIMIT 16",
    );
    assert!(
        plan.contains("idx_items_analysis_pending") && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );
    let plan = crate::db::query_plan(
        &conn,
        "SELECT count(*) FROM items WHERE analysis_state = 'pending'",
    );
    assert!(plan.contains("idx_items_analysis_pending"), "{plan}");
}

#[test]
fn named_checks_can_be_widened_without_a_rebuild() {
    // 同梱の SQLite が 3.53 より古くなると、この構文が通らず失敗する（以後の値の追加の前提。docs/data-model.md §2）
    let mut conn = filled_v6();
    migrate(&mut conn).unwrap();
    let before = snapshot(&conn);
    conn.execute_batch(
        "BEGIN;
         ALTER TABLE items DROP CONSTRAINT items_kind;
         ALTER TABLE items ADD CONSTRAINT items_kind CHECK (kind IN ('image','video','audio','font','model','doc'));
         ALTER TABLE jobs DROP CONSTRAINT jobs_kind;
         ALTER TABLE jobs ADD CONSTRAINT jobs_kind
           CHECK (kind IN ('import','thumbnail','proxy','download','capture','export','analyze','edit','gc','batch'));
         COMMIT;",
    )
    .unwrap();
    assert_eq!(snapshot(&conn), before);
    conn.execute("UPDATE items SET kind = 'doc' WHERE id = 4", [])
        .unwrap();
    conn.execute(
        "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('batch', 'queued', '{}', 1)",
        [],
    )
    .unwrap();
    let sqlite: String = one(&conn, "SELECT sqlite_version()");
    let parts: Vec<u32> = sqlite.split('.').filter_map(|p| p.parse().ok()).collect();
    assert!(parts >= vec![3, 53], "{sqlite}");
}

// ===== 0008（Plain）：jobs の名前付きの CHECK と analyze =====

#[test]
fn jobs_0008_keeps_rows_and_accepts_analyze() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, 7).unwrap();
    let before = snapshot(&conn);
    migrate_until(&mut conn, 8).unwrap();
    assert_eq!(MIGRATIONS[7].name, "0008_jobs_named_checks");
    assert_eq!(snapshot(&conn), before);
    conn.execute(
        "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('analyze', 'queued', '{}', 1)",
        [],
    )
    .unwrap();
    for (sql, name) in [
        (
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('edit', 'queued', '{}', 1)",
            "jobs_kind",
        ),
        (
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('import', 'x', '{}', 1)",
            "jobs_state",
        ),
    ] {
        let err = conn.execute(sql, []).unwrap_err().to_string();
        assert!(err.contains(name), "{sql}: {err}");
    }
    let plan = crate::db::query_plan(
        &conn,
        "SELECT id FROM jobs WHERE state = 'queued' ORDER BY priority DESC, created_at LIMIT 1",
    );
    assert!(plan.contains("idx_jobs_queue"), "{plan}");
}

// ===== 0009（Plain）：media_facts・analysis_results・asset_settings =====

#[test]
fn analysis_0009_adds_tables_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, 8).unwrap();
    let before = snapshot(&conn);
    migrate_until(&mut conn, 9).unwrap();
    assert_eq!(MIGRATIONS[8].name, "0009_analysis");
    let after = snapshot(&conn);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_asset_settings_loop",
            "index idx_asset_settings_pixel_art",
            "index idx_media_facts_alpha",
            "index idx_media_facts_colors",
            "index idx_media_facts_loop",
            "index idx_media_facts_loudness",
            "index idx_media_facts_pixel_art",
            "index sqlite_autoindex_analysis_results_1",
            "table analysis_results",
            "table asset_settings",
            "table media_facts",
        ]
    );
    assert!(violations(&conn).unwrap().is_empty());
}

// ===== 0010（Plain）：items.blob_id（台帳の行の ID のコピー。M12）=====

#[test]
fn items_blob_id_0010_copies_the_ledger_id_and_follows_inserts_and_saves() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, 9).unwrap();
    assert_eq!(MIGRATIONS[9].name, "0010_items_blob_id");
    // 適用する前の列だけで比べる（blob_id は増える列）
    let only = columns(&conn);
    let before = snapshot_cols(&conn, &only);
    migrate_until(&mut conn, 10).unwrap();
    let after = snapshot_cols(&conn, &only);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_items_blob",
            "trigger items_blob_id_ai",
            "trigger items_blob_id_au",
        ]
    );
    let mismatched = "SELECT count(*) FROM items i LEFT JOIN blobs b ON b.hash = i.hash
                       WHERE i.blob_id IS NOT b.id OR i.blob_id IS NULL";
    assert!(one::<i64>(&conn, "SELECT count(*) FROM items") > 0);
    assert_eq!(one::<i64>(&conn, mismatched), 0);
    // 取り込み（INSERT）と保存（hash・ext・size を 1 つの UPDATE で変える）に追従する。台帳の ID と items の ID は
    // ずらしておく（seed では偶然そろう）
    conn.execute_batch(&format!(
        "INSERT INTO blobs (hash, ext, size_bytes, created_at) VALUES ({a}, 'png', 1, 1), ({b}, 'png', 2, 1);
         INSERT INTO items (id, hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
           VALUES (900, {b}, 'png', 'image', 2, 't', 't', 1, 1);
         UPDATE items SET hash = {c}, ext = 'webp', size_bytes = 3, updated_at = 2 WHERE id = 1;",
        a = h(21),
        b = h(22),
        c = h(23)
    ))
    .unwrap();
    let blob =
        |hash: String| -> i64 { one(&conn, &format!("SELECT id FROM blobs WHERE hash = {hash}")) };
    let item =
        |id: i64| -> i64 { one(&conn, &format!("SELECT blob_id FROM items WHERE id = {id}")) };
    assert_ne!(blob(h(22)), 900);
    assert_eq!(item(900), blob(h(22)));
    assert_eq!(item(1), blob(h(23)));
    assert_eq!(one::<i64>(&conn, mismatched), 0);
    // タイトルなどの UPDATE では動かない（FTS のトリガは別）。台帳の行の ID で引く索引を使う
    let plan = crate::db::query_plan(
        &conn,
        "SELECT i.id FROM items i WHERE i.blob_id IN (SELECT f.blob_id FROM media_facts f WHERE f.alpha > 0)",
    );
    assert!(plan.contains("idx_items_blob"), "{plan}");
    assert!(violations(&conn).unwrap().is_empty());
}

// ===== 0011（Plain）：保存とバージョン（M12 の段 2。文書の部品・バージョン・アンカー・来歴・下書き・予告）=====

/// 0011 のバージョン。
const V11: usize = 11;

#[test]
fn edit_versions_0011_adds_tables_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V11 - 1).unwrap();
    crate::db::testing::fill_v10(&conn);
    assert_eq!(MIGRATIONS[V11 - 1].name, "0011_edit_versions");
    assert_eq!(MIGRATIONS[V11 - 1].kind, Kind::Plain);
    let before = snapshot(&conn);
    migrate_until(&mut conn, V11).unwrap();
    let after = snapshot(&conn);
    // 既存の表の行・索引・トリガ・FTS は同じ（新しい表だけ。既存のアイテムにバージョンの行を足さない）
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_edit_anchors_blob",
            "index idx_edit_drafts_doc",
            "index idx_edit_edges_child",
            "index idx_item_derivations_source",
            "index idx_item_version_inputs_anchor",
            "index idx_item_versions_doc",
            "index idx_item_versions_file_blob",
            "index idx_item_versions_job",
            "index idx_item_versions_output",
            "index idx_item_versions_waiting",
            // WITHOUT ROWID の edit_edges・item_version_inputs は主キーが表そのもの（自動の索引の行はない）
            "index sqlite_autoindex_edit_anchors_1",
            "index sqlite_autoindex_edit_objects_1",
            "index sqlite_autoindex_item_versions_1",
            "table edit_anchors",
            "table edit_drafts",
            "table edit_edges",
            "table edit_objects",
            "table item_derivations",
            "table item_version_inputs",
            "table item_versions",
            "table ledger_pending",
        ]
    );
    for table in [
        "edit_anchors",
        "edit_drafts",
        "edit_edges",
        "edit_objects",
        "item_derivations",
        "item_version_inputs",
        "item_versions",
        "ledger_pending",
    ] {
        assert_eq!(
            one::<i64>(&conn, &format!("SELECT count(*) FROM {table}")),
            0,
            "{table}"
        );
    }
    assert!(violations(&conn).unwrap().is_empty());
    // 外部キーの向き：台帳を指す列は ON DELETE なし（参照されている行は消せない）、アイテムを指す列は CASCADE
    // （来歴の元だけ SET NULL）、部品・アンカーを指す列は ON DELETE なし
    let mut stmt = conn
        .prepare(
            "SELECT s.name, f.\"from\", f.\"table\", f.\"to\", f.on_delete
               FROM sqlite_schema s, pragma_foreign_key_list(s.name) f
              WHERE s.type = 'table' AND s.name IN ('edit_objects','edit_edges','edit_anchors','item_versions',
                    'item_version_inputs','item_derivations','edit_drafts','ledger_pending')
              ORDER BY s.name, f.\"from\"",
        )
        .unwrap();
    let fks: Vec<String> = stmt
        .query_map([], |r| {
            Ok(format!(
                "{}.{} → {}.{} {}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        fks,
        vec![
            "edit_anchors.blob_id → blobs.id NO ACTION",
            "edit_drafts.doc_id → edit_objects.id NO ACTION",
            "edit_drafts.item_id → items.id CASCADE",
            "edit_edges.child_id → edit_objects.id NO ACTION",
            "edit_edges.parent_id → edit_objects.id CASCADE",
            "item_derivations.item_id → items.id CASCADE",
            "item_derivations.source_item_id → items.id SET NULL",
            "item_version_inputs.anchor_id → edit_anchors.id NO ACTION",
            "item_version_inputs.version_id → item_versions.id CASCADE",
            "item_versions.doc_id → edit_objects.id NO ACTION",
            "item_versions.file_blob_id → blobs.id NO ACTION",
            "item_versions.item_id → items.id CASCADE",
        ]
    );
    // 外部キーの子の列には部分でない索引がある（親の行を消すたびに子を走査しない）
    for (table, column) in [
        ("edit_anchors", "blob_id"),
        ("edit_drafts", "doc_id"),
        ("edit_edges", "child_id"),
        ("item_derivations", "source_item_id"),
        ("item_version_inputs", "anchor_id"),
        ("item_versions", "doc_id"),
        ("item_versions", "file_blob_id"),
    ] {
        let plan =
            crate::db::query_plan(&conn, &format!("SELECT 1 FROM {table} WHERE {column} = 1"));
        assert!(plan.contains("USING"), "{table}.{column}: {plan}");
    }
    // jobs_kind に edit と gc が入る
    for kind in ["edit", "gc"] {
        conn.execute(
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES (?1, 'queued', '{}', 1)",
            [kind],
        )
        .unwrap();
    }
    let err = conn
        .execute(
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('batch', 'queued', '{}', 1)",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("jobs_kind"), "{err}");
}

#[test]
fn edit_versions_0011_checks_have_names_and_follow_the_items() {
    let mut conn = filled_v6();
    migrate(&mut conn).unwrap();
    crate::db::testing::fill_latest(&conn);
    // 名前付きの CHECK：バージョン 0 は original、系譜の列、released とファイル、hold と置き換えの時刻、部品の種類、予告の種類
    let version = |id: i64, version: i64, kind: &str, rest: &str| {
        format!(
            "INSERT INTO item_versions (id, item_id, version, kind, doc_id, base_version, revert_to, output_hash, ext,
                                        size_bytes, record, file_blob_id, file_state, replaced_at, created_at)
             VALUES ({id}, 4, {version}, '{kind}', {rest}, x'04', 'png', 1, '{{}}', NULL, 'released', 5, 1)"
        )
    };
    for (sql, name) in [
        (
            version(10, 0, "edit", "3, 0, NULL"),
            "item_versions_original",
        ),
        (
            version(10, 2, "original", "NULL, NULL, NULL"),
            "item_versions_original",
        ),
        (
            version(10, 2, "edit", "NULL, 1, NULL"),
            "item_versions_lineage",
        ),
        (
            version(10, 2, "revert", "NULL, 1, 2"),
            "item_versions_lineage",
        ),
        (
            version(10, -1, "edit", "3, 0, NULL"),
            "item_versions_version",
        ),
        (
            "UPDATE item_versions SET file_blob_id = NULL WHERE id = 2".into(),
            "item_versions_file",
        ),
        (
            "UPDATE item_versions SET file_state = 'waiting' WHERE id = 2".into(),
            "item_versions_replaced",
        ),
        (
            "UPDATE item_versions SET replaced_at = 5 WHERE id = 2".into(),
            "item_versions_replaced",
        ),
        (
            "UPDATE item_versions SET file_state = 'gone', replaced_at = 5 WHERE id = 2".into(),
            "item_versions_file_state",
        ),
        (
            "UPDATE edit_objects SET kind = 'blob' WHERE id = 1".into(),
            "edit_objects_kind",
        ),
        (
            "UPDATE edit_edges SET ord = -1 WHERE parent_id = 2".into(),
            "edit_edges_ord",
        ),
        (
            "UPDATE ledger_pending SET kind = 'move'".into(),
            "ledger_pending_kind",
        ),
        (
            "UPDATE item_version_inputs SET role = 'x'".into(),
            "item_version_inputs_role",
        ),
    ] {
        let err = conn.execute(&sql, []).unwrap_err().to_string();
        assert!(err.contains(name), "{sql}: {err}");
    }
    // バージョン 1 は猶予中（置き換えの時刻を持ち、items から参照されない台帳の行 x'0a' を指す）。元に戻したバージョン 2（revert、doc は
    // NULL）は通る
    conn.execute_batch(
        "INSERT INTO blobs (hash, ext, size_bytes, created_at) VALUES (x'0a', 'png', 2, 5);
         UPDATE item_versions SET file_state = 'waiting', replaced_at = 5, output_hash = x'0a', size_bytes = 2,
                file_blob_id = (SELECT id FROM blobs WHERE hash = x'0a') WHERE id = 2;
         INSERT INTO item_versions (id, item_id, version, kind, doc_id, base_version, revert_to, output_hash, ext,
                                    size_bytes, record, file_blob_id, file_state, replaced_at, created_at)
           SELECT 3, 4, 2, 'revert', NULL, 1, 0, x'04', 'png', 1, '{}', id, 'hold', NULL, 6 FROM blobs WHERE hash = x'04';",
    )
    .unwrap();
    // バージョン・アンカーが指す台帳の行は消せない（ON DELETE なし。消すのは ledger::release だけで、REFERRERS を見る）
    assert!(
        conn.execute("DELETE FROM blobs WHERE hash = x'0a'", [])
            .is_err()
    );
    // 部品は参照されている間は消せない（子の側）
    assert!(
        conn.execute("DELETE FROM edit_objects WHERE id = 1", [])
            .is_err()
    );
    // アイテムを消すと、バージョン・入力・来歴・下書きは CASCADE で消え、来歴の元は NULL になる。部品・アンカー・台帳の行は残る
    conn.execute_batch(
        "UPDATE items SET trashed_at = 9 WHERE id = 2;
         DELETE FROM items WHERE id = 2;",
    )
    .unwrap();
    assert_eq!(
        one::<Option<i64>>(
            &conn,
            "SELECT source_item_id FROM item_derivations WHERE item_id = 4"
        ),
        None
    );
    conn.execute("DELETE FROM items WHERE id = 4", []).unwrap();
    // バージョンの行が消えれば猶予中のファイルの台帳の行は消せる。アンカーが指す行はまだ消せない
    conn.execute("DELETE FROM blobs WHERE hash = x'0a'", [])
        .unwrap();
    assert!(
        conn.execute("DELETE FROM blobs WHERE hash = x'04'", [])
            .is_err()
    );
    for (table, left) in [
        ("item_versions", 0),
        ("item_version_inputs", 0),
        ("item_derivations", 0),
        ("edit_drafts", 0),
        ("edit_objects", 3),
        ("edit_edges", 2),
        ("edit_anchors", 1),
    ] {
        assert_eq!(
            one::<i64>(&conn, &format!("SELECT count(*) FROM {table}")),
            left,
            "{table}"
        );
    }
    assert!(violations(&conn).unwrap().is_empty());
    // バージョンの索引：出力のハッシュ（重複の判定）・猶予中の行（GC）・ジョブ（再開）
    for (sql, want) in [
        (
            "SELECT item_id FROM item_versions WHERE output_hash = x'04'",
            "idx_item_versions_output",
        ),
        (
            "SELECT id FROM item_versions WHERE file_state = 'waiting' AND replaced_at < 10",
            "idx_item_versions_waiting",
        ),
        (
            "SELECT id FROM item_versions WHERE job_id = 9",
            "idx_item_versions_job",
        ),
        (
            "SELECT id FROM edit_anchors WHERE source_hash = x'04' AND options_digest = x'0d'",
            "sqlite_autoindex_edit_anchors_1",
        ),
    ] {
        let plan = crate::db::query_plan(&conn, sql);
        assert!(plan.contains(want), "{sql}\n{plan}");
    }
}

const V12: usize = 12;

/// 0012：レシピと一括の対象の表を足し、jobs_kind に batch を足す。既存の表の行・索引・トリガ・FTS は同じ。外部キーの向き
/// （対象のアイテムは CASCADE、バージョン・別名で作ったアイテムは SET NULL、部品は ON DELETE なし。jobs は参照しない）、子の列の索引、
/// 名前付きの CHECK。
#[test]
fn batch_0012_adds_tables_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V12 - 1).unwrap();
    // バージョン 11 のすべての表を埋める（0011 の表と、保存・GC のジョブの行も。jobs_kind の入れ替えがそれを拒否しないこと）
    crate::db::testing::fill_v11(&conn);
    for table in ["item_versions", "edit_objects", "ledger_pending"] {
        assert!(
            one::<i64>(&conn, &format!("SELECT count(*) FROM {table}")) > 0,
            "{table}"
        );
    }
    assert_eq!(MIGRATIONS[V12 - 1].name, "0012_batch");
    assert_eq!(MIGRATIONS[V12 - 1].kind, Kind::Plain);
    let before = snapshot(&conn);
    migrate_until(&mut conn, V12).unwrap();
    let after = snapshot(&conn);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_batch_items_item",
            "index idx_batch_items_out_item",
            "index idx_batch_items_version",
            "index idx_edit_recipes_doc",
            // WITHOUT ROWID の batch_items は主キーが表そのもの。UNIQUE (job_id, item_id) の索引だけができる
            "index sqlite_autoindex_batch_items_2",
            "table batch_items",
            "table edit_recipes",
        ]
    );
    assert!(violations(&conn).unwrap().is_empty());
    let mut stmt = conn
        .prepare(
            "SELECT s.name, f.\"from\", f.\"table\", f.\"to\", f.on_delete
               FROM sqlite_schema s, pragma_foreign_key_list(s.name) f
              WHERE s.type = 'table' AND s.name IN ('edit_recipes', 'batch_items')
              ORDER BY s.name, f.\"from\"",
        )
        .unwrap();
    let fks: Vec<String> = stmt
        .query_map([], |r| {
            Ok(format!(
                "{}.{} → {}.{} {}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        fks,
        vec![
            "batch_items.item_id → items.id CASCADE",
            "batch_items.out_item_id → items.id SET NULL",
            "batch_items.version_id → item_versions.id SET NULL",
            "edit_recipes.doc_id → edit_objects.id NO ACTION",
        ]
    );
    for (table, column) in [
        ("batch_items", "item_id"),
        ("batch_items", "version_id"),
        ("batch_items", "out_item_id"),
        ("edit_recipes", "doc_id"),
    ] {
        let plan =
            crate::db::query_plan(&conn, &format!("SELECT 1 FROM {table} WHERE {column} = 1"));
        assert!(plan.contains("USING"), "{table}.{column}: {plan}");
    }
    // 一括の残りを順に引く・アイテムが待っている一括を引くのは索引で
    let plan = crate::db::query_plan(
        &conn,
        "SELECT ord, item_id FROM batch_items WHERE job_id = 1 AND state = 'pending' ORDER BY ord",
    );
    assert!(
        plan.contains("USING PRIMARY KEY") && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );
    let plan = crate::db::query_plan(
        &conn,
        "SELECT job_id FROM batch_items WHERE item_id = 1 AND state = 'pending'",
    );
    assert!(plan.contains("idx_batch_items_item"), "{plan}");
    // jobs_kind に batch が入る
    conn.execute(
        "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('batch', 'queued', '{}', 1)",
        [],
    )
    .unwrap();
    // 名前付きの CHECK
    let err = |sql: &str| conn.execute(sql, []).unwrap_err().to_string();
    conn.execute(
        "INSERT INTO edit_objects (id, digest, kind, body, created_at) VALUES (50, x'd5', 'doc', CAST('{}' AS BLOB), 1)",
        [],
    )
    .unwrap();
    let e = err(
        "INSERT INTO edit_recipes (name, kind, doc_id, pos, created_at, updated_at) VALUES ('x', 'all', 50, 1, 1, 1)",
    );
    assert!(e.contains("edit_recipes_kind"), "{e}");
    // 部品はレシピが指している間は消せない
    conn.execute(
        "INSERT INTO edit_recipes (name, kind, doc_id, pos, created_at, updated_at) VALUES ('x', 'each', 50, 1, 1, 1)",
        [],
    )
    .unwrap();
    let e = err("DELETE FROM edit_objects WHERE id = 50");
    assert!(e.contains("FOREIGN KEY"), "{e}");
    for (sql, name) in [
        (
            "INSERT INTO batch_items (job_id, ord, item_id, state) VALUES (1, 0, 1, 'done')",
            "batch_items_state",
        ),
        (
            "INSERT INTO batch_items (job_id, ord, item_id) VALUES (1, -1, 1)",
            "batch_items_ord",
        ),
        (
            "INSERT INTO batch_items (job_id, ord, item_id, decoding) VALUES (1, 0, 1, 2)",
            "batch_items_decoding",
        ),
        (
            "INSERT INTO batch_items (job_id, ord, item_id, state) VALUES (1, 0, 1, 'saved')",
            "batch_items_finished",
        ),
        (
            "INSERT INTO batch_items (job_id, ord, item_id, finished_at) VALUES (1, 0, 1, 5)",
            "batch_items_finished",
        ),
    ] {
        let e = err(sql);
        assert!(e.contains(name), "{sql}: {e}");
    }
}

const V13: usize = 13;

/// 0013：N → 1 の来歴の表を足す。既存の表の行・索引・トリガ・FTS は同じ。外部キーの向き（作ったアイテムは CASCADE、元の
/// アイテムは SET NULL）、子の列の索引、名前付きの CHECK、作ったアイテムの元を順に引く問い合わせ。
#[test]
fn item_sources_0013_adds_a_table_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V13 - 1).unwrap();
    crate::db::testing::fill_v12(&conn);
    for table in ["item_versions", "edit_recipes", "batch_items"] {
        assert!(
            one::<i64>(&conn, &format!("SELECT count(*) FROM {table}")) > 0,
            "{table}"
        );
    }
    assert_eq!(MIGRATIONS[V13 - 1].name, "0013_item_sources");
    assert_eq!(MIGRATIONS[V13 - 1].kind, Kind::Plain);
    let before = snapshot(&conn);
    migrate_until(&mut conn, V13).unwrap();
    let after = snapshot(&conn);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec!["index idx_item_sources_source", "table item_sources"]
    );
    assert!(violations(&conn).unwrap().is_empty());
    let mut stmt = conn
        .prepare(
            "SELECT f.\"from\", f.\"table\", f.\"to\", f.on_delete
               FROM pragma_foreign_key_list('item_sources') f ORDER BY f.\"from\"",
        )
        .unwrap();
    let fks: Vec<String> = stmt
        .query_map([], |r| {
            Ok(format!(
                "{} → {}.{} {}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        fks,
        vec![
            "item_id → items.id CASCADE",
            "source_item_id → items.id SET NULL"
        ]
    );
    let plan = crate::db::query_plan(&conn, "SELECT 1 FROM item_sources WHERE source_item_id = 1");
    assert!(plan.contains("idx_item_sources_source"), "{plan}");
    let plan = crate::db::query_plan(
        &conn,
        "SELECT source_item_id, frames FROM item_sources WHERE item_id = 1 ORDER BY ord",
    );
    assert!(
        plan.contains("USING PRIMARY KEY") && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );
    // N → 1 の予告の pending の数と、元に戻すの作ったアイテムの行は索引で
    let plan = crate::db::query_plan(
        &conn,
        "SELECT count(*) FROM batch_items WHERE job_id = 1 AND state = 'pending'",
    );
    assert!(
        plan.contains("USING PRIMARY KEY") && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );
    let plan = crate::db::query_plan(
        &conn,
        "SELECT 0, NULL FROM batch_items b WHERE b.out_item_id = 2 AND b.job_id = 1 AND b.state = 'saved' LIMIT 1",
    );
    assert!(plan.contains("idx_batch_items_out_item"), "{plan}");
    let err = |sql: &str| conn.execute(sql, []).unwrap_err().to_string();
    for (sql, name) in [
        (
            "INSERT INTO item_sources (item_id, ord, source_item_id, source_version, source_hash, frames, created_at)
             VALUES (1, -1, NULL, 0, x'01', 1, 1)",
            "item_sources_ord",
        ),
        (
            "INSERT INTO item_sources (item_id, ord, source_item_id, source_version, source_hash, frames, created_at)
             VALUES (1, 0, NULL, 0, x'01', 0, 1)",
            "item_sources_frames",
        ),
    ] {
        let e = err(sql);
        assert!(e.contains(name), "{sql}: {e}");
    }
    // 元のアイテムを消すと NULL、作ったアイテムを消すと行も消える
    let made: i64 = one(&conn, "SELECT min(id) FROM items");
    let source: i64 = one(&conn, "SELECT max(id) FROM items");
    conn.execute(
        "INSERT INTO item_sources (item_id, ord, source_item_id, source_version, source_hash, frames, created_at)
         VALUES (?1, 0, ?2, 0, x'01', 1, 1)",
        [made, source],
    )
    .unwrap();
    conn.execute("DELETE FROM items WHERE id = ?1", [source])
        .unwrap();
    assert_eq!(
        one::<Option<i64>>(
            &conn,
            &format!("SELECT source_item_id FROM item_sources WHERE item_id = {made}")
        ),
        None
    );
    conn.execute("DELETE FROM items WHERE id = ?1", [made])
        .unwrap();
    assert_eq!(
        one::<i64>(
            &conn,
            &format!("SELECT count(*) FROM item_sources WHERE item_id = {made}")
        ),
        0
    );
}

const V14: usize = 14;

/// 0014：ライセンスとクレジットの表を足す。既存の表の行・索引・トリガ・FTS は同じ。既定のライセンス 13 行（キー・フラグ）、外部キーの
/// 向き（アイテムを消すとクレジットも消え、自作のライセンスを消すと未設定に戻る）、子の列の索引、名前付きの CHECK、名前の一意
/// （大文字小文字を問わない）。
#[test]
fn credits_0014_adds_tables_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V14 - 1).unwrap();
    crate::db::testing::fill_v12(&conn);
    conn.execute_batch(
        "INSERT INTO item_sources (item_id, ord, source_item_id, source_version, source_hash, frames, created_at)
           VALUES (2, 0, 4, 1, x'04', 1, 95);",
    )
    .unwrap();
    assert_eq!(MIGRATIONS[V14 - 1].name, "0014_credits");
    assert_eq!(MIGRATIONS[V14 - 1].kind, Kind::Plain);
    let before = snapshot(&conn);
    migrate_until(&mut conn, V14).unwrap();
    let after = snapshot(&conn);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_item_credits_license",
            "index idx_licenses_builtin",
            "index idx_licenses_name",
            "table item_credits",
            "table licenses"
        ]
    );
    assert!(violations(&conn).unwrap().is_empty());
    // 既定の行：キーと並びと表記義務
    let mut stmt = conn
        .prepare(
            "SELECT builtin, name, ifnull(spdx, '-'), ifnull(url, '-'), attribution, commercial, modify, share_alike,
                    typeof(pos), pos
               FROM licenses ORDER BY pos",
        )
        .unwrap();
    let rows: Vec<String> = stmt
        .query_map([], |r| {
            Ok(format!(
                "{} | {} | {} | {} | {} {} {} {} | {} {}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, f64>(9)?
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![
            "cc0-1.0 | CC0 1.0 | CC0-1.0 | https://creativecommons.org/publicdomain/zero/1.0/ | none yes yes 0 | real 0",
            "cc-by-4.0 | CC BY 4.0 | CC-BY-4.0 | https://creativecommons.org/licenses/by/4.0/ | required yes yes 0 | real 1",
            "cc-by-3.0 | CC BY 3.0 | CC-BY-3.0 | https://creativecommons.org/licenses/by/3.0/ | required yes yes 0 | real 2",
            "cc-by-sa-4.0 | CC BY-SA 4.0 | CC-BY-SA-4.0 | https://creativecommons.org/licenses/by-sa/4.0/ | required yes yes 1 | real 3",
            "cc-by-sa-3.0 | CC BY-SA 3.0 | CC-BY-SA-3.0 | https://creativecommons.org/licenses/by-sa/3.0/ | required yes yes 1 | real 4",
            "cc-by-nc-4.0 | CC BY-NC 4.0 | CC-BY-NC-4.0 | https://creativecommons.org/licenses/by-nc/4.0/ | required no yes 0 | real 5",
            "cc-by-nc-sa-4.0 | CC BY-NC-SA 4.0 | CC-BY-NC-SA-4.0 | https://creativecommons.org/licenses/by-nc-sa/4.0/ | required no yes 1 | real 6",
            "oga-by-3.0 | OGA-BY 3.0 | - | https://static.opengameart.org/OGA-BY-3.0.txt | required yes yes 0 | real 7",
            "ofl-1.1 | SIL OFL 1.1 | OFL-1.1 | https://openfontlicense.org/open-font-license-official-text/ | required yes yes 1 | real 8",
            "mit | MIT | MIT | https://opensource.org/license/mit | required yes yes 0 | real 9",
            "apache-2.0 | Apache 2.0 | Apache-2.0 | https://www.apache.org/licenses/LICENSE-2.0 | required yes yes 0 | real 10",
            "public-domain | パブリックドメイン | - | - | none yes yes 0 | real 11",
            "own | 自作 | - | - | none yes yes 0 | real 12",
        ]
    );
    let mut stmt = conn
        .prepare(
            "SELECT f.\"from\", f.\"table\", f.\"to\", f.on_delete
               FROM pragma_foreign_key_list('item_credits') f ORDER BY f.\"from\"",
        )
        .unwrap();
    let fks: Vec<String> = stmt
        .query_map([], |r| {
            Ok(format!(
                "{} → {}.{} {}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        fks,
        vec![
            "item_id → items.id CASCADE",
            "license_id → licenses.id SET NULL"
        ]
    );
    let plan = crate::db::query_plan(
        &conn,
        "SELECT item_id FROM item_credits WHERE license_id = 1",
    );
    assert!(plan.contains("idx_item_credits_license"), "{plan}");
    let plan = crate::db::query_plan(
        &conn,
        "SELECT id FROM licenses WHERE name = 'cc by 4.0' COLLATE NOCASE",
    );
    assert!(plan.contains("idx_licenses_name"), "{plan}");
    let err = |sql: &str| conn.execute(sql, []).unwrap_err().to_string();
    let insert = |values: &str| {
        format!(
            "INSERT INTO licenses (builtin, name, spdx, url, attribution, commercial, modify, share_alike, pos, created_at, updated_at)
             VALUES {values}"
        )
    };
    for (sql, name) in [
        (
            insert("(NULL, 'x', NULL, NULL, 'maybe', 'yes', 'yes', 0, 20, 1, 1)"),
            "licenses_attribution",
        ),
        (
            insert("(NULL, 'x', NULL, NULL, 'none', 'sometimes', 'yes', 0, 20, 1, 1)"),
            "licenses_commercial",
        ),
        (
            insert("(NULL, 'x', NULL, NULL, 'none', 'yes', 'no thanks', 0, 20, 1, 1)"),
            "licenses_modify",
        ),
        (
            insert("(NULL, 'x', NULL, NULL, 'none', 'yes', 'yes', 2, 20, 1, 1)"),
            "licenses_share_alike",
        ),
        // 名前は大文字小文字を問わず一意、既定のキーも一意
        (
            insert("(NULL, 'cc by 4.0', NULL, NULL, 'none', 'yes', 'yes', 0, 20, 1, 1)"),
            "licenses.name",
        ),
        (
            insert("('mit', 'MIT 2', NULL, NULL, 'none', 'yes', 'yes', 0, 20, 1, 1)"),
            "licenses.builtin",
        ),
    ] {
        let e = err(&sql);
        assert!(e.contains(name), "{sql}: {e}");
    }
    // 自作のライセンスを消すと未設定（NULL）、アイテムを消すとクレジットの行も消える
    conn.execute_batch(&insert(
        "(NULL, 'サイトの規約', NULL, NULL, 'optional', 'unknown', 'yes', 0, 20, 1, 1)",
    ))
    .unwrap();
    let custom: i64 = one(&conn, "SELECT id FROM licenses WHERE builtin IS NULL");
    let item: i64 = one(&conn, "SELECT min(id) FROM items");
    conn.execute(
        "INSERT INTO item_credits (item_id, license_id, author, updated_at) VALUES (?1, ?2, 'もりの', 1)",
        [item, custom],
    )
    .unwrap();
    conn.execute("DELETE FROM licenses WHERE id = ?1", [custom])
        .unwrap();
    assert_eq!(
        one::<Option<i64>>(
            &conn,
            &format!("SELECT license_id FROM item_credits WHERE item_id = {item}")
        ),
        None
    );
    conn.execute("DELETE FROM items WHERE id = ?1", [item])
        .unwrap();
    assert_eq!(
        one::<i64>(
            &conn,
            &format!("SELECT count(*) FROM item_credits WHERE item_id = {item}")
        ),
        0
    );
    assert!(violations(&conn).unwrap().is_empty());
}

const V15: usize = 15;

/// 0015：プロジェクト・見たファイル・持ち出した出力の表を足し、jobs_kind に project を足す。既存の表の行・索引・トリガ・FTS は
/// 同じ。外部キーの向き（プロジェクトを消すとファイルの行も消え、アイテムを消すとファイルの行は残って未一致、持ち出した出力は
/// 消える）、子の列の索引、名前付きの CHECK、ルートの一意。
#[test]
fn projects_0015_adds_tables_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V15 - 1).unwrap();
    crate::db::testing::fill_v14(&conn);
    assert_eq!(MIGRATIONS[V15 - 1].name, "0015_projects");
    assert_eq!(MIGRATIONS[V15 - 1].kind, Kind::Plain);
    let before = snapshot(&conn);
    migrate_until(&mut conn, V15).unwrap();
    let after = snapshot(&conn);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_item_outputs_item",
            "index idx_project_files_item",
            "index idx_projects_root",
            "table item_outputs",
            "table project_files",
            "table projects"
        ]
    );
    assert!(violations(&conn).unwrap().is_empty());
    let fks = |table: &str| -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT f.\"from\", f.\"table\", f.\"to\", f.on_delete
                   FROM pragma_foreign_key_list('{table}') f ORDER BY f.\"from\""
            ))
            .unwrap();
        stmt.query_map([], |r| {
            Ok(format!(
                "{} → {}.{} {}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    };
    assert_eq!(
        fks("project_files"),
        vec![
            "item_id → items.id SET NULL",
            "project_id → projects.id CASCADE"
        ]
    );
    assert_eq!(fks("item_outputs"), vec!["item_id → items.id CASCADE"]);
    for (sql, index) in [
        (
            "SELECT project_id, path FROM project_files WHERE item_id = 1",
            "idx_project_files_item",
        ),
        (
            "SELECT hash FROM item_outputs WHERE item_id = 1",
            "idx_item_outputs_item",
        ),
        (
            "SELECT item_id FROM item_outputs WHERE hash = x'01'",
            "PRIMARY KEY",
        ),
        (
            "SELECT id FROM projects WHERE root = '/x'",
            "idx_projects_root",
        ),
        (
            "SELECT path FROM project_files WHERE project_id = 1 ORDER BY path",
            "PRIMARY KEY",
        ),
    ] {
        let plan = crate::db::query_plan(&conn, sql);
        assert!(
            plan.contains(index) && !plan.contains("TEMP B-TREE"),
            "{sql}\n{plan}"
        );
    }
    // jobs_kind に project が入る。名前付きの CHECK とルートの一意
    conn.execute(
        "INSERT INTO jobs (kind, state, input_json, created_at) VALUES ('project', 'queued', '{}', 1)",
        [],
    )
    .unwrap();
    let err = |sql: &str| conn.execute(sql, []).unwrap_err().to_string();
    conn.execute_batch(
        "INSERT INTO projects (id, name, root, engine, pos, created_at, updated_at) VALUES (7, 'g', '/g', 'godot', 1, 1, 1);",
    )
    .unwrap();
    let item: i64 = one(&conn, "SELECT min(id) FROM items");
    for (sql, name) in [
        (
            "INSERT INTO projects (name, root, engine, pos, created_at, updated_at) VALUES ('x', '/x', 'unreal', 1, 1, 1)".to_string(),
            "projects_engine",
        ),
        (
            "INSERT INTO projects (name, root, engine, pos, missing, created_at, updated_at) VALUES ('x', '/x', 'folder', 1, 2, 1, 1)".to_string(),
            "projects_missing",
        ),
        (
            "INSERT INTO projects (name, root, engine, pos, created_at, updated_at) VALUES ('x', '/g', 'folder', 1, 1, 1)".to_string(),
            "projects.root",
        ),
        (
            "INSERT INTO project_files (project_id, path, size_bytes, mtime_ns, hash, seen_at) VALUES (7, 'a', -1, 0, x'01', 1)".to_string(),
            "project_files_size",
        ),
        (
            format!("INSERT INTO project_files (project_id, path, size_bytes, mtime_ns, hash, item_id, matched, seen_at) VALUES (7, 'a', 1, 0, x'01', {item}, 'similar', 1)"),
            "project_files_matched",
        ),
        (
            format!("INSERT INTO item_outputs (hash, item_id, source_hash, ext, size_bytes, created_at) VALUES (x'01', {item}, x'01', 'png', -1, 1)"),
            "item_outputs_size",
        ),
    ] {
        let e = err(&sql);
        assert!(e.contains(name), "{sql}: {e}");
    }
    // アイテムを消すとファイルの行は残って未一致に、持ち出した出力は消える。プロジェクトを消すとファイルの行も消える
    conn.execute_batch(&format!(
        "INSERT INTO project_files (project_id, path, size_bytes, mtime_ns, hash, item_id, matched, seen_at)
           VALUES (7, 'a.png', 1, 0, x'01', {item}, 'current', 1);
         INSERT INTO item_outputs (hash, item_id, source_hash, ext, size_bytes, created_at)
           VALUES (x'0d', {item}, x'01', 'png', 1, 1);
         DELETE FROM items WHERE id = {item};"
    ))
    .unwrap();
    assert_eq!(
        one::<Option<i64>>(
            &conn,
            "SELECT item_id FROM project_files WHERE project_id = 7"
        ),
        None
    );
    assert_eq!(
        one::<i64>(
            &conn,
            &format!("SELECT count(*) FROM item_outputs WHERE item_id = {item}")
        ),
        0
    );
    conn.execute("DELETE FROM projects WHERE id = 7", [])
        .unwrap();
    assert_eq!(
        one::<i64>(
            &conn,
            "SELECT count(*) FROM project_files WHERE project_id = 7"
        ),
        0
    );
    assert!(violations(&conn).unwrap().is_empty());
}

const V16: usize = 16;

/// 0016：書き出したファイルの記録の表を足す。既存の表の行・索引・トリガ・FTS は同じ。アイテムを消すと記録も消える。
#[test]
fn export_files_0016_adds_a_table_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V16 - 1).unwrap();
    crate::db::testing::fill_v14(&conn);
    assert_eq!(MIGRATIONS[V16 - 1].name, "0016_export_files");
    assert_eq!(MIGRATIONS[V16 - 1].kind, Kind::Plain);
    let before = snapshot(&conn);
    migrate_until(&mut conn, V16).unwrap();
    let after = snapshot(&conn);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec!["index idx_export_files_item", "table export_files"]
    );
    assert!(violations(&conn).unwrap().is_empty());
    let fk: String = one(
        &conn,
        "SELECT f.\"from\" || ' → ' || f.\"table\" || '.' || f.\"to\" || ' ' || f.on_delete
           FROM pragma_foreign_key_list('export_files') f",
    );
    assert_eq!(fk, "item_id → items.id CASCADE");
    for (sql, index) in [
        (
            "SELECT item_id FROM export_files WHERE path = '/a'",
            "PRIMARY KEY",
        ),
        (
            "SELECT path FROM export_files WHERE path > '/a/' AND path < '/a0'",
            "PRIMARY KEY",
        ),
        (
            "SELECT path FROM export_files WHERE item_id = 1",
            "idx_export_files_item",
        ),
    ] {
        let plan = crate::db::query_plan(&conn, sql);
        assert!(plan.contains(index), "{sql}\n{plan}");
    }
    let item: i64 = one(&conn, "SELECT min(id) FROM items");
    let e = conn
        .execute(
            "INSERT INTO export_files (path, item_id, hash, size_bytes, mtime_ns, job_id, written_at)
             VALUES ('/a', ?1, x'01', -1, 0, 1, 1)",
            [item],
        )
        .unwrap_err()
        .to_string();
    assert!(e.contains("export_files_size"), "{e}");
    conn.execute(
        "INSERT INTO export_files (path, item_id, hash, size_bytes, mtime_ns, job_id, written_at)
         VALUES ('/a', ?1, x'01', 1, 0, 1, 1)",
        [item],
    )
    .unwrap();
    conn.execute("DELETE FROM items WHERE id = ?1", [item])
        .unwrap();
    assert_eq!(one::<i64>(&conn, "SELECT count(*) FROM export_files"), 0);
    assert!(violations(&conn).unwrap().is_empty());
}

const V17: usize = 17;

/// 0017：jobs_kind に retire（退役する読み取り側の記録をアンカーへ移すジョブ。M16 段 5）を足す。CHECK の入れ替えだけなので、
/// 表・索引・トリガ・FTS と既存の行は同じで、増えるものはない。前からの種類は入り、未知の種類は名前付きの CHECK で拒否する。
#[test]
fn retire_job_0017_widens_jobs_kind_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V17 - 1).unwrap();
    crate::db::testing::fill_v14(&conn);
    assert_eq!(MIGRATIONS[V17 - 1].name, "0017_retire_job");
    assert_eq!(MIGRATIONS[V17 - 1].kind, Kind::Plain);
    let err = |conn: &Connection, kind: &str| {
        conn.execute(
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES (?1, 'queued', '{}', 1)",
            [kind],
        )
        .unwrap_err()
        .to_string()
    };
    assert!(
        err(&conn, "retire").contains("jobs_kind"),
        "適用する前は拒否する"
    );
    let before = snapshot(&conn);
    migrate_until(&mut conn, V17).unwrap();
    let after = snapshot(&conn);
    assert_eq!(before, after, "行・索引・トリガ・FTS は同じ");
    for kind in [
        "import",
        "thumbnail",
        "proxy",
        "download",
        "capture",
        "export",
        "analyze",
        "edit",
        "gc",
        "batch",
        "project",
        "retire",
    ] {
        conn.execute(
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES (?1, 'queued', '{}', 1)",
            [kind],
        )
        .unwrap();
    }
    assert!(err(&conn, "unknown").contains("jobs_kind"));
    assert!(violations(&conn).unwrap().is_empty());
}

/// 0012 の外部キーの向き：対象のアイテムを消すと行も消え（ADR-192 (4)）、別名で作ったアイテム・バージョンを消すと NULL になる。
#[test]
fn batch_items_follow_the_items_and_versions() {
    let mut conn = filled_v6();
    migrate(&mut conn).unwrap();
    crate::db::testing::fill_latest(&conn);
    conn.execute(
        "UPDATE batch_items SET out_item_id = 1 WHERE job_id = 10 AND ord = 0",
        [],
    )
    .unwrap();
    // 別名で作ったアイテム（1）を消すと NULL、バージョン（2）を消すと NULL
    conn.execute("DELETE FROM items WHERE id = 1", []).unwrap();
    conn.execute("DELETE FROM item_versions WHERE id = 2", [])
        .unwrap();
    let row: (Option<i64>, Option<i64>) = conn
        .query_row(
            "SELECT out_item_id, version_id FROM batch_items WHERE job_id = 10 AND ord = 0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(row, (None, None));
    // 対象のアイテム（2）を消すと行も消える
    conn.execute("DELETE FROM items WHERE id = 2", []).unwrap();
    let n: i64 = one(&conn, "SELECT count(*) FROM batch_items WHERE item_id = 2");
    assert_eq!(n, 0);
    assert!(violations(&conn).unwrap().is_empty());
}

#[test]
fn fixture_fills_every_table_at_the_latest_version() {
    // 新しい表も、準備で行を入れる（次に items や blobs を作り直すとき、子が残ることを確認できるように）
    let mut conn = filled_v6();
    migrate(&mut conn).unwrap();
    crate::db::testing::fill_latest(&conn);
    for t in tables(&conn) {
        let n: i64 = one(&conn, &format!("SELECT count(*) FROM \"{t}\""));
        assert!(n > 0, "{t} が空");
    }
    assert!(violations(&conn).unwrap().is_empty());
}

#[test]
fn facts_and_results_follow_the_blob_and_settings_follow_the_item() {
    let mut conn = filled_v6();
    migrate(&mut conn).unwrap();
    crate::db::testing::fill_latest(&conn);
    conn.execute("UPDATE items SET trashed_at = 99 WHERE id IN (1, 3)", [])
        .unwrap();
    // ゴミ箱を空にする順（items → 使われなくなった台帳の行。同じトランザクション）
    conn.execute_batch(
        "BEGIN;
         CREATE TEMP TABLE gone AS SELECT hash FROM items WHERE trashed_at IS NOT NULL;
         DELETE FROM items WHERE trashed_at IS NOT NULL;
         DELETE FROM blobs WHERE hash IN (SELECT hash FROM gone)
           AND NOT EXISTS (SELECT 1 FROM items i WHERE i.hash = blobs.hash);
         DROP TABLE gone;
         COMMIT;",
    )
    .unwrap();
    assert_eq!(one::<i64>(&conn, "SELECT count(*) FROM blobs"), 2);
    // 内容ごとの事実と結果は台帳の行に付いて消え、アイテムごとの設定はアイテムに付いて消える
    assert_eq!(one::<i64>(&conn, "SELECT count(*) FROM media_facts"), 2);
    assert_eq!(
        one::<i64>(&conn, "SELECT count(*) FROM analysis_results"),
        2
    );
    assert_eq!(
        one::<i64>(
            &conn,
            "SELECT count(*) FROM asset_settings WHERE item_id IN (1, 3)"
        ),
        0
    );
    assert!(violations(&conn).unwrap().is_empty());
    // 試聴のループは start < end。片方だけ NULL は拒否する（NULL を含む比較は CHECK を通ってしまうので明示する）
    for sql in [
        "INSERT INTO asset_settings (item_id, loop_start, loop_end, updated_at) VALUES (4, 5, 5, 1)",
        "INSERT INTO asset_settings (item_id, loop_start, updated_at) VALUES (4, 5, 1)",
        "INSERT INTO asset_settings (item_id, loop_end, updated_at) VALUES (4, 5, 1)",
        "INSERT INTO asset_settings (item_id, loop_start, loop_end, updated_at) VALUES (4, -1, 5, 1)",
    ] {
        let err = conn.execute(sql, []).unwrap_err().to_string();
        assert!(err.contains("asset_settings_loop"), "{sql}: {err}");
    }
    for (sql, name) in [
        (
            "INSERT INTO asset_settings (item_id, pixel_art, updated_at) VALUES (4, 2, 1)",
            "asset_settings_pixel_art",
        ),
        (
            "INSERT INTO asset_settings (item_id, pixel_scale, updated_at) VALUES (4, 65, 1)",
            "asset_settings_pixel_scale",
        ),
        (
            "INSERT INTO asset_settings (item_id, frame_ms, updated_at) VALUES (4, 0, 1)",
            "asset_settings_frame_ms",
        ),
        ("UPDATE media_facts SET state = 'x'", "media_facts_state"),
        (
            "UPDATE analysis_results SET encoding = 'x'",
            "analysis_results_encoding",
        ),
    ] {
        let err = conn.execute(sql, []).unwrap_err().to_string();
        assert!(err.contains(name), "{sql}: {err}");
    }
    conn.execute(
        "INSERT INTO asset_settings (item_id, loop_start, loop_end, updated_at) VALUES (4, 0, 5, 1)",
        [],
    )
    .unwrap();
}

#[test]
fn ledger_and_facts_queries_use_their_indexes() {
    let conn = crate::db::test_conn();
    for (sql, want) in [
        (
            "SELECT coalesce(sum(size_bytes), 0) FROM blobs",
            "COVERING INDEX idx_blobs_size",
        ),
        (
            "SELECT hash, ext FROM blobs WHERE size_bytes = 10",
            "idx_blobs_size",
        ),
        (
            "SELECT b.hash FROM media_facts f JOIN blobs b ON b.id = f.blob_id WHERE f.alpha > 0",
            "idx_media_facts_alpha",
        ),
        (
            "SELECT blob_id FROM media_facts WHERE alpha = 2",
            "idx_media_facts_alpha",
        ),
        (
            "SELECT blob_id FROM media_facts WHERE colors <= 16",
            "idx_media_facts_colors",
        ),
        (
            "SELECT blob_id FROM media_facts WHERE has_loop = 1",
            "idx_media_facts_loop",
        ),
        (
            "SELECT blob_id FROM media_facts WHERE pixel_art = 1",
            "idx_media_facts_pixel_art",
        ),
        (
            "SELECT b.hash FROM media_facts f JOIN blobs b ON b.id = f.blob_id
              WHERE f.loudness BETWEEN -20 AND -10",
            "idx_media_facts_loudness",
        ),
        (
            "SELECT item_id FROM asset_settings WHERE pixel_art = 1",
            "idx_asset_settings_pixel_art",
        ),
        (
            "SELECT item_id FROM asset_settings WHERE loop_start IS NOT NULL",
            "idx_asset_settings_loop",
        ),
        (
            "SELECT analysis, version FROM analysis_results WHERE blob_id = 1",
            "sqlite_autoindex_analysis_results_1",
        ),
    ] {
        let plan = crate::db::query_plan(&conn, sql);
        assert!(plan.contains(want), "{sql}\n{plan}");
    }
    // 検索の条件（docs/data-model.md §4）：items の並びの索引を読み、事実は部分索引から作った集合で引く
    let plan = crate::db::query_plan(
        &conn,
        "SELECT i.id FROM items i WHERE i.trashed_at IS NULL
           AND i.blob_id IN (SELECT f.blob_id FROM media_facts f WHERE f.alpha > 0)
         ORDER BY i.imported_at DESC, i.id DESC",
    );
    assert!(
        plan.contains("idx_media_facts_alpha") && !plan.contains("SCAN f"),
        "{plan}"
    );
    assert!(!plan.contains("CORRELATED"), "{plan}");
}

#[test]
fn tile_details_join_facts_and_settings_without_scanning() {
    let conn = crate::db::test_conn();
    let plan = crate::db::query_plan(
        &conn,
        "SELECT i.id, i.analysis_state, i.thumb_rev, f.alpha, coalesce(s.pixel_art, f.pixel_art), f.frame_count,
                f.has_loop OR s.loop_start IS NOT NULL
           FROM items i
           LEFT JOIN media_facts f ON f.blob_id = i.blob_id
           LEFT JOIN asset_settings s ON s.item_id = i.id
          WHERE i.id IN (1, 2, 3)",
    );
    assert!(!plan.contains("SCAN"), "{plan}");
}

#[test]
fn nothing_replaces_rows_of_items() {
    // REPLACE は行を消してから入れるので、子の行が CASCADE で消える（.claude/rules/database.md）
    let banned = concat!("REPLACE", " INTO ITEMS");
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in walkdir::WalkDir::new(&src) {
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(entry.path())
                .unwrap()
                .to_uppercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                !text.contains(banned),
                "{} に {banned}",
                entry.path().display()
            );
        }
    }
}

const V18: usize = 18;

/// 0018：固定の素材（`InputRole::Fixed`）の参照保護（M20 段 7）：`item_version_inputs.blob_id` 列と索引、
/// `edit_draft_blobs`・`edit_job_blobs` 表と索引を足す。既存の行・索引・トリガ・FTS は同じで、既存の `primary` 入力行は
/// `blob_id IS NULL`。下書きを消すと `edit_draft_blobs` が CASCADE で消え、参照中の台帳の行は FK で消せない。
#[test]
fn fixed_inputs_0018_adds_column_and_tables_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V18 - 1).unwrap();
    crate::db::testing::fill_v14(&conn);
    assert_eq!(MIGRATIONS[V18 - 1].name, "0018_fixed_inputs");
    assert_eq!(MIGRATIONS[V18 - 1].kind, Kind::Plain);
    let only = columns(&conn);
    let before = snapshot_cols(&conn, &only);
    migrate_until(&mut conn, V18).unwrap();
    let after = snapshot_cols(&conn, &only);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_edit_draft_blobs_blob",
            "index idx_edit_job_blobs_blob",
            "index idx_item_version_inputs_blob",
            "table edit_draft_blobs",
            "table edit_job_blobs",
        ]
    );
    assert!(violations(&conn).unwrap().is_empty());
    // 既存の primary 入力行は blob_id が NULL のまま
    assert_eq!(
        one::<i64>(
            &conn,
            "SELECT count(*) FROM item_version_inputs WHERE blob_id IS NOT NULL"
        ),
        0
    );
    // 外部キーの検査
    for (table, want) in [
        (
            "item_version_inputs",
            vec![
                "anchor_id → edit_anchors.id NO ACTION",
                "blob_id → blobs.id NO ACTION",
                "version_id → item_versions.id CASCADE",
            ],
        ),
        (
            "edit_draft_blobs",
            vec![
                "blob_id → blobs.id NO ACTION",
                "item_id → edit_drafts.item_id CASCADE",
            ],
        ),
        ("edit_job_blobs", vec!["blob_id → blobs.id NO ACTION"]),
    ] {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT f.\"from\" || ' → ' || f.\"table\" || '.' || f.\"to\" || ' ' || f.on_delete
                   FROM pragma_foreign_key_list('{table}') f ORDER BY f.\"from\""
            ))
            .unwrap();
        let fks: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(fks, want, "{table}");
    }
    // 新しい問い合わせがすべて索引で引くこと（EXPLAIN QUERY PLAN）
    for (sql, index) in [
        (
            "SELECT 1 FROM item_version_inputs WHERE blob_id = 1",
            "idx_item_version_inputs_blob",
        ),
        (
            "SELECT 1 FROM edit_draft_blobs WHERE blob_id = 1",
            "idx_edit_draft_blobs_blob",
        ),
        (
            "SELECT blob_id FROM edit_draft_blobs WHERE item_id = 4",
            "PRIMARY KEY",
        ),
        (
            "SELECT 1 FROM edit_job_blobs WHERE blob_id = 1",
            "idx_edit_job_blobs_blob",
        ),
        (
            "SELECT blob_id FROM edit_job_blobs WHERE job_id = 9",
            "PRIMARY KEY",
        ),
    ] {
        let plan = crate::db::query_plan(&conn, sql);
        assert!(plan.contains(index), "{sql}\n{plan}");
        assert!(!plan.contains("SCAN"), "{sql}\n{plan}");
    }
    // 下書きを消すと edit_draft_blobs が CASCADE で消える。参照中の台帳の行は直接消せない
    let blob_id: i64 = one(&conn, "SELECT id FROM blobs WHERE hash = x'04'");
    conn.execute(
        "INSERT INTO edit_draft_blobs (item_id, blob_id) VALUES (4, ?1)",
        [blob_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO edit_job_blobs (job_id, blob_id) VALUES (9, ?1)",
        [blob_id],
    )
    .unwrap();
    assert!(
        conn.execute("DELETE FROM blobs WHERE id = ?1", [blob_id])
            .is_err()
    );
    conn.execute("DELETE FROM edit_drafts WHERE item_id = 4", [])
        .unwrap();
    assert_eq!(
        one::<i64>(&conn, "SELECT count(*) FROM edit_draft_blobs"),
        0
    );
    conn.execute("DELETE FROM edit_job_blobs WHERE job_id = 9", [])
        .unwrap();
    assert_eq!(one::<i64>(&conn, "SELECT count(*) FROM edit_job_blobs"), 0);
    assert!(violations(&conn).unwrap().is_empty());
}

const V19: usize = 19;

/// 0019：ML 固定素材由来台帳 `edit_ml_assets` と構造指紋子表 `edit_ml_asset_keys`（M26 段 2・E91）：
/// 既存の行・索引・トリガ・FTS を一切壊さず、2 表・2 索引を Plain DDL で足す。
/// `edit_ml_assets.blob_id` は非一意かつ ON DELETE なし（REFERRERS 7 表目）、
/// `edit_ml_asset_keys.asset_id` は `edit_ml_assets(id)` へ CASCADE し、全ホットパスが索引検索になる。
#[test]
fn ml_assets_0019_adds_tables_indexes_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V19 - 1).unwrap();
    crate::db::testing::fill_v14(&conn);
    assert_eq!(MIGRATIONS[V19 - 1].name, "0019_ml_assets");
    assert_eq!(MIGRATIONS[V19 - 1].kind, Kind::Plain);
    let only = columns(&conn);
    let before = snapshot_cols(&conn, &only);
    migrate_until(&mut conn, V19).unwrap();
    let after = snapshot_cols(&conn, &only);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_edit_ml_asset_keys_key",
            "index idx_edit_ml_assets_blob",
            "index sqlite_autoindex_edit_ml_assets_1",
            "table edit_ml_asset_keys",
            "table edit_ml_assets",
        ]
    );
    assert!(violations(&conn).unwrap().is_empty());
    // 外部キーの検査
    for (table, want) in [
        ("edit_ml_assets", vec!["blob_id → blobs.id NO ACTION"]),
        (
            "edit_ml_asset_keys",
            vec!["asset_id → edit_ml_assets.id CASCADE"],
        ),
    ] {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT f.\"from\" || ' → ' || f.\"table\" || '.' || f.\"to\" || ' ' || f.on_delete
                   FROM pragma_foreign_key_list('{table}') f ORDER BY f.\"from\""
            ))
            .unwrap();
        let fks: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(fks, want, "{table}");
    }
    // 新規問い合わせがすべて索引検索であること（EXPLAIN QUERY PLAN）
    for (sql, index) in [
        (
            "SELECT id, blob_id FROM edit_ml_assets
              WHERE input_digest = x'01' AND generator = 'vision.foreground/1' AND params_json = '{}'",
            "sqlite_autoindex_edit_ml_assets_1",
        ),
        (
            "SELECT 1 FROM edit_ml_assets WHERE blob_id = 1",
            "idx_edit_ml_assets_blob",
        ),
        (
            "SELECT asset_id FROM edit_ml_asset_keys WHERE input_key = x'01'",
            "idx_edit_ml_asset_keys_key",
        ),
        (
            "SELECT input_key FROM edit_ml_asset_keys WHERE asset_id = 1",
            "PRIMARY KEY",
        ),
    ] {
        let plan = crate::db::query_plan(&conn, sql);
        assert!(plan.contains(index), "{sql}\n{plan}");
        assert!(!plan.contains("SCAN"), "{sql}\n{plan}");
    }
    // blob_id 非一意（異入力から同一マスク PNG）、参照中 blobs 削除不可、親削除で子表 CASCADE 掃除
    let blob_id: i64 = one(&conn, "SELECT id FROM blobs WHERE hash = x'04'");
    conn.execute(
        "INSERT INTO edit_ml_assets (blob_id, generator, params_json, input_digest, os_version, compute_device, created_at)
         VALUES (?1, 'vision.foreground/1', '{}', x'11', 'macOS 26', 'Apple Vision', 1)",
        [blob_id],
    )
    .unwrap();
    let asset_a = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO edit_ml_assets (blob_id, generator, params_json, input_digest, os_version, compute_device, created_at)
         VALUES (?1, 'vision.person/1', '{}', x'22', 'macOS 26', 'Apple Vision', 2)",
        [blob_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO edit_ml_asset_keys (asset_id, input_key) VALUES (?1, x'aa'), (?1, x'bb')",
        [asset_a],
    )
    .unwrap();
    // UNIQUE(input_digest, generator, params_json) 重複拒否
    assert!(
        conn.execute(
            "INSERT INTO edit_ml_assets (blob_id, generator, params_json, input_digest, os_version, compute_device, created_at)
             VALUES (?1, 'vision.foreground/1', '{}', x'11', 'macOS 26', 'Apple Vision', 3)",
            [blob_id],
        )
        .is_err()
    );
    assert!(
        conn.execute("DELETE FROM blobs WHERE id = ?1", [blob_id])
            .is_err()
    );
    conn.execute("DELETE FROM edit_ml_assets WHERE id = ?1", [asset_a])
        .unwrap();
    assert_eq!(
        one::<i64>(&conn, "SELECT count(*) FROM edit_ml_asset_keys"),
        0
    );
    conn.execute("DELETE FROM edit_ml_assets", []).unwrap();
    assert!(violations(&conn).unwrap().is_empty());
}

const V20: usize = 20;

/// 0020：プロジェクト同期所有権リンク `project_sync_links`（M31a・ADR-284）：
/// 既存の行・索引・トリガ・FTS を一切壊さず、1 表・2 索引（＋UNIQUE 自動索引）を Plain DDL で足す。
/// `project_id → projects.id CASCADE`・`item_id → items.id CASCADE`、`ownership` CHECK、
/// `UNIQUE(project_id, rel_path)`、および全クエリの索引検索を確認する。
#[test]
fn project_sync_links_0020_adds_table_indexes_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V20 - 1).unwrap();
    crate::db::testing::fill_v14(&conn);
    assert_eq!(MIGRATIONS[V20 - 1].name, "0020_project_sync_links");
    assert_eq!(MIGRATIONS[V20 - 1].kind, Kind::Plain);
    let only = columns(&conn);
    let before = snapshot_cols(&conn, &only);
    migrate_until(&mut conn, V20).unwrap();
    let after = snapshot_cols(&conn, &only);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_project_sync_links_item",
            "index idx_project_sync_links_project",
            "index sqlite_autoindex_project_sync_links_1",
            "table project_sync_links",
        ]
    );
    assert!(violations(&conn).unwrap().is_empty());

    // 外部キーの検査
    let mut stmt = conn
        .prepare(
            "SELECT f.\"from\" || ' → ' || f.\"table\" || '.' || f.\"to\" || ' ' || f.on_delete
               FROM pragma_foreign_key_list('project_sync_links') f ORDER BY f.\"from\"",
        )
        .unwrap();
    let fks: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        fks,
        vec![
            "item_id → items.id CASCADE",
            "project_id → projects.id CASCADE",
        ]
    );

    // 新規問い合わせがすべて索引検索であること（EXPLAIN QUERY PLAN）
    for (sql, index) in [
        (
            "SELECT id, rel_path, item_id FROM project_sync_links WHERE project_id = 1",
            "project_sync_links",
        ),
        (
            "SELECT id FROM project_sync_links WHERE project_id = 1 AND rel_path = 'a.png'",
            "sqlite_autoindex_project_sync_links_1",
        ),
        (
            "SELECT COUNT(DISTINCT project_id) FROM project_sync_links WHERE item_id = 1",
            "idx_project_sync_links_item",
        ),
    ] {
        let plan = crate::db::query_plan(&conn, sql);
        assert!(plan.contains(index), "{sql}\n{plan}");
        assert!(!plan.contains("SCAN"), "{sql}\n{plan}");
    }

    // ownership CHECK・UNIQUE(project_id, rel_path)・projects/items CASCADE の検査
    conn.execute(
        "INSERT INTO projects (name, root, engine, settings, pos, missing, created_at, updated_at)
         VALUES ('Game', '/tmp/m31a-game', 'godot', '{}', 1.0, 0, 1, 1)",
        [],
    )
    .unwrap();
    let proj_id = conn.last_insert_rowid();
    let item_id: i64 = one(&conn, "SELECT id FROM items LIMIT 1");
    let h = vec![0x11u8; 32];
    // 不正 ownership は拒否
    assert!(
        conn.execute(
            "INSERT INTO project_sync_links
             (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext, source_hash_at_sync, created_at, updated_at)
             VALUES (?1, 'sprites/hero.png', ?2, 'invalid', ?3, 'png', ?3, 1, 1)",
            rusqlite::params![proj_id, item_id, h],
        )
        .is_err()
    );
    conn.execute(
        "INSERT INTO project_sync_links
         (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext, source_hash_at_sync, created_at, updated_at)
         VALUES (?1, 'sprites/hero.png', ?2, 'export', ?3, 'png', ?3, 1, 1)",
        rusqlite::params![proj_id, item_id, h],
    )
    .unwrap();
    // UNIQUE(project_id, rel_path) 重複拒否
    assert!(
        conn.execute(
            "INSERT INTO project_sync_links
             (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext, source_hash_at_sync, created_at, updated_at)
             VALUES (?1, 'sprites/hero.png', ?2, 'adopted', ?3, 'png', ?3, 2, 2)",
            rusqlite::params![proj_id, item_id, h],
        )
        .is_err()
    );
    // プロジェクト削除で CASCADE
    conn.execute("DELETE FROM projects WHERE id = ?1", [proj_id])
        .unwrap();
    assert_eq!(
        one::<i64>(&conn, "SELECT count(*) FROM project_sync_links"),
        0
    );
    assert!(violations(&conn).unwrap().is_empty());
}

const V21: usize = 21;

/// 0021：知覚ハッシュ表 `blob_phashes`・却下ペア表 `near_dup_dismissed`・`jobs_kind` の `'phash'` 拡張（M30・ADR-285）。
#[test]
fn perceptual_hashes_0021_adds_tables_and_widens_jobs_kind() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V21 - 1).unwrap();
    crate::db::testing::fill_v14(&conn);
    assert_eq!(MIGRATIONS[V21 - 1].name, "0021_perceptual_hashes");
    assert_eq!(MIGRATIONS[V21 - 1].kind, Kind::Plain);
    let err = |conn: &Connection, kind: &str| {
        conn.execute(
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES (?1, 'queued', '{}', 1)",
            [kind],
        )
        .unwrap_err()
        .to_string()
    };
    assert!(
        err(&conn, "phash").contains("jobs_kind"),
        "適用する前は拒否する"
    );

    let only = columns(&conn);
    let before = snapshot_cols(&conn, &only);
    migrate_until(&mut conn, V21).unwrap();
    let after = snapshot_cols(&conn, &only);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_near_dup_dismissed_b",
            "index sqlite_autoindex_near_dup_dismissed_1",
            "table blob_phashes",
            "table near_dup_dismissed",
        ]
    );
    assert!(violations(&conn).unwrap().is_empty());

    // 13 種すべての jobs_kind を受け付け、未知の値は jobs_kind CHECK で拒否する
    for kind in [
        "import",
        "thumbnail",
        "proxy",
        "download",
        "capture",
        "export",
        "analyze",
        "edit",
        "gc",
        "batch",
        "project",
        "retire",
        "phash",
    ] {
        conn.execute(
            "INSERT INTO jobs (kind, state, input_json, created_at) VALUES (?1, 'queued', '{}', 1)",
            [kind],
        )
        .unwrap();
    }
    assert!(err(&conn, "unknown").contains("jobs_kind"));

    // blobs(id) ON DELETE CASCADE と near_dup_dismissed_order CHECK (blob_a < blob_b)
    // 既存の items/media_facts から参照されない専用 blob を 2 件挿入して検証する
    let ha = vec![0xAAu8; 32];
    let hb = vec![0xBBu8; 32];
    conn.execute(
        "INSERT INTO blobs (hash, ext, size_bytes, created_at) VALUES (?1, 'png', 10, 1)",
        [&ha],
    )
    .unwrap();
    let ba = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO blobs (hash, ext, size_bytes, created_at) VALUES (?1, 'png', 10, 1)",
        [&hb],
    )
    .unwrap();
    let bb = conn.last_insert_rowid();
    assert!(ba < bb);
    conn.execute(
        "INSERT INTO blob_phashes (blob_id, algo_ver, thumb_gen, dhash64, phash64, alpha_hash64, luma_var, flags, computed_at)
         VALUES (?1, 1, 'rev0:png:1:1', 1, 2, 3, 0.1, 0, 1)",
        [ba],
    )
    .unwrap();
    // 逆順は CHECK 制約で拒否
    assert!(
        conn.execute(
            "INSERT INTO near_dup_dismissed (blob_a, blob_b, dismissed_at) VALUES (?1, ?2, 1)",
            [bb, ba],
        )
        .is_err()
    );
    conn.execute(
        "INSERT INTO near_dup_dismissed (blob_a, blob_b, dismissed_at) VALUES (?1, ?2, 1)",
        [ba, bb],
    )
    .unwrap();
    // 親 blob 削除で両方とも CASCADE される
    conn.execute("DELETE FROM blobs WHERE id = ?1", [ba])
        .unwrap();
    assert_eq!(
        one::<i64>(
            &conn,
            &format!("SELECT count(*) FROM blob_phashes WHERE blob_id = {ba}")
        ),
        0
    );
    assert_eq!(
        one::<i64>(&conn, "SELECT count(*) FROM near_dup_dismissed"),
        0
    );
    assert!(violations(&conn).unwrap().is_empty());
}

const V22: usize = 22;

/// 0022：プロジェクト原子的再同期の事前インテント表 `project_sync_intents`（M31b・ADR-286）。
/// 既存の行・索引・トリガ・FTS を一切壊さず、1 表・1 索引（＋UNIQUE 自動索引）を Plain DDL で足す。
/// `project_id → projects.id CASCADE`・`link_id → project_sync_links.id CASCADE`・`item_id → items.id CASCADE`、
/// `UNIQUE(project_id, rel_path)`、および索引検索を確認する。
#[test]
fn project_sync_intents_0022_adds_table_index_and_keeps_everything_else() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V22 - 1).unwrap();
    crate::db::testing::fill_v14(&conn);
    assert_eq!(MIGRATIONS[V22 - 1].name, "0022_project_sync_intents");
    assert_eq!(MIGRATIONS[V22 - 1].kind, Kind::Plain);

    let only = columns(&conn);
    let before = snapshot_cols(&conn, &only);
    migrate_until(&mut conn, V22).unwrap();
    let after = snapshot_cols(&conn, &only);
    for (key, value) in &before {
        assert_eq!(after.get(key), Some(value), "{key} が変わった");
    }
    let added: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert_eq!(
        added,
        vec![
            "index idx_project_sync_intents_project",
            "index sqlite_autoindex_project_sync_intents_1",
            "table project_sync_intents",
        ]
    );
    assert!(violations(&conn).unwrap().is_empty());

    // 外部キーの検査（blobs への FK はないため ledger::REFERRERS 不変）
    let mut stmt = conn
        .prepare(
            "SELECT f.\"from\" || ' → ' || f.\"table\" || '.' || f.\"to\" || ' ' || f.on_delete
               FROM pragma_foreign_key_list('project_sync_intents') f ORDER BY f.\"from\"",
        )
        .unwrap();
    let fks: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        fks,
        vec![
            "item_id → items.id CASCADE",
            "link_id → project_sync_links.id CASCADE",
            "project_id → projects.id CASCADE",
        ]
    );

    // 索引検索の確認
    for (sql, index) in [
        (
            "SELECT id, rel_path, temp_name FROM project_sync_intents WHERE project_id = 1",
            "project_sync_intents",
        ),
        (
            "SELECT id FROM project_sync_intents WHERE project_id = 1 AND rel_path = 'a.png'",
            "sqlite_autoindex_project_sync_intents_1",
        ),
    ] {
        let plan = crate::db::query_plan(&conn, sql);
        assert!(plan.contains(index), "{sql}\n{plan}");
        assert!(!plan.contains("SCAN"), "{sql}\n{plan}");
    }

    // UNIQUE(project_id, rel_path) 重複拒否と project_sync_links 削除時の CASCADE
    conn.execute(
        "INSERT INTO projects (name, root, engine, settings, pos, missing, created_at, updated_at)
         VALUES ('Game', '/tmp/m31b-game', 'godot', '{}', 1.0, 0, 1, 1)",
        [],
    )
    .unwrap();
    let proj_id = conn.last_insert_rowid();
    let item_id: i64 = one(&conn, "SELECT id FROM items LIMIT 1");
    let h1 = vec![0x11u8; 32];
    let h2 = vec![0x22u8; 32];
    conn.execute(
        "INSERT INTO project_sync_links
         (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext, source_hash_at_sync, created_at, updated_at)
         VALUES (?1, 'sprites/hero.png', ?2, 'export', ?3, 'png', ?3, 1, 1)",
        rusqlite::params![proj_id, item_id, h1],
    )
    .unwrap();
    let link_id = conn.last_insert_rowid();

    // 'staging' は new_expected_dest_hash / new_source_hash NULL 可、'committing' は非 NULL 必須、不正 phase は CHECK 拒否
    conn.execute(
        "INSERT INTO project_sync_intents
         (project_id, link_id, rel_path, expected_root, item_id, phase, job_id, prev_expected_dest_hash, new_expected_dest_hash, new_source_hash, temp_name, created_at)
         VALUES (?1, ?2, 'sprites/hero.png', '/tmp/m31b-game', ?3, 'staging', 77, ?4, NULL, NULL, '.kura-sync-1.part', 10)",
        rusqlite::params![proj_id, link_id, item_id, h1],
    )
    .unwrap();
    // UNIQUE(project_id, rel_path) 重複拒否
    assert!(
        conn.execute(
            "INSERT INTO project_sync_intents
             (project_id, link_id, rel_path, expected_root, item_id, phase, job_id, prev_expected_dest_hash, new_expected_dest_hash, new_source_hash, temp_name, created_at)
             VALUES (?1, ?2, 'sprites/hero.png', '/tmp/m31b-game', ?3, 'committing', 77, ?4, ?5, ?5, '.kura-sync-2.part', 11)",
            rusqlite::params![proj_id, link_id, item_id, h1, h2],
        )
        .is_err()
    );
    // 'committing' に遷移するとき NULL ハッシュは CHECK 制約で拒否
    assert!(
        conn.execute(
            "UPDATE project_sync_intents SET phase = 'committing' WHERE project_id = ?1 AND rel_path = 'sprites/hero.png'",
            [proj_id],
        )
        .is_err()
    );
    // 不正な phase 値は CHECK 制約で拒否
    assert!(
        conn.execute(
            "UPDATE project_sync_intents SET phase = 'invalid' WHERE project_id = ?1 AND rel_path = 'sprites/hero.png'",
            [proj_id],
        )
        .is_err()
    );
    // 正しい 'committing' 遷移は成功する
    conn.execute(
        "UPDATE project_sync_intents
            SET phase = 'committing', new_expected_dest_hash = ?2, new_source_hash = ?2
          WHERE project_id = ?1 AND rel_path = 'sprites/hero.png'",
        rusqlite::params![proj_id, h2],
    )
    .unwrap();
    conn.execute("DELETE FROM project_sync_links WHERE id = ?1", [link_id])
        .unwrap();
    assert_eq!(
        one::<i64>(&conn, "SELECT count(*) FROM project_sync_intents"),
        0
    );
    assert!(violations(&conn).unwrap().is_empty());
}

// ===== 0023（Plain）：ML バッチレシピ拡張（RECIPE_SCHEMA 2）と行スコープ固定素材ピン（M32a） =====

const V23: usize = 23;

#[test]
fn recipe_ml_inputs_and_row_scoped_job_blobs_preserve_existing_rows() {
    let mut conn = filled_v6();
    migrate_until(&mut conn, V23 - 1).unwrap();
    crate::db::testing::fill_v14(&conn);
    conn.execute_batch(
        "INSERT INTO edit_job_blobs (job_id, blob_id)
           SELECT 9, id FROM blobs WHERE hash = x'04';",
    )
    .unwrap();
    assert_eq!(MIGRATIONS[V23 - 1].name, "0023_recipe_ml_inputs");
    assert_eq!(MIGRATIONS[V23 - 1].kind, Kind::Plain);

    let before_recipes: (i64, String) = conn
        .query_row("SELECT id, name FROM edit_recipes WHERE id = 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    let before_blob_id: i64 = one(&conn, "SELECT blob_id FROM edit_job_blobs WHERE job_id = 9");

    migrate_until(&mut conn, V23).unwrap();
    assert!(violations(&conn).unwrap().is_empty());

    // 既存 edit_recipes 行は維持され、ml_inputs / pre_steps は NULL
    let recipe_row: (i64, String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT id, name, ml_inputs, pre_steps FROM edit_recipes WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(recipe_row, (before_recipes.0, before_recipes.1, None, None));

    // 既存 edit_job_blobs 行は row_ord = -1 へ移行される
    let job_blob_row: (i64, i64, i64) = conn
        .query_row(
            "SELECT job_id, row_ord, blob_id FROM edit_job_blobs WHERE job_id = 9",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(job_blob_row, (9, -1, before_blob_id));

    // 行スコープ複合 PK (job_id, row_ord, blob_id)：同一 (job_id, blob_id) を別 row_ord に同時保持できる
    conn.execute(
        "INSERT INTO edit_job_blobs (job_id, row_ord, blob_id) VALUES (10, 0, ?1), (10, 1, ?1)",
        [before_blob_id],
    )
    .unwrap();
    assert!(
        conn.execute(
            "INSERT INTO edit_job_blobs (job_id, row_ord, blob_id) VALUES (10, 0, ?1)",
            [before_blob_id],
        )
        .is_err(),
        "同一 (job_id, row_ord, blob_id) の重複は拒否"
    );
    // row_ord = 0 の削除は row_ord = 1 に影響しない
    conn.execute(
        "DELETE FROM edit_job_blobs WHERE job_id = 10 AND row_ord = 0",
        [],
    )
    .unwrap();
    let remaining: Vec<(i64, i64)> = conn
        .prepare("SELECT row_ord, blob_id FROM edit_job_blobs WHERE job_id = 10 ORDER BY row_ord")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(remaining, vec![(1, before_blob_id)]);

    // 逆引き索引 idx_edit_job_blobs_blob が使われる
    let plan = crate::db::query_plan(&conn, "SELECT job_id FROM edit_job_blobs WHERE blob_id = 1");
    assert!(plan.contains("idx_edit_job_blobs_blob"), "{plan}");
    assert!(!plan.contains("SCAN"), "{plan}");
}
