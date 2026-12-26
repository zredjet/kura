-- 0019: 機械学習で生成した固定素材の由来台帳と構造指紋子表（M26 段 2。docs/editing.md §26.3、docs/data-model.md §3・§4）。
-- 異入力から同一マスク PNG（同一 blob_id）が生成されうるため blob_id は非一意とし、キャッシュ再利用キー
-- (input_digest, generator, params_json) を UNIQUE とする。同一 input_digest に複数の構造指紋 input_key
-- （別レイヤー・別文書）がキャッシュヒットしても互いに stale 化しないよう、構造指紋は edit_ml_asset_keys 子表へ
-- 多対一分離する。edit_ml_assets.blob_id は library::ledger::REFERRERS の 7 表目として台帳保護する。

CREATE TABLE edit_ml_assets (
  id             INTEGER PRIMARY KEY,
  blob_id        INTEGER NOT NULL REFERENCES blobs(id),
  generator      TEXT    NOT NULL,
  params_json    TEXT    NOT NULL,
  input_digest   BLOB    NOT NULL,
  os_version     TEXT    NOT NULL,
  compute_device TEXT    NOT NULL,
  created_at     INTEGER NOT NULL,
  UNIQUE (input_digest, generator, params_json)
);

CREATE INDEX idx_edit_ml_assets_blob ON edit_ml_assets(blob_id);

CREATE TABLE edit_ml_asset_keys (
  asset_id  INTEGER NOT NULL REFERENCES edit_ml_assets(id) ON DELETE CASCADE,
  input_key BLOB    NOT NULL,
  PRIMARY KEY (asset_id, input_key)
) WITHOUT ROWID;

CREATE INDEX idx_edit_ml_asset_keys_key ON edit_ml_asset_keys(input_key, asset_id);
