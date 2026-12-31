//! 書き出し（FR-SYS-02。ADR-120）：選んだアイテムを元のファイル名でフォルダへコピーし、
//! タグなどを `kura-export.json` に添える。
//!
//! - 読むのはライブラリの `files/` だけ。同じボリュームならクローンでコピーする。
//! - 書き出し先の既存のファイル・フォルダは上書きしない（同じ名前があれば「名前 2.jpg」）。ただし Kura が同じアイテムから
//!   書いた記録（`export_files`）どおりのまま（大きさ・更新時刻・内容が記録と同じ）のファイルは置き換える（M15 段 3）。
//! - 名前の規則・形式の変換（エンジンで描く）・JSON の有無・プロジェクトの中への書き出しは `options`（M15 段 3。ADR-205）。
//! - ユニットを選んだら、ユニット名のフォルダの中に並び順で書き出す。

pub mod dragout;
pub mod formats;
mod job;
pub mod names;
pub mod png_sequence;

pub use dragout::{DragEntry, DragOutcome, DragOuts, DragSession};
pub use formats::{ExportOptions, ExportPreset, FormatTarget, Plan};
pub use job::{ExportHandler, ExportInput, ExportResult, ExportedFile, start_export};
pub(crate) use job::{item_row, render_converted_with_options};
pub use png_sequence::{
    MAX_SEQUENCE_FRAMES, PngSequenceMode, PngSequenceRequest, PngSequenceResult, SequenceItem,
    SequenceScope, SequenceSidecar, SidecarFrame, SidecarTag, TagFrameOrder, export_loaded_item,
    export_png_sequence, load_item as load_png_sequence_item,
};

#[cfg(test)]
mod job_tests;

use rusqlite::{Connection, OptionalExtension};

/// 書き出す名前のプレビューの 1 件（書き出しのシート。M15 段 3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewName {
    pub item_id: i64,
    /// 書き出す名前（同じ名前があれば番号が付くことは見ない）。
    pub name: String,
    /// 形式を変えるならその形式。
    pub convert: Option<String>,
}

