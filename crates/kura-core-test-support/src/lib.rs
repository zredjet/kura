//! `kura-core` 公開 API 上に構築するテスト支援クレート（ADR-301）。
//!
//! `kura-editor-runtime` の `[dev-dependencies]` 専用。`kura-core` 自身の `[dev-dependencies]` や
//! 本番クレートの `[dependencies]` には絶対に追加しない（R6 ラチェットで強制）。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod env;
pub mod fake_backend;
pub mod fake_engine;
pub mod fake_tools;

pub use env::{
    DAY, EditTestEnv, TestClock, WAIT, add_audio, add_item, assert_consistent, assert_done,
    base_of, count, create_test_library, doc, files, flip, hash_of, head, insert_anchor_row,
    insert_item, install_fake_ready_model, one, render_png, render_value_png, result_of, sprite,
    staged, states, versions_of,
};
pub use fake_backend::FakeBackend;
pub use fake_engine::FakeEngineFactory;
pub use fake_tools::{FakeTools, script, sq, warm};

#[cfg(test)]
mod tests {
    use kura_core::library::Library;

    use super::{count, create_test_library};

    #[test]
    fn create_test_library_matches_fresh_library_create_and_reopens_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = Library::create(&dir.path().join("fresh")).unwrap();
        let cloned_a = create_test_library(&dir.path().join("cloned_a"));
        let cloned_b = create_test_library(&dir.path().join("cloned_b"));

        let schema_of = |lib: &Library| -> Vec<(String, String, Option<String>)> {
            lib.db()
                .read(|c| {
                    let mut stmt =
                        c.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?;
                    let rows = stmt
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    Ok(rows)
                })
                .unwrap()
        };
        assert_eq!(schema_of(&cloned_a), schema_of(&fresh));

        // writer PRAGMA（WAL + foreign_keys）と独立書き込み確認
        let (mode, fk) = cloned_a
            .db()
            .write(|tx| {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES ('tpl', '\"ok\"')",
                    [],
                )?;
                let mode: String = tx.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
                let fk: i64 = tx.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
                Ok((mode, fk))
            })
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
        assert_eq!(fk, 1);
        assert_eq!(count(&cloned_a, "SELECT count(*) FROM settings"), 1);
        assert_eq!(count(&cloned_b, "SELECT count(*) FROM settings"), 0);

        // クローズ後の再オープンとデータ永続化、および DB パーミッション 0600 維持
        let path_a = cloned_a.layout().root().to_path_buf();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(cloned_a.layout().db_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        drop(cloned_a);
        let reopened = Library::open(&path_a).unwrap();
        assert_eq!(count(&reopened, "SELECT count(*) FROM settings"), 1);

        // 同一パスへの重複作成は原子的 create_dir で拒否される
        let dup_path = path_a.clone();
        assert!(std::panic::catch_unwind(move || create_test_library(&dup_path)).is_err());
    }
}
