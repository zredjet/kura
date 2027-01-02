---
paths:
  - "crates/kura-core/src/db/**"
  - "crates/kura-core/migrations/**"
  - "crates/kura-core/src/library/ledger.rs"
---

# データベースのルール

- スキーマの基準正本は `docs/data-model.md`（R9 追記禁止）、新規スキーマ変更の追記先は `docs/current/data-model-addendum.md`。変更するときは同じ作業で `docs/current/data-model-addendum.md` を更新する。
- スキーマ変更は `crates/kura-core/migrations/NNNN_説明.sql` を新規追加する。適用済みのファイルは絶対に編集しない。
- 接続時の PRAGMA：`journal_mode=WAL`、`synchronous=NORMAL`、`foreign_keys=ON`、`temp_store=MEMORY`、`mmap_size=268435456`、`cache_size=-65536`。
- 書き込みは単一ライタースレッドに集約する。読み取りは読み取り専用接続のプールから。
- 大量挿入は 500 件程度ずつトランザクションにまとめる。
- 新しいクエリを足したら、テストで `EXPLAIN QUERY PLAN` を確認し、全件スキャン（`SCAN items`）になっていないか見る。
  一度きりの全件の走査（起動時の指紋で pending・stale に戻す UPDATE など）は、テストに例外として理由を書く（今の例外：
  サムネイルの `thumbs.plan` の `plan_updates_scan_items_only_when_the_plan_changes`、解析の `analysis.plan`（種類と、扱いの変わった
  形式。決定 15）・`analysis.decoders` と
  投影の作り直し（`analysis.reproject` のフラグがあるときだけ）・一度きりの解き直し（`analysis.retry` のバージョンが上がったときだけ。`retry_once`）の
  `sync_plan_reset_is_a_one_time_full_scan`、利用者が設定の
  「いま確認する」を押したときだけ走る `items.blob_id` の確認と、GC が残したバージョン（kept）の数え上げの
  `full_check_repairs_blob_ids_and_startup_leaves_them`、GC のジョブが部品のフラグか削除待ちの候補があるときだけ走る文書の部品の片付けの
  出発点（`edit_objects` の走査。`sweep_parts_keeps_reachable_parts_and_removes_orphans`）と、参照されないアンカーの確認（元 × 読み方の
  設定ごとの小さな `edit_anchors` の走査。`unreferenced_anchors_use_the_input_index`）、退役するリーダーの移し替えのジョブ（M16 段 5）が
  移し終えたフラグ `edit.retired` が今の退役の識別子の一覧と同じになるまでの一度きりに走る、バージョンの入力の全件の走査（主キーの範囲で引き、記録の
  識別子は行ごとに `json_extract` で見る。`target_queries_use_the_primary_key`）。docs/data-model.md §4）。
  起動ごと・ジョブごとに走る問い合わせを例外にしない（フラグや指紋で、変わったときだけ走らせる）。ただし、行が実行中の処理の数しか
  ない小さな表は索引を持たずに走査してよい（今の例外：台帳の予告 `ledger_pending`［開くときの照合と `job_id` での削除。
  `announcements_are_cleared_by_job`］、進行中・期限内失敗保存ジョブの固定素材保護 `edit_job_blobs`［`gc::due`・`expired_job_blobs` は
  `edit_job_blobs` のみ走査し `jobs`・`blobs` は整数主キーで引く。`job_blobs_queries_search_jobs_and_blobs_by_primary_key`］。
  docs/data-model.md §4「保存とバージョン（M12）」）。
- 10 万件のダミーデータ（`kura-devtools seed`）で、タグ 3 つの AND 検索が 50ms 以内であることを保つ。

## 表を作り直すとき（docs/data-model.md §5）

- **ほかの表から外部キーで参照される表**（`items`・`blobs`・`folders`・`tags`・`units`・`playlists` など）を作り直すマイグレーションは
  `Kind::Rebuild` にする。runner がトランザクションの外で `foreign_keys` を切り、1 つのトランザクションで適用し、
  `PRAGMA foreign_key_check` に新しい違反がないことを確認してからコミットする。`Plain` のまま DROP すると、
  `ON DELETE CASCADE` で子の行が消える（トランザクションの中の `PRAGMA foreign_keys = OFF` は効かない）。
