-- 0020（Plain）：プロジェクト同期所有権の永続リンク（M31a。docs/data-model.md §3・§4、ADR-284）。
-- 照らし直しで消える project_files やハッシュ一致のみとは分離し、Kura が書き出したファイル（ownership = 'export'）と
-- 利用者が明示的に採用したファイル（ownership = 'adopted'）の同期所有権を永続管理する。
-- プロジェクト・アイテム削除時は ON DELETE CASCADE で自動整理され、blobs 台帳は直接参照しない。
-- 新しい表と索引だけなので Plain。適用後は編集しない。

CREATE TABLE project_sync_links (
  id                    INTEGER PRIMARY KEY,
  project_id            INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  rel_path              TEXT    NOT NULL,
  item_id               INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  ownership             TEXT    NOT NULL CONSTRAINT project_sync_links_ownership CHECK (ownership IN ('export', 'adopted')),
  expected_dest_hash    BLOB    NOT NULL,
  dest_ext              TEXT    NOT NULL,
  convert_settings_json TEXT,
  source_hash_at_sync   BLOB    NOT NULL,
  missing_since         INTEGER,
  created_at            INTEGER NOT NULL,
  updated_at            INTEGER NOT NULL,
  UNIQUE(project_id, rel_path)
);

CREATE INDEX idx_project_sync_links_project ON project_sync_links(project_id);
CREATE INDEX idx_project_sync_links_item ON project_sync_links(item_id);
