-- 0021（Plain）：知覚ハッシュによる類似画像検出（M30。docs/data-model.md §3・§4、ADR-285）。
-- `blob_phashes` と `near_dup_dismissed` はどちらも `blobs(id) ON DELETE CASCADE` で参照するため、
-- `ledger::REFERRERS` には加えず、孤立 blob 解放時に自動整理される。
-- `jobs_kind` 名前付き CHECK 制約に `'phash'` を追加する（既存 12 種は完全維持、表の作り直しなし）。
-- 適用後は編集しない。

CREATE TABLE blob_phashes (
  blob_id      INTEGER PRIMARY KEY REFERENCES blobs(id) ON DELETE CASCADE,
  algo_ver     INTEGER NOT NULL,
  thumb_gen    TEXT    NOT NULL,
  dhash64      INTEGER NOT NULL,
  phash64      INTEGER NOT NULL,
  alpha_hash64 INTEGER NOT NULL,
  luma_var     REAL    NOT NULL,
  flags        INTEGER NOT NULL,
  computed_at  INTEGER NOT NULL
);

CREATE TABLE near_dup_dismissed (
  blob_a       INTEGER NOT NULL REFERENCES blobs(id) ON DELETE CASCADE,
  blob_b       INTEGER NOT NULL REFERENCES blobs(id) ON DELETE CASCADE,
  dismissed_at INTEGER NOT NULL,
  PRIMARY KEY (blob_a, blob_b),
  CONSTRAINT near_dup_dismissed_order CHECK (blob_a < blob_b)
);

CREATE INDEX idx_near_dup_dismissed_b ON near_dup_dismissed(blob_b);

ALTER TABLE jobs DROP CONSTRAINT jobs_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_kind
  CHECK (kind IN ('import','thumbnail','proxy','download','capture','export','analyze','edit','gc','batch','project','retire','phash'));
