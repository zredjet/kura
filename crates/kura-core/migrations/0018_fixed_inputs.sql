-- 0018: 固定の素材（InputRole::Fixed）の参照保護（M20 段 7。docs/editing.md §20.7、docs/data-model.md §3・§4）。
-- 版の入力 item_version_inputs に台帳 blobs(id) への外部キー blob_id を足し（既存行はすべて primary なので NULL のまま。
-- 10 万件でも表の書き換えなし）、未保存の下書き edit_draft_blobs と保存ジョブ edit_job_blobs を足す。
-- 3 表すべてを library::ledger::REFERRERS に登録し、参照が残っている固定素材ブロブが消えないようにする。

ALTER TABLE item_version_inputs ADD COLUMN blob_id INTEGER REFERENCES blobs(id);
CREATE INDEX idx_item_version_inputs_blob ON item_version_inputs(blob_id);

CREATE TABLE edit_draft_blobs (
  item_id INTEGER NOT NULL REFERENCES edit_drafts(item_id) ON DELETE CASCADE,
  blob_id INTEGER NOT NULL REFERENCES blobs(id),
  PRIMARY KEY (item_id, blob_id)
) WITHOUT ROWID;

CREATE INDEX idx_edit_draft_blobs_blob ON edit_draft_blobs(blob_id);

CREATE TABLE edit_job_blobs (
  job_id  INTEGER NOT NULL,
  blob_id INTEGER NOT NULL REFERENCES blobs(id),
  PRIMARY KEY (job_id, blob_id)
) WITHOUT ROWID;

CREATE INDEX idx_edit_job_blobs_blob ON edit_job_blobs(blob_id);
