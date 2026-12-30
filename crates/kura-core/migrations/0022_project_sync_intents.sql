-- 0022（Plain）：プロジェクト原子的再同期の事前インテント（M31b。docs/data-model.md §3・§4、ADR-286）。
-- 原子的置換（renameat）の直前に書き出し予定と一時ファイル名を永続記録し、置換前後でクラッシュしても
-- 次回起動時の reconcile_sync_intents で孤立 .part の掃除と project_sync_links の整合復旧を行う。
-- projects(id) / project_sync_links(id) / items(id) 削除時は ON DELETE CASCADE で自動整理され、
-- blobs 台帳は直接参照しないため ledger::REFERRERS は 7 系統のまま不変。
-- 新しい表と索引だけなので Plain。適用後は編集しない。

CREATE TABLE project_sync_intents (
  id                      INTEGER PRIMARY KEY,
  project_id              INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  link_id                 INTEGER NOT NULL REFERENCES project_sync_links(id) ON DELETE CASCADE,
  rel_path                TEXT    NOT NULL,
  item_id                 INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  prev_expected_dest_hash BLOB    NOT NULL,
  new_expected_dest_hash  BLOB    NOT NULL,
  new_source_hash         BLOB    NOT NULL,
  temp_name               TEXT    NOT NULL,
  created_at              INTEGER NOT NULL,
  UNIQUE(project_id, rel_path)
);

CREATE INDEX idx_project_sync_intents_project ON project_sync_intents(project_id);