- 作り直しの手順は「新しい表を作る → 移す → 古い表を DROP → 新しい表を元の名前に RENAME」。古い表を先に改名しない
  （子の `REFERENCES` が改名後の名前を指したまま残る）。消えた索引・トリガ（FTS のトリガを含む）は同じファイルで作り直す。
- 参照されない表（`jobs` など）は `Plain` の作り直しでよい。`plain_migrations_never_drop_a_table_that_others_reference` が監視する。

## CHECK と書き込みの規則

- CHECK には名前を付ける：列は `<表>_<列>`（`items_kind`）、表の制約は `<表>_<意味>`（`items_proxy_av`）。
  違反したときのエラーの文に名前が出る。
- 値を足すときは作り直さず、`ALTER TABLE <表> DROP CONSTRAINT <名前>; ALTER TABLE <表> ADD CONSTRAINT <名前> CHECK (…);`
  で行う（同梱の SQLite 3.53 以上。`named_checks_can_be_widened_without_a_rebuild` がバージョンを監視する）。
- CHECK 付きの `ADD COLUMN` は全行を確認する（10 万件で約 150ms）。起動の経路に載るので、作り直すついでに足すか、CHECK なしにする。
- `INSERT OR REPLACE INTO items`（と `REPLACE INTO items`）は使わない。REPLACE は行を消してから入れるので、
  子の行が `ON DELETE CASCADE` で消える。既存の行を変えるときは `UPDATE` か `INSERT … ON CONFLICT … DO UPDATE` にする
  （`nothing_replaces_rows_of_items` が kura-core の src を走査して監視する）。
- `items` の `hash`・`ext`・`size_bytes` は台帳 `blobs` のコピー（0007 のトリガ `items_blob_bi`・`items_blob_bu` が載せ、食い違えば
  `items_blob_mismatch` で拒否する）。台帳の行を消すのは `library::ledger::release` だけ（どの表からも参照されない行だけを消す）。
  「参照」は `ledger::REFERRERS`（`items.hash`・`item_versions.file_blob_id`・`edit_anchors.blob_id`［M12］・
  `item_version_inputs.blob_id`・`edit_draft_blobs.blob_id`・`edit_job_blobs.blob_id`［M20 段 7、0018］・
  `edit_ml_assets.blob_id`［M26 段 2、0019］の 7 系統）で、`blobs` を ON DELETE
  CASCADE でなく参照する列を足したらここにも足す（`release_sees_every_table_that_references_the_ledger` が監視する）。items のトリガを
  通らないファイル（バージョンの出力・アンカー）は `ledger::register` で載せる。台帳にまだない内容を `files/` に置く・台帳から外した
  内容を消すときは `Library::ingest_exclusive` を持つ。予告（`ledger::announce`）をコミットしてから置く・消す：台帳にない
  内容を置く保存は 'place'（台帳に載せるトランザクションで予告を消す）、台帳から外して消す GC とゴミ箱を空にする処理は 'delete'
  （外す前に予告をコミットし、外したトランザクションのコミットのあとでファイルを消し終えてから、予告を行の ID で消す
  `ledger::clear_pending`。消し方は `ledger::remove_files`）。開くときに `settle_pending` が予告を照合する。
- 内容に依る書き込み（解析・サムネイル・プロキシの結果）は `WHERE id = ? AND hash = ?` のようにハッシュを条件にする
  （解析・サムネイルは M11、プロキシは M12 で入れた）。
- `items.blob_id` は台帳の行の ID のコピー（0010 の AFTER のトリガ `items_blob_id_ai`・`items_blob_id_au` が hash から引いて入れる）。
  ライターは blob_id を書かない。検索・表示の読み取りで内容ごとの表（`media_facts`・`analysis_results`）を items から引くときは、
  台帳を hash で通らず `i.blob_id` で引く（一度きりの書き込み（`analysis::store::sync_decoders` など）は、コピーの食い違いに
  左右されない正本の hash で台帳を通ってよい）。