/// 選んだアイテム（ばらとして並べた順）の書き出す名前と形式の見本。ないアイテムはスキップする。
pub fn preview_names(
    conn: &Connection,
    items: &[i64],
    options: &ExportOptions,
    writable: Option<formats::Writable<'_>>,
) -> crate::Result<Vec<PreviewName>> {
    options.check()?;
    let mut stmt = conn.prepare_cached(
        "SELECT ext, kind, original_name, title, width, height, json_extract(codec_info, '$.codec')
           FROM items WHERE id = ?1",
    )?;
    let mut out = Vec::new();
    for (k, &id) in items.iter().enumerate() {
        type Row = (
            String,
            String,
            String,
            String,
            Option<i64>,
            Option<i64>,
            Option<String>,
        );
        let row: Option<Row> = stmt
            .query_row([id], |r| {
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
            .optional()?;
        let Some((ext, kind, original_name, title, width, height, codec)) = row else {
            continue;
        };
        let Some(kind) = crate::import::MediaKind::parse(&kind) else {
            continue;
        };
        let parts = names::NameParts {
            item_id: id,
            title: &title,
            original_name: &original_name,
            index: k + 1,
            unit: None,
            width,
            height,
        };
        let (out_ext, convert) =
            match formats::plan(kind, &ext, codec.as_deref(), options.target(kind), writable) {
                Plan::Copy => (ext.clone(), None),
                Plan::Convert { format } => {
                    let e = crate::edit::save::output_ext(&format, &ext, None)
                        .unwrap_or_else(|| format.clone());
                    (e, Some(format))
                }
            };
        out.push(PreviewName {
            item_id: id,
            name: names::rule_name(&options.name, &parts, &out_ext),
            convert,
        });
    }
    Ok(out)
}

/// 書き出しの見本（先頭の数件と、書き出す件数）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub names: Vec<PreviewName>,
    /// 書き出す件数（ゴミ箱の中・見つからないものを除く。ユニットのメンバーはユニットごとに数える）。
    pub total: usize,
}

/// 選んだもの（一覧の ID。ユニットは `LIST_FLAG | unit_id`。選んだ順）の書き出す名前と形式の見本。書き出しのジョブと同じ
/// 並び（ばらのアイテムを先、続いてユニット）・番号（ゴミ箱の中も数える）・ユニットのフォルダ（名前は `フォルダ/名前`）で、
/// 先頭の `limit` 件を返す（同じ名前の番号は見ない。M15 段 6 の検証後の修正）。
pub fn preview_entries(
    conn: &Connection,
    entries: &[i64],
    options: &ExportOptions,
    writable: Option<formats::Writable<'_>>,
    limit: usize,
) -> crate::Result<Preview> {
    options.check()?;
    let groups = job::resolve(conn, entries)?;
    let mut stmt = conn.prepare_cached(
        "SELECT ext, kind, original_name, title, width, height, json_extract(codec_info, '$.codec'),
                trashed_at IS NOT NULL
           FROM items WHERE id = ?1",
    )?;
    let mut out = Preview {
        names: Vec::new(),
        total: 0,
    };
    let mut index = 0usize;
    for group in &groups {
        let folder = match (&group.unit, group.unit_id) {
            (Some(unit), Some(uid)) => {
                let fallback = format!("unit-{uid}");
                Some(names::safe_name(
                    &names::rule_folder(&options.name, unit, &fallback),
                    &fallback,
                ))
            }
            _ => None,
        };
        for &id in &group.items {
            index += 1;
            type Row = (
                String,
                String,
                String,
                String,
                Option<i64>,
                Option<i64>,
                Option<String>,
                bool,
            );
            let row: Option<Row> = stmt
                .query_row([id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                })
                .optional()?;
            let Some((ext, kind, original_name, title, width, height, codec, trashed)) = row else {
                continue;
            };
            let Some(kind) = crate::import::MediaKind::parse(&kind) else {
                continue;
            };
            if trashed {
                continue;
            }
            out.total += 1;
            if out.names.len() >= limit {
                continue;
            }
            let parts = names::NameParts {
                item_id: id,
                title: &title,
                original_name: &original_name,
                index,
                unit: group.unit.as_deref(),
                width,
                height,
            };
            let (out_ext, convert) =
                match formats::plan(kind, &ext, codec.as_deref(), options.target(kind), writable) {
                    Plan::Copy => (ext.clone(), None),
                    Plan::Convert { format } => {
                        let e = crate::edit::save::output_ext(&format, &ext, None)
                            .unwrap_or_else(|| format.clone());
                        (e, Some(format))
                    }
                };
            let name = names::rule_name(&options.name, &parts, &out_ext);
            out.names.push(PreviewName {
                item_id: id,
                name: match &folder {
                    Some(f) => format!("{f}/{name}"),
                    None => name,
                },
                convert,
            });
        }
    }
    Ok(out)
}

/// 選んだ項目（一覧の ID・ユニットはマーク付き）の中に、レイヤー付き PSD で書き出せる
/// レイヤー文書持ち（現行版が `layer.blend` を含む、または文書なし［未編集／バージョン 0 戻し］の
/// レイヤー付き PSD・1 コマ多層 Aseprite）の画像アイテムが 1 件でも含まれるかを返す（`export_formats` 用。M22 段 4）。
///
/// DB ロック内では SQLite 参照のみを行い、ファイル検査は DB ロック解放後にメモリ予算管理下かつ
/// 1 件一致で即時打ち切りで実行する（監査 M1・M3）。
pub fn has_layered_items(
    library: &crate::library::Library,
    engine: Option<&std::sync::Arc<crate::edit::EngineServices>>,
    entries: &[i64],
) -> crate::Result<bool> {
    if entries.is_empty() {
        return Ok(false);
    }
    enum DbScan {
        FoundLayered,
        Candidates(Vec<([u8; 32], String, &'static str)>),
    }

    let scan = library.db().read(|conn| -> crate::Result<DbScan> {
        let groups = job::resolve(conn, entries)?;
        let mut stmt =
            conn.prepare_cached("SELECT kind, trashed_at IS NOT NULL FROM items WHERE id = ?1")?;
        let mut checked = std::collections::BTreeSet::new();
        let mut seen_hashes = std::collections::BTreeSet::new();
        let mut candidates: Vec<([u8; 32], String, &'static str)> = Vec::new();

        for group in groups {
            for id in group.items {
                if !checked.insert(id) {
                    continue;
                }
                let row: Option<(String, bool)> = stmt
                    .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                let Some((kind, trashed)) = row else {
                    continue;
                };
                if trashed
                    || crate::import::MediaKind::parse(&kind)
                        != Some(crate::import::MediaKind::Image)
                {
                    continue;
                }
                let head = crate::edit::versions::head(conn, id)?;
                let head_doc_id = match &head {
                    Some(h) => {
                        crate::edit::versions::get(conn, id, h.version)?.and_then(|v| v.doc_id)
                    }
                    None => None,
                };
                if let Some(doc_id) = head_doc_id {
                    let bytes = crate::edit::store::load_doc_bytes(conn, doc_id)?;
                    if let Ok(g) = serde_json::from_slice::<kura_engine::doc::Graph>(&bytes)
                        && g.nodes.iter().any(|n| n.op == "layer.blend")
                    {
                        return Ok(DbScan::FoundLayered);
                    }
                    continue;
                }
                // 文書なし（未編集のバージョン 0 またはバージョン 0 へ戻した現行版）：元ファイルの形式だけを収集
                if let Some(orig) = crate::edit::versions::original(conn, id)?
                    && let Some(fmt) = crate::import::format_id(&orig.ext)
                    && matches!(fmt, "psd" | "aseprite")
                    && seen_hashes.insert(orig.hash)
                {
                    candidates.push((orig.hash, orig.ext, fmt));
                }
            }
        }
        Ok(DbScan::Candidates(candidates))
    })?;

    match scan {
        DbScan::FoundLayered => Ok(true),
        DbScan::Candidates(candidates) => {
            for (hash, ext, fmt) in candidates {
                let path = library.layout().content_path(&hash, &ext);
                if crate::edit::export_psd::file_candidate_has_layers(&path, fmt, engine) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    use crate::db::test_conn;

    /// 書き出しのジョブと同じ並び・番号・ユニットのフォルダ（ゴミ箱の中・見つからないものは番号だけ進めてスキップし、件数に
    /// 数えない。ジョブも見つからない 1 件を失敗にして番号を進める）。
    #[test]
    fn preview_entries_follow_the_export_job() {
        let conn = test_conn();
        conn.execute_batch(
            "INSERT INTO items (id, hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at, trashed_at)
               VALUES (1, x'01', 'png', 'image', 1, 'A', 'a.png', 0, 0, NULL),
                      (2, x'02', 'png', 'image', 1, 'B', 'b.png', 0, 0, 5),
                      (3, x'03', 'png', 'image', 1, 'C', 'c.png', 0, 0, NULL),
                      (4, x'04', 'png', 'image', 1, 'D', 'd.png', 0, 0, NULL);",
        )
        .unwrap();
        let unit = crate::unit::create_set(&conn, "Enemy Set", &[4, 3], 1).unwrap();
        let entry = i64::from(crate::unit::LIST_FLAG | u32::try_from(unit).unwrap());
        let options = ExportOptions {
            name: names::NameRule {
                template: Some("{番号}-{ユニット}{名前}".into()),
                style: names::NameStyle::Snake,
                ascii: false,
            },
            ..ExportOptions::default()
        };
        let got = preview_entries(&conn, &[entry, 1, 2, 99], &options, None, 50).unwrap();
        let names: Vec<&str> = got.names.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "001_a.png",
                "enemy_set/004_enemy_set_d.png",
                "enemy_set/005_enemy_set_c.png"
            ]
        );
        assert_eq!(got.total, 3);
        // 先頭の数件だけ返しても、件数はすべて
        let head = preview_entries(&conn, &[entry, 1], &options, None, 1).unwrap();
        assert_eq!((head.names.len(), head.total), (1, 3));
    }

    #[test]
    fn preview_shows_names_and_conversions() {
        let conn = test_conn();
        conn.execute_batch(
            "INSERT INTO items (id, hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
               VALUES (1, x'01', 'psd', 'image', 1, 'Hero Idle', 'Hero Idle.psd', 0, 0),
                      (2, x'02', 'wav', 'audio', 1, 'Jump', 'jump.wav', 0, 0);",
        )
        .unwrap();
        let options = ExportOptions {
            name: names::NameRule {
                template: None,
                style: names::NameStyle::Snake,
                ascii: false,
            },
            image: FormatTarget::Playable,
            audio: FormatTarget::To {
                format: "ogg".into(),
            },
            ..ExportOptions::default()
        };
        let writable = |f: &str| matches!(f, "png" | "ogg" | "wav");
        let got = preview_names(&conn, &[1, 2, 99], &options, Some(&writable)).unwrap();
        assert_eq!(
            got,
            vec![
                PreviewName {
                    item_id: 1,
                    name: "hero_idle.png".into(),
                    convert: Some("png".into()),
                },
                PreviewName {
                    item_id: 2,
                    name: "jump.ogg".into(),
                    convert: Some("ogg".into()),
                },
            ]
        );
    }
}
