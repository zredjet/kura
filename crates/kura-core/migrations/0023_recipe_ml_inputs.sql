-- 0023（Plain）：ML バッチレシピ拡張（RECIPE_SCHEMA 2）と行スコープ固定素材ピン（M32a。
-- docs/data-model.md §3・§4、docs/editing.md §4.3・§26、ADR-287）。
-- 1. edit_recipes に NULL 許容の ml_inputs TEXT / pre_steps TEXT 列を追加する（既存行は NULL のまま、表の書き換えなし）。
-- 2. edit_job_blobs に行識別子 row_ord（単発保存ジョブは既定 -1、一括加工ジョブは batch_items.ord >= 0）を足して
--    PRIMARY KEY (job_id, row_ord, blob_id) とする。行 k のコミット時に行 k+1 の実体化 ML ブロブピンを
--    誤って解放しないための行スコープ所有権。blobs 台帳への参照元表は edit_job_blobs のままのため
--    library::ledger::REFERRERS は 7 系統で不変。
-- 適用後は編集しない。

ALTER TABLE edit_recipes ADD COLUMN ml_inputs TEXT;
ALTER TABLE edit_recipes ADD COLUMN pre_steps TEXT;

CREATE TABLE edit_job_blobs_new (
  job_id  INTEGER NOT NULL,
  row_ord INTEGER NOT NULL DEFAULT -1,
  blob_id INTEGER NOT NULL REFERENCES blobs(id),
  PRIMARY KEY (job_id, row_ord, blob_id)
) WITHOUT ROWID;

INSERT INTO edit_job_blobs_new (job_id, row_ord, blob_id)
  SELECT job_id, -1, blob_id FROM edit_job_blobs;

DROP TABLE edit_job_blobs;
ALTER TABLE edit_job_blobs_new RENAME TO edit_job_blobs;
CREATE INDEX idx_edit_job_blobs_blob ON edit_job_blobs(blob_id);
