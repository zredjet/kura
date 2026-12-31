//! バージョンに戻す（元に戻す・途中のバージョン k に戻す。docs/editing.md §14「バージョンに戻す」、docs/data-model.md §4「保存とバージョン（M12）」）。
//!
//! バージョン n+1 を `kind = 'revert'`・`revert_to = k`・`base_version = n` で足す。文書はバージョン k の文書（バージョン 0 と、バージョン 0 に戻したバージョンは NULL）、
//! 入力はバージョン k のコピー、値のダイジェストはバージョン k と同じ。アイテムはバージョン k の列（バージョン 0 ならバージョン 0 の列と記録の mime・codec_info）に
//! 戻す。title・original_name・素材の設定は変えない。戻した結果が今と同じ内容ならバージョンだけ足す（unchanged）。前のヘッドは上書きと
//! 同じく waiting（出力が戻した内容かバージョン 0 と同じなら released）。バージョン k の状態は変えない。
//!
//! - 使い直す：バージョン k の内容が台帳にあり（バージョン k がまだ持っているか、ほかのバージョン・アイテムが同じ内容を持っている）、ファイルがあれば、
//!   台帳のゲートを持って 1 つのトランザクションで戻す（描かない・置かない）。バージョン 0 はいつも hold なので、元に戻すのはいつもこちら。
//! - 作り直す：なければ、バージョン k の入力の記録で元を読み（アンカーがあればアンカー。使えなければ、元を記録のデコーダで読めれば元）、
//!   バージョン k の文書を描いて値のダイジェストを記録と照合し（違えば Mismatch で何も変えない。M12 の段 2 で推奨で採った決定）、記録の
//!   エンコーダ（この環境になければ今の組の同じ形式のもの。値は照合済みなので、新しい書き出しの記録を残す）で書く。出力は
//!   作り直したファイル H′ で、予告 → 配置 → コミットは保存と同じ段 6〜9。

use super::*;
use crate::edit::versions::{RevertRecord, Version, VersionInput};
use crate::edit::work_pcm::WorkHandle;

/// バージョンに戻す先の確認：0 以上で、ヘッドのバージョン `head` より前（ヘッドのバージョンそのものには戻さない）。
pub(super) fn check_target(to: i64, head: i64) -> Result<()> {
    if head == 0 {
        return Err(CoreError::Invalid(
            "まだ保存していないアイテムには、戻すバージョンがありません".into(),
        ));
    }
    if to < 0 || to >= head {
        return Err(CoreError::Invalid(format!(
            "戻す先のバージョン {to} がありません（戻せるのは 0〜{}）",
            head - 1
        )));
    }
    Ok(())
}

/// 戻す先のバージョン。
#[derive(Debug, Clone)]
pub(super) struct Target {
    /// 戻す先のバージョンの番号 k。
    pub(super) to: i64,
    /// バージョン k の行。
    pub(super) version: Version,
    /// バージョン k の入力（戻したバージョンにコピーする）。
    pub(super) inputs: Vec<VersionInput>,
}

/// 戻したバージョンのコミットに渡すもの（使い直したか作り直したか）。
#[derive(Debug, Clone)]
pub(super) struct Out {
    job: i64,
    /// バージョンに書く持ち主（`UnitCx::version_job`）。
    version_job: Option<i64>,
    /// この 1 件が書いた予告の行の ID（使い直しは置かないので空）。
    announced: Vec<i64>,
    item_id: i64,
    base: Base,
    to: i64,
    doc_id: Option<i64>,
    inputs: Vec<VersionInput>,
    hash: [u8; 32],
    ext: String,
    size: i64,
    format: Option<String>,
    value_digest: Option<Digest>,
    media: Media,
    /// アイテムに戻す mime・codec_info（バージョンの記録にも残す）。
    media_record: MediaRecord,
    encoded: Option<EncodedStamp>,
    decoded: Option<DecodeStamp>,
    warnings: Vec<String>,
    /// ファイルを使い直した（描いていない）。偽なら作り直した。
    reused_file: bool,
    /// 出力が台帳にあった（ファイルを共有する。結果の `reused`）。
    shared: bool,
    /// 作り直しでアンカーから読んだ（結果の `anchor`）。
    anchor: Option<&'static str>,
    /// 戻す先のバージョンが `output_meta_resolved == true` で出力 `ImageMeta` 補完済みだったか（M26 段 3）。
    output_meta_resolved: bool,
}

impl Out {
    /// 使い直す：バージョン k の内容が台帳に拡張子 `ext` で載っていて、ファイルがある。
    fn reused(
        job: i64,
        version_job: Option<i64>,
        item_id: i64,
        base: Base,
        target: &Target,
        ext: String,
    ) -> Result<Self> {
        let v = &target.version;
        let record = v.record()?;
        Ok(Self {
            job,
            version_job,
            announced: Vec::new(),
            item_id,
            base,
            to: target.to,
            doc_id: v.doc_id,
            inputs: target.inputs.clone(),
            hash: v.output_hash,
            media_record: media_record(&record, v, &ext, true),
            ext,
            size: v.size_bytes,
            format: v.format.clone(),
            value_digest: v.value_digest,
            media: Media {
                width: v.width,
                height: v.height,
                duration_ms: v.duration_ms,
            },
            encoded: record.encoded,
            decoded: record.decoded,
            warnings: record.warnings,
            reused_file: true,
            shared: true,
            anchor: None,
            output_meta_resolved: record.output_meta_resolved,
        })
    }

    /// 作り直した（段 1〜5 の `p`、予告で決めた `go`）。
    pub(super) fn rebuilt(p: &Prepared, target: &Target, go: &Go) -> Result<Self> {
        let v = &target.version;
        let record = v.record()?;
        let size = i64::try_from(p.out_size)
            .map_err(|_| CoreError::TooLarge(format!("出力が大きすぎます: {}", p.out_size)))?;
        Ok(Self {
            job: p.job,
            version_job: p.version_job,
            announced: go.announced.clone(),
            item_id: p.item_id,
            base: p.base,
            to: target.to,
            doc_id: v.doc_id,
            inputs: target.inputs.clone(),
            hash: p.out_hash,
            ext: go.ext.clone(),
            size,
            format: Some(p.out_format.clone()),
            value_digest: Some(p.value_digest),
            media: p.media,
            media_record: media_record(&record, v, &go.ext, p.out_hash == v.output_hash),
            encoded: Some(p.encoded.clone()),
            decoded: record.decoded,
            warnings: p.warnings.clone(),
            reused_file: false,
            shared: go.reused,
            anchor: p.anchor_label(),
            output_meta_resolved: p.output_meta_resolved,
        })
    }
}

/// 戻したバージョンのアイテムの mime・codec_info：同じ内容（`same`）ならバージョン k の記録の値（拡張子がバージョン k と違えば mime は拡張子から）、
/// 作り直して内容が変わったら mime は拡張子から・codec_info は空（サムネイル・プロキシのジョブが読み直す）。
fn media_record(record: &VersionRecord, v: &Version, ext: &str, same: bool) -> MediaRecord {
    let recorded = record.media.clone().unwrap_or_default();
    let from_ext = || mime_for(ext).map(str::to_string);
    MediaRecord {
        mime: if same && ext == v.ext {
            recorded.mime.or_else(from_ext)
        } else {
            from_ext()
        },
        codec_info: if same { recorded.codec_info } else { None },
    }
}

/// バージョンに戻すの使い直しの結果（[`Saver::revert_reuse`]）。
pub(crate) enum Reverted {
    /// バージョン k のファイルを使い直して戻した（描いていない）。
    Committed(Committed),
    /// バージョン k のファイルがないので、作り直す（[`Saver::prepare_rebuild`] → [`Saver::commit`]）。
    Rebuild(Box<RebuildPlan>),
}

/// 作り直して戻す 1 件（[`Saver::revert_reuse`] が確認したもの）。
pub(crate) struct RebuildPlan {
    item_id: i64,
    base: Base,
    kind: MediaKind,
    target: Target,
}

impl Saver {
    /// バージョン `to` に戻す：土台と戻す先を確認し、バージョン k の内容が台帳にあってファイルがあれば、ゲートを持って 1 つのトランザクションで
    /// 戻す（`record` が結果を書く）。なければ作り直しの計画を返す（作り直しはゲートを持たずに、ほかの 1 件と並べてよい）。
    pub(crate) fn revert_reuse(
        &self,
        ctx: &dyn UnitCx,
        item_id: i64,
        base: Base,
        to: i64,
        record: &Record,
    ) -> Result<Reverted> {
        let library = ctx.library();
        let db = library.db();
        let layout = library.layout();
        let job = ctx.job();
        let head = db
            .read(|c| versions::head(c, item_id))?
            .ok_or_else(|| CoreError::NotFound(format!("アイテム {item_id}")))?;
        if let Some(why) = base_conflict(&head, &base) {
            return Err(CoreError::Conflict(why));
        }
        check_target(to, head.version)?;
        let target = db.read(|c| {
            let version = versions::get(c, item_id, to)?.ok_or_else(|| {
                CoreError::NotFound(format!("アイテム {item_id} のバージョン {to}"))
            })?;
            let inputs = versions::inputs(c, version.id)?;
            Ok(Target {
                to,
                version,
                inputs,
            })
        })?;
        ctx.progress(0.05, "戻すバージョンのファイルを探しています");
        {
            // 使い直す：ゲートを持って、台帳の行とファイルを確認してからコミットする（その間に消されない）
            let gate = library.ingest_exclusive();
            let hash = target.version.output_hash;
            let listed = db.read(|c| ledger::ext_of(c, &hash))?;
            if let Some(ext) = listed.filter(|ext| layout.content_path(&hash, ext).is_file()) {
                let out = Out::reused(job, ctx.version_job(), item_id, base, &target, ext)?;
                let delete_announced = db.write(move |tx| {
                    let old = drafts::draft_blobs(tx, item_id)?;
                    let now = now_ms();
                    let mut ids = Vec::with_capacity(old.len());
                    for (_, h, e) in old {
                        ids.push(ledger::announce(
                            tx,
                            &h,
                            &e,
                            ledger::PendingKind::Delete,
                            Some(job),
                            now,
                        )?);
                    }
                    Ok(ids)
                })?;
                let record = record.clone();
                let delete_announced_err = delete_announced.clone();
                // ロック階層: ingest_exclusive 保持下・Db::write() 前に BlobPin スナップショットを採取（M26 段 3）
                let pinned = library.pinned_blobs_snapshot();
                let (outcome, released) =
                    match db.write(move |tx| commit_revert(tx, &out, now_ms(), &pinned, &record)) {
                        Ok(v) => v,
                        Err(err) => {
                            if !delete_announced_err.is_empty() {
                                let _ = db.write(move |tx| {
                                    ledger::clear_pending(tx, &delete_announced_err).map(|_| ())
                                });
                            }
                            return Err(err);
                        }
                    };
                if (!released.is_empty() || !delete_announced.is_empty())
                    && ledger::remove_files(layout, &released) == 0
                    && !delete_announced.is_empty()
                {
                    let _ = db
                        .write(move |tx| ledger::clear_pending(tx, &delete_announced).map(|_| ()));
                }
                drop(gate);
                let message = if outcome["outcome"] == "unchanged" {
                    format!("バージョン {to} は今と同じ内容なので、バージョンだけを追加しました")
                } else {
                    format!("バージョン {to} に戻しました")
                };
                ctx.log(&message);
                return Ok(Reverted::Committed(Committed {
                    outcome,
                    message,
                    saved: Some(head.kind),
                }));
            }
        }
        ctx.log(&format!(
            "バージョン {to} のファイルがないので、バージョンの文書と入力の記録から作り直します"
        ));
        Ok(Reverted::Rebuild(Box::new(RebuildPlan {
            item_id,
            base,
            kind: head.kind,
            target,
        })))
    }

    /// 作り直しの段 1〜5：バージョン k の文書と入力の記録から作り直し（[`rebuild`]）、staging に書く。
    pub(crate) fn prepare_rebuild(
        &self,
        ctx: &dyn UnitCx,
        plan: RebuildPlan,
    ) -> Result<Flow<Written>> {
        let RebuildPlan {
            item_id,
            base,
            kind,
            target,
        } = plan;
        let layout = ctx.library().layout();
        let job = ctx.job();
        let tag = ctx.tag();
        let rules = Rules {
            fallback_encoder: true,
            platform: true,
            progress: true,
            retain_work: true,
        };
        // 書きかけ（音声は作り直しが流して直接書く。M13 段 3）
        let mut staging = Staging::default();
        std::fs::create_dir_all(layout.staging_dir())?;
        let out_part = layout
            .staging_dir()
            .join(format!("edit-{tag}-out.{}.part", out_ext0(&target.version)));
        staging.add(out_part.clone());
        let mut r = match rebuild(&self.engine, ctx, item_id, kind, &target, rules, &out_part) {
            Ok(Flow::Go(r)) => r,
            Ok(Flow::Stop(end)) => return Ok(Flow::Stop(end)),
            Err(fail) => return Err(fail.into_core()),
        };
        // 作業用の PCM は書き終えた位置の止める指示を見るまで持つ（一時停止なら残す。M13 段 3 の検証後の修正）
        let mut work = r.work.take();
        let v = &target.version;
        let k = target.to;
        let mut warnings = r.warnings;
        let (out_hash, out_size) = (r.out_hash, r.out_size);
        if out_hash != v.output_hash {
            warnings.push(format!(
                "作り直したファイルのバイト列は、バージョン {k} のものと違います（値は同じです）"
            ));
        }
        if let RebuiltOut::Bytes(bytes) = r.out {
            write_synced(ctx, &out_part, &bytes)?;
        }
        if let Some(stop) = self.after_written(ctx, &mut staging) {
            if matches!(stop, Ok(Flow::Stop(JobEnd::Paused)))
                && let Some(w) = work.as_mut()
            {
                w.retain_on_drop();
            }
            return stop;
        }
        drop(work);
        let ext_hint = v.ext.clone();
        Ok(Flow::Go(Written {
            p: Prepared {
                job,
                row_ord: ctx.row_ord(),
                version_job: ctx.version_job(),
                mode: Mode::Revert,
                item_id,
                base,
                act: Act::Revert(Box::new(target)),
                kind,
                ext_hint,
                original: r.original,
                inputs: r.inputs,
                out_part,
                out_hash,
                out_size,
                out_format: r.out_format,
                value_digest: r.value_digest,
                media: r.media,
                encoded: r.encoded,
                warnings,
                batch: None,
                output_meta_resolved: r.output_meta_resolved,
            },
            staging,
        }))
    }
}

/// 作り直しの規則（バージョンに戻す・GC の照合）。
#[derive(Debug, Clone, Copy)]
struct Rules {
    /// 記録のエンコーダがこの環境になければ、今の組の同じ形式のエンコーダで書く（バージョンに戻す。値は照合済みなので新しい書き出しの
    /// 記録を残す）。偽なら作り直せない（GC の照合：バイト列を記録と比べるので、記録のエンコーダで書く）。
    fallback_encoder: bool,
    /// アンカーが使えないとき、元を OS のデコーダ（Platform の段）で読み直してよい（GC は偽：同じプロセスで OS のデコーダを
    /// 呼ばない）。
    platform: bool,
    /// 進捗を送る（バージョンに戻す。GC は自分の進捗を送る）。
    progress: bool,
    /// 一時停止で止めるとき、作業用の PCM を残す（バージョンに戻す。再開で使い回す。決定 A3。GC は残さない。M13 段 3 の検証後の修正）。
    retain_work: bool,
}

/// 作り直せなかった理由。
#[derive(Debug)]
enum RebuildFail {
    /// 作り直した値・元を読み直した値が記録と違う（GC はファイルを残す：kept）。
    Mismatch(String),
    /// 今は作り直せない：記録のデコーダがない・OS のデコーダでしか読めない（GC は削除待ちのまま次回へ）。
    Unavailable(String),
    /// ほかの失敗（記録が読めない・大きすぎる・書けない・読めないなど。GC は削除待ちのまま次回へ）。
    Error(CoreError),
}

impl From<CoreError> for RebuildFail {
    fn from(e: CoreError) -> Self {
        Self::Error(e)
    }
}

impl RebuildFail {
    /// バージョンに戻すの扱い：読めない・違うはどちらも Mismatch（docs/editing.md §14「作り直しの照合の規則」）。
    fn into_core(self) -> CoreError {
        match self {
            Self::Mismatch(why) | Self::Unavailable(why) => CoreError::Mismatch(why),
            Self::Error(e) => e,
        }
    }
}

/// 作り直した出力：メモリのバイト列（画像）か、ストリーミングで書いた書きかけ（音声。M13 段 3。呼び出し側が渡した経路に書いて `sync_all`
/// した）。
enum RebuiltOut {
    Bytes(Vec<u8>),
    Part,
}

/// バージョン `v` の出力の形式の代表の拡張子（書きかけの名前。記録の書き出しの形式、なければバージョンの形式）。
fn out_ext0(v: &Version) -> String {
    let format = v
        .record()
        .ok()
        .and_then(|r| r.encoded.map(|e| e.format))
        .or_else(|| v.format.clone())
        .unwrap_or_default();
    format_by_id(&format)
        .and_then(|d| d.exts.first().copied())
        .unwrap_or("bin")
        .to_string()
}

/// 作り直したもの（段 4・5 の結果。画像は staging にまだ書いていない）。
struct Rebuilt {
    out: RebuiltOut,
    /// 出力の生の BLAKE3 と大きさ。
    out_hash: [u8; 32],
    out_size: u64,
    encoded: EncodedStamp,
    value_digest: Digest,
    media: Media,
    out_format: String,
    original: OriginalFile,
    inputs: Vec<PreparedInput>,
    warnings: Vec<String>,
    /// 流して作り直したときの作業用の PCM（呼び出し側が止める指示を見るまで持つ。画像・アンカー・ソースから読んだときは None）。
    work: Option<WorkHandle>,
    /// 記録の `output_meta_resolved` に従って出力 `ImageMeta` を補完して符号化したか（M26 段 3）。
    output_meta_resolved: bool,
}

/// バージョン k を作り直す（段 1〜5。画像は staging には書かない）：バージョン k の文書を読み、全入力の記録（主入力＋固定の素材）で
/// 入力を読み（アンカー → 台帳の元。[`read`]）、描いて値のダイジェストを記録と照合し、記録のエンコーダ
/// （`rules.fallback_encoder` なら、なければ今の組の同じ形式のもの）で書く。単一入力の音声は値に組まずに `part` へストリーミングで書き
/// （M13 段 3。[`rebuild_stream`]）、値は書き終えたあとに照合する（違えば消して Mismatch）。
fn rebuild(
    engine: &EngineServices,
    ctx: &dyn UnitCx,
    item_id: i64,
    kind: MediaKind,
    target: &Target,
    rules: Rules,
    part: &Path,
) -> std::result::Result<Flow<Rebuilt>, RebuildFail> {
    let library = ctx.library();
    let db = library.db();
    let layout = library.layout();
    let k = target.to;
    let v = &target.version;
    let progress = |f: f64, message: &str| {
        if rules.progress {
            ctx.progress(f, message);
        }
    };
    let doc_id = v.doc_id.ok_or_else(|| {
        CoreError::NotFound(format!(
            "バージョン {k} のファイル（元）がなく、作り直す文書もありません"
        ))
    })?;
    let want = v.value_digest.ok_or_else(|| {
        CoreError::Mismatch(format!(
            "バージョン {k} に値のダイジェストの記録がないので、作り直したものを照合できません"
        ))
    })?;
    if target.inputs.is_empty() {
        return Err(CoreError::Invalid(format!("バージョン {k} に入力の記録がありません")).into());
    }
    let record = v.record()?;
    let bytes = db.read(|c| store::load_doc_bytes(c, doc_id))?;
    let runtime = engine.runtime()?.clone();
    let codecs = engine.codecs();
    let graph = runtime
        .bulk(|e| e.load(&bytes))
        .map_err(|e| from_engine("戻すバージョンの文書を読めません", e))?;
    drop(bytes);
    check_doc(&graph)?;
    let original = db
        .read(|c| versions::original(c, item_id))?
        .ok_or_else(|| CoreError::NotFound(format!("アイテム {item_id}")))?;
    let original_path = layout.content_path(&original.hash, &original.ext);

    struct RebuildMeta {
        id: InputId,
        role: InputRole,
        source_hash: [u8; 32],
        blob_id: Option<i64>,
        rec: RecordedInput,
    }
    let mut metas: Vec<RebuildMeta> = Vec::with_capacity(target.inputs.len());
    let mut specs: Vec<read::MultiInputSpec> = Vec::with_capacity(target.inputs.len());
    let mut has_primary = false;
    let mut seen_ids = BTreeSet::new();
    for inp in &target.inputs {
        let Ok(id_num) = u16::try_from(inp.input) else {
            return Err(CoreError::Invalid(format!(
                "バージョン {k} の入力番号 {} が範囲外です",
                inp.input
            ))
            .into());
        };
        let id = InputId(id_num);
        if !seen_ids.insert(id) {
            return Err(CoreError::Invalid(format!(
                "バージョン {k} に入力番号 {} が重複しています",
                inp.input
            ))
            .into());
        }
        let rec: RecordedInput = serde_json::from_str(&inp.recorded).map_err(|e| {
            CoreError::Invalid(format!("バージョン {k} の入力の記録を読めません: {e}"))
        })?;
        let (path, blob_id) = match inp.role {
            InputRole::Primary => {
                if rec.source.0 != original.hash {
                    return Err(CoreError::Invalid(format!(
                        "バージョン {k} の入力の元が、アイテムの元と違います"
                    ))
                    .into());
                }
                has_primary = true;
                (original_path.clone(), None)
            }
            InputRole::Fixed => {
                let bid = inp.blob_id.ok_or_else(|| {
                    CoreError::Invalid(format!(
                        "バージョン {k} の固定素材入力 {} に台帳の参照がありません",
                        inp.input
                    ))
                })?;
                let (b_hash, b_ext, _) =
                    db.read(|c| ledger::blob_by_id(c, bid))?.ok_or_else(|| {
                        CoreError::NotFound(format!(
                            "バージョン {k} の固定素材（台帳 {bid}）がありません"
                        ))
                    })?;
                if b_hash != inp.source_hash || b_hash != rec.source.0 {
                    return Err(CoreError::Invalid(format!(
                        "バージョン {k} の固定素材入力 {} のハッシュが台帳と食い違います",
                        inp.input
                    ))
                    .into());
                }
                (layout.content_path(&b_hash, &b_ext), Some(bid))
            }
            InputRole::Selection => {
                return Err(CoreError::Invalid(format!(
                    "バージョン {k} に未対応の選択（Selection）入力があります"
                ))
                .into());
            }
        };
        let anchor = match inp.anchor_id {
            Some(aid) => db.read(|c| anchors::get(c, aid))?,
            None => None,
        };
        specs.push(read::MultiInputSpec {
            id,
            original: path,
            format: rec.format.clone(),
            opts: rec.options.clone(),
            recorded: Some(rec.clone()),
            anchor,
        });
        metas.push(RebuildMeta {
            id,
            role: inp.role,
            source_hash: rec.source.0,
            blob_id,
            rec,
        });
    }
    if !has_primary {
        return Err(CoreError::Invalid(format!(
            "バージョン {k} に主入力（Primary）の記録がありません"
        ))
        .into());
    }

    let limits: Limits = runtime.bulk(|e| e.limits().clone());
    let mon = UnitMonitor(ctx);
    let mut warnings: Vec<String> = Vec::new();
    // ライター：記録のエンコーダ（バージョンに戻すなら、なければ今の組の同じ形式のもの）
    let (out_format, enc_opts, recorded_encoder) = match &record.encoded {
        Some(s) => (s.format.clone(), s.options.clone(), Some(s.codec.clone())),
        None => (
            v.format.clone().ok_or_else(|| {
                CoreError::Invalid(format!("バージョン {k} に形式の記録がありません"))
            })?,
            json!({}),
            None,
        ),
    };
    let desc = format_by_id(&out_format).ok_or_else(|| {
        CoreError::Unsupported(format!("バージョン {k} の形式 {out_format} は未対応です"))
    })?;
    if MediaKind::from(desc.item_kind) != kind {
        return Err(CoreError::Invalid(format!(
            "バージョン {k} の形式 {out_format} は、アイテムの種類（{}）と違います",
            kind.as_str()
        ))
        .into());
    }

    // 音声：単一入力かつストリーミングで書けるライター（記録の識別子のもの、なければ今の組の同じ形式のもの）なら流して作り直す
    let probe = Shape::Audio {
        rate: 48_000,
        channels: 2,
        frames: Dim::Exact(48_000),
    };
    let streams = match recorded_encoder
        .as_deref()
        .and_then(|id| codecs.encoder_by_id(id))
    {
        Some(e) => e.streams(&out_format),
        None => rules.fallback_encoder && codecs.encode_streams(&out_format, &probe),
    };
    if kind == MediaKind::Audio && specs.len() == 1 && streams {
        let primary_meta = metas.remove(0);
        let primary_spec = specs.remove(0);
        return rebuild_stream(StreamRebuild {
            engine,
            ctx,
            k,
            want,
            rec: primary_meta.rec,
            graph: &graph,
            original,
            original_path: &original_path,
            anchor: primary_spec.anchor,
            limits: &limits,
            out_format,
            enc_opts,
            recorded_encoder,
            rules,
            part,
            runtime: &runtime,
            codecs: &codecs,
        });
    }

    // 1・2. 全入力（主入力＋固定素材）：形 → 計画 → 予算 → 読む（アンカーが使えなければ元を記録のデコーダで読み直す）
    progress(0.1, "戻すバージョンの元を読んでいます");
    let read = read::read_multi_inputs(
        ctx,
        &runtime,
        &codecs,
        layout,
        &limits,
        &mon,
        &specs,
        &format!("バージョン {k} を作り直せません"),
        rules.platform,
        &mut warnings,
        |planned, shapes| {
            let plan = runtime
                .bulk(|e| e.compile(&graph, shapes))
                .map_err(|issues| {
                    CoreError::Invalid(format!("バージョン {k} の文書を描けません：{issues}"))
                })?;
            let out_shape = plan
                .output_shapes()
                .first()
                .map(|(_, s)| *s)
                .ok_or_else(|| CoreError::Invalid("文書に出力がありません".into()))?;
            let encoder = recorded_encoder
                .as_deref()
                .and_then(|id| codecs.encoder_by_id(id))
                .filter(|e| e.can_encode(&out_format, &out_shape))
                .cloned();
            if encoder.is_none() && !rules.fallback_encoder {
                return Err(CoreError::Unsupported(format!(
                    "バージョン {k} の記録のエンコーダ {} がこの環境にありません",
                    recorded_encoder.as_deref().unwrap_or("（記録なし）")
                )));
            }
            if encoder.is_none() && codecs.encoder(&out_format, &out_shape).is_none() {
                return Err(CoreError::Unsupported(format!(
                    "バージョン {k} の結果を {out_format} に書けません"
                )));
            }
            let sink = match &encoder {
                Some(e) => Sink::Encoder {
                    encoder: e.as_ref(),
                    format: &out_format,
                    opts: &enc_opts,
                },
                None => Sink::Encode {
                    codecs: &codecs,
                    format: &out_format,
                    opts: &enc_opts,
                },
            };
            let mut spec = EstimateSpec::new(0).digests(true).output(OutputId(0), sink);
            let mut file_groups: BTreeMap<PathBuf, u64> = BTreeMap::new();
            for (id, ms, how) in planned {
                let path = how.path(&ms.original);
                let next_g = file_groups.len() as u64;
                let group = *file_groups.entry(path.to_path_buf()).or_insert(next_g);
                spec = spec
                    .input(*id, how.source(&codecs))
                    .input_len(*id, file_len(path))
                    .input_file_group(*id, group);
            }
            let (_estimate, lease) = go!(
                ctx,
                "作り直しのメモリを確保できません",
                runtime.admit_bulk_with(&plan, spec, |_| 0, &mon)
            );
            Ok(Flow::Go((plan, lease, encoder)))
        },
    )?;
    let (decoded_list, (plan, lease, encoder)) = match read {
        Flow::Go(read::MultiRead::Read { inputs, prep }) => (inputs, prep),
        Flow::Go(read::MultiRead::Unavailable(why)) => return Err(RebuildFail::Unavailable(why)),
        Flow::Go(read::MultiRead::Mismatch(why)) => return Err(RebuildFail::Mismatch(why)),
        Flow::Stop(end) => return Ok(Flow::Stop(end)),
    };

    // 4. 描いて照合する
    progress(0.5, "描き直しています");
    let mut render_inputs = BTreeMap::new();
    let mut prepared_inputs = Vec::with_capacity(decoded_list.len());
    for (dec, meta) in decoded_list.into_iter().zip(metas) {
        render_inputs.insert(
            meta.id,
            InputValue {
                value: dec.value,
                source: Digest(meta.source_hash),
            },
        );
        prepared_inputs.push(PreparedInput {
            input: meta.id,
            role: meta.role,
            source_hash: meta.source_hash,
            blob_id: meta.blob_id,
            source_format: meta.rec.format,
            opts: meta.rec.options,
            decoded: meta.rec.decoded,
            anchor: dec.anchor,
        });
    }
    let rendered = go!(
        ctx,
        "描けません",
        runtime.bulk(|e| e.render(&plan, &render_inputs, &mon))
    );
    warnings.extend(rendered.warnings.iter().map(|w| w.message.clone()));
    let out = rendered
        .outputs
        .into_iter()
        .next()
        .ok_or_else(|| CoreError::Invalid("描いた出力がありません".into()))?;
    if out.digest != want {
        drop(render_inputs);
        return Err(RebuildFail::Mismatch(format!(
            "バージョン {k} を作り直した値が記録と違うので、戻しません（記録 {want}、作り直し {}）",
            out.digest
        )));
    }
    // M26 段 3: M22〜M25 の既存 PSD 展開版との 1 バイト後方互換を守るため、
    // `record.output_meta_resolved == true` のバージョンにのみ `resolve_save_output_meta` を適用してから符号化する。
    let resolved_val = if record.output_meta_resolved {
        crate::edit::export_psd::resolve_save_output_meta(
            &graph,
            &plan,
            OutputId(0),
            &render_inputs,
            &out.value,
        )
    } else {
        None
    };
    drop(render_inputs);
    let encode_target = resolved_val.as_ref().unwrap_or(&out.value);

    // 5. 書く
    progress(0.75, "書いています");
    let encoded = match &encoder {
        Some(e) => runtime.bulk(|_| {
            codecs.encode_bytes_with(e.id(), encode_target, &out_format, &enc_opts, &mon)
        }),
        None => runtime.bulk(|_| codecs.encode_bytes(encode_target, &out_format, &enc_opts, &mon)),
    };
    let (bytes, encoded) = go!(ctx, "書けません", encoded);
    if encoder.is_none() {
        warnings.push(format!(
            "記録のエンコーダ {} がないので、{} で書きました（値は記録と同じです）",
            recorded_encoder.as_deref().unwrap_or("（記録なし）"),
            encoded.codec
        ));
    }
    let media = media_of(&out.value.shape());
    let value_digest = out.digest;
    drop(resolved_val);
    drop(out);
    drop(lease);
    Ok(Flow::Go(Rebuilt {
        out_hash: *blake3::hash(&bytes).as_bytes(),
        out_size: bytes.len() as u64,
        out: RebuiltOut::Bytes(bytes),
        encoded,
        value_digest,
        media,
        out_format,
        original,
        inputs: prepared_inputs,
        warnings,
        work: None,
        output_meta_resolved: record.output_meta_resolved,
    }))
}

/// 流して作り直すのに使うもの（[`rebuild`] が決めたもの）。
struct StreamRebuild<'a> {
    engine: &'a EngineServices,
    ctx: &'a dyn UnitCx,
    k: i64,
    want: Digest,
    rec: RecordedInput,
    graph: &'a Graph,
    original: OriginalFile,
    original_path: &'a Path,
    anchor: Option<Anchor>,
    limits: &'a Limits,
    out_format: String,
    enc_opts: serde_json::Value,
    recorded_encoder: Option<String>,
    rules: Rules,
    part: &'a Path,
    runtime: &'a crate::edit::EngineRuntime,
    codecs: &'a kura_engine::codec::CodecSet,
}

/// 音声のバージョン k を流して作り直す（M13 段 3）：入力の記録に合う遅延の入力（アンカー → 元を記録のデコーダで。`rules.platform` が
/// 偽なら OS のデコーダの作業用のファイルを作らずに Unavailable）を、記録のライター（なければ今の組の同じ形式のもの）で
/// `part` へストリーミングで書き、値のダイジェストを記録と照合する（違えば `part` を消して Mismatch）。一時停止で止めるときは、
/// `rules.retain_work`（バージョンに戻す）なら作業用の PCM を残すフラグを立てる（再開は初めから。残っているものを使い回す。決定 A3）。
fn rebuild_stream(s: StreamRebuild<'_>) -> std::result::Result<Flow<Rebuilt>, RebuildFail> {
    let retain = s.rules.retain_work;
    let mut work: Option<WorkHandle> = None;
    let r = rebuild_stream_in(s, &mut work);
    if retain
        && matches!(r, Ok(Flow::Stop(JobEnd::Paused)))
        && let Some(w) = work.as_mut()
    {
        w.retain_on_drop();
    }
    r
}

fn rebuild_stream_in(
    s: StreamRebuild<'_>,
    work: &mut Option<WorkHandle>,
) -> std::result::Result<Flow<Rebuilt>, RebuildFail> {
    let StreamRebuild {
        engine,
        ctx,
        k,
        want,
        rec,
        graph,
        original,
        original_path,
        anchor,
        limits,
        out_format,
        enc_opts,
        recorded_encoder,
        rules,
        part,
        runtime,
        codecs,
    } = s;
    let mon = UnitMonitor(ctx);
    let layout = ctx.library().layout();
    let cx = stream::StreamCx {
        ctx,
        runtime,
        codecs,
        engine,
        layout,
        original: original_path,
        original_hash: original.hash,
        format: &rec.format,
        opts: &rec.options,
        limits,
        mon: &mon,
        class: kura_engine::budget::Class::Bulk,
    };
    // 進捗の重み：入力 1、書く回 × 回の数（記録のライター、なければ今の組の同じ形式のもの）、R2 の読み直し 0.25。GC の照合
    // （rules.progress が偽）は送らない（GC は自分の進捗を送る）
    let probe = Shape::Audio {
        rate: 48_000,
        channels: 2,
        frames: Dim::Exact(48_000),
    };
    let planned_rounds = recorded_encoder
        .as_deref()
        .and_then(|id| codecs.encoder_by_id(id))
        .or_else(|| codecs.encoder(&out_format, &probe))
        .map_or(1, |e| e.stream_passes(&out_format, &enc_opts));
    let mut passes =
        stream::Passes::new(&cx, 1.0 + f64::from(planned_rounds) + 0.25, rules.progress);
    let mut warnings: Vec<String> = Vec::new();
    passes.report(0.0, 0.0, "戻すバージョンの元を読んでいます");
    // 作業用の PCM は呼び出し側が持つ（作り直したものと一緒に返し、止める指示を見たら落とす）
    let read = stream::read_input(
        &cx,
        anchor,
        stream::Want::Recorded {
            decoded: &rec.decoded,
            platform: rules.platform,
        },
        &format!("バージョン {k} を作り直せません"),
        &mut warnings,
        &mut passes,
        work,
    )?;
    let input = match read {
        Flow::Go(stream::StreamRead::Read(input)) => input,
        Flow::Go(stream::StreamRead::Unavailable(why)) => {
            return Err(RebuildFail::Unavailable(why));
        }
        Flow::Go(stream::StreamRead::Mismatch(why)) => return Err(RebuildFail::Mismatch(why)),
        Flow::Stop(end) => return Ok(Flow::Stop(end)),
    };
    let shapes = BTreeMap::from([(InputId(0), input.value.shape())]);
    let plan = runtime
        .bulk(|e| e.compile(graph, &shapes))
        .map_err(|issues| {
            CoreError::Invalid(format!("バージョン {k} の文書を描けません：{issues}"))
        })?;
    let out_shape = plan
        .output_shapes()
        .first()
        .map(|(_, s)| *s)
        .ok_or_else(|| CoreError::Invalid("文書に出力がありません".into()))?;
    let encoder = recorded_encoder
        .as_deref()
        .and_then(|id| codecs.encoder_by_id(id))
        .filter(|e| e.can_encode(&out_format, &out_shape) && e.streams(&out_format))
        .cloned();
    if encoder.is_none() && !rules.fallback_encoder {
        return Err(CoreError::Unsupported(format!(
            "バージョン {k} の記録のエンコーダ {} がこの環境にありません",
            recorded_encoder.as_deref().unwrap_or("（記録なし）")
        ))
        .into());
    }
    if encoder.is_none() && !codecs.encode_streams(&out_format, &out_shape) {
        return Err(CoreError::Unsupported(format!(
            "バージョン {k} の結果を {out_format} に書けません"
        ))
        .into());
    }
    let sink = match &encoder {
        Some(e) => Sink::Encoder {
            encoder: e.as_ref(),
            format: &out_format,
            opts: &enc_opts,
        },
        None => Sink::Encode {
            codecs,
            format: &out_format,
            opts: &enc_opts,
        },
    };
    let rounds = encoder
        .as_ref()
        .map_or(1, |e| e.stream_passes(&out_format, &enc_opts));
    let spec = EstimateSpec::new(0)
        .stream(OutputId(0))
        .digests(true)
        .input(
            InputId(0),
            Source::Lazy {
                resident: input.resident,
            },
        )
        .output(OutputId(0), sink);
    let (_estimate, lease) = go!(
        ctx,
        "作り直しのメモリを確保できません",
        runtime.admit_bulk_with(&plan, spec, |_| 0, &mon)
    );
    let written = match stream::write_output(
        &cx,
        &plan,
        &input,
        encoder.as_ref().map(|e| e.id()),
        &out_format,
        &enc_opts,
        part,
        &passes,
        f64::from(rounds),
        rounds,
    )? {
        Flow::Go(w) => w,
        Flow::Stop(end) => return Ok(Flow::Stop(end)),
    };
    passes.finish(f64::from(rounds));
    drop(lease);
    // 値の照合（書き終えてから分かる。違えばまれなので、書いた部分の無駄は受け入れる）
    if written.encoded.value_digest != want {
        let _ = std::fs::remove_file(part);
        return Err(RebuildFail::Mismatch(format!(
            "バージョン {k} を作り直した値が記録と違うので、戻しません（記録 {want}、作り直し {}）",
            written.encoded.value_digest
        )));
    }
    let (out_hash, file_digest, out_size) = match stream::hash_part(part, &passes, &mon) {
        Ok(h) => h,
        Err(CoreError::Canceled) => match stop_end(ctx) {
            Some(end) => return Ok(Flow::Stop(end)),
            None => return Err(CoreError::Canceled.into()),
        },
        Err(e) => return Err(e.into()),
    };
    warnings.extend(written.warnings);
    let encoded = written.encoded.stamp(file_digest);
    if encoder.is_none() {
        warnings.push(format!(
            "記録のエンコーダ {} がないので、{} で書きました（値は記録と同じです）",
            recorded_encoder.as_deref().unwrap_or("（記録なし）"),
            encoded.codec
        ));
    }
    Ok(Flow::Go(Rebuilt {
        out: RebuiltOut::Part,
        out_hash,
        out_size,
        value_digest: written.encoded.value_digest,
        encoded,
        media: media_of(&out_shape),
        out_format,
        original: original.clone(),
        inputs: vec![PreparedInput {
            input: InputId(0),
            role: InputRole::Primary,
            source_hash: original.hash,
            blob_id: None,
            source_format: rec.format,
            opts: rec.options,
            decoded: rec.decoded,
            anchor: input.anchor,
        }],
        warnings,
        work: work.take(),
        output_meta_resolved: false,
    }))
}

/// GC の照合の結果（[`verify_version`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 作り直したバイト列の生の BLAKE3 がバージョンの出力と同じ（消してよい）。記録のライターが退いたものなら、作り直した値が記録と
    /// 同じ（バイト列は比べない。ADR-224）。
    Match,
    /// 値かバイト列が記録と違う（ファイルを残す：kept）。
    Mismatch(String),
    /// 今は照合できない：記録のデコーダ・エンコーダがない、OS のデコーダでしか読めない、大きすぎる、読めないなど（削除待ちの
    /// まま次回へ）。
    Defer(String),
}

/// 猶予中のバージョン `version` を、バージョンの文書と入力の記録から作り直して照合する（GC。docs/editing.md §14 の安全網 2）。読みは
/// [`read::read_recorded_input`]（アンカー → 元。OS のデコーダは呼ばない）、書くのは記録のエンコーダだけ（ほかで書くと
/// バイト列を比べられない）。ただし記録のエンコーダが退いたもの（`CodecSet::is_retired_encoder`）なら、今の組の同じ形式の
/// エンコーダで書き、値の一致だけで Match にする（ADR-224）。予算は一括の予算（`admit_bulk_with`）。止める指示（一時停止・
/// 中止）は `Flow::Stop`。
pub(crate) fn verify_version(
    engine: &EngineServices,
    ctx: &dyn UnitCx,
    version: &Version,
) -> Result<Flow<Verdict>> {
    let db = ctx.library().db();
    let found = db.read(|c| {
        Ok((
            versions::head(c, version.item_id)?,
            versions::inputs(c, version.id)?,
        ))
    });
    let (kind, inputs) = match found {
        Ok((Some(head), inputs)) => (head.kind, inputs),
        Ok((None, _)) => {
            return Ok(Flow::Go(Verdict::Defer(format!(
                "アイテム {} がありません",
                version.item_id
            ))));
        }
        Err(e) => return Ok(Flow::Go(Verdict::Defer(e.to_string()))),
    };
    let target = Target {
        to: version.version,
        version: version.clone(),
        inputs,
    };
    // 記録のライターが退いたもの（`codec::RETIRED_ENCODERS`。このビルドにない）なら、値だけで照合する：今の組の同じ形式の
    // ライターで書き、バイト列は比べない（作り直しは値を記録と照合してから書く。ADR-224）
    let retired = version
        .record()
        .ok()
        .and_then(|r| r.encoded)
        .is_some_and(|e| engine.codecs().is_retired_encoder(&e.codec));
    let rules = Rules {
        fallback_encoder: retired,
        platform: false,
        progress: false,
        retain_work: false,
    };
    // 音声の作り直しはここへストリーミングで書く（照合したら消す）
    let layout = ctx.library().layout();
    if let Err(e) = std::fs::create_dir_all(layout.staging_dir()) {
        return Ok(Flow::Go(Verdict::Defer(e.to_string())));
    }
    let part = layout
        .staging_dir()
        .join(format!("gc-{}-verify-{}.part", ctx.job(), version.id));
    let mut staging = Staging::default();
    staging.add(part.clone());
    Ok(Flow::Go(
        match rebuild(engine, ctx, version.item_id, kind, &target, rules, &part) {
            Ok(Flow::Stop(end)) => return Ok(Flow::Stop(end)),
            Ok(Flow::Go(r)) => {
                if retired || r.out_hash == version.output_hash {
                    Verdict::Match
                } else {
                    Verdict::Mismatch(format!(
                        "バージョン {} を作り直したファイルのバイト列が、記録と違います（値は同じです）",
                        version.version
                    ))
                }
            }
            Err(RebuildFail::Mismatch(why)) => Verdict::Mismatch(why),
            Err(RebuildFail::Unavailable(why)) => Verdict::Defer(why),
            Err(RebuildFail::Error(e)) => Verdict::Defer(e.to_string()),
        },
    ))
}

/// トランザクション 2（バージョンに戻す）：土台を再確認し、別のアイテムの今と同じ内容でないことを確認し、アイテムをバージョン k の列に戻し
/// （同じ内容なら日時だけ）、前のヘッドを手放し、戻したバージョンとコピーした入力を書き、下書きを片付け、自分の予告を消して結果を書く。
pub(super) fn commit_revert(
    tx: &Connection,
    o: &Out,
    now: i64,
    pinned: &std::collections::BTreeSet<[u8; 32]>,
    record_result: &Record,
) -> Result<(serde_json::Value, Vec<ledger::ReleasedBlob>)> {
    let id = o.item_id;
    let head =
        versions::head(tx, id)?.ok_or_else(|| CoreError::NotFound(format!("アイテム {id}")))?;
    if let Some(why) = base_conflict(&head, &o.base) {
        return Err(CoreError::Conflict(why));
    }
    check_target(o.to, head.version)?;
    let other: Option<i64> = tx
        .prepare_cached("SELECT id FROM items WHERE hash = ?1 AND id <> ?2")?
        .query_row(params![&o.hash[..], id], |r| r.get(0))
        .optional()?;
    if let Some(other) = other {
        return Err(CoreError::Conflict(format!(
            "戻した結果が、別のアイテム（{other}）の今と同じ内容になります"
        )));
    }
    // 戻す内容の台帳の行（使い直すなら、もうある。作り直したものはここで載せる。items のトリガと同じ食い違いの確認）
    let size = u64::try_from(o.size)
        .map_err(|_| CoreError::Invalid(format!("出力の大きさが負です: {}", o.size)))?;
    let blob = ledger::register(tx, &o.hash, &o.ext, size, now)?;
    let unchanged = head.hash == o.hash;
    if unchanged {
        tx.prepare_cached("UPDATE items SET updated_at = ?2 WHERE id = ?1")?
            .execute(params![id, now])?;
    } else {
        let n = tx
            .prepare_cached(
                "UPDATE items SET hash = ?2, ext = ?3, size_bytes = ?4, mime = ?5, width = ?6, height = ?7,
                        duration_ms = ?8, codec_info = ?9, thumb_state = 'pending',
                        proxy_state = CASE WHEN kind IN ('video', 'audio') THEN 'unknown' ELSE 'not_needed' END,
                        analysis_state = CASE WHEN kind IN ('image', 'audio') THEN 'pending' ELSE 'not_needed' END,
                        updated_at = ?10
                  WHERE id = ?1 AND hash = ?11 AND trashed_at IS NULL",
            )?
            .execute(params![
                id,
                &o.hash[..],
                o.ext,
                o.size,
                o.media_record.mime,
                o.media.width,
                o.media.height,
                o.media.duration_ms,
                o.media_record.codec_info,
                now,
                &head.hash[..],
            ])?;
        if n != 1 {
            return Err(CoreError::Conflict(
                "戻す間に、アイテムが変わりました".into(),
            ));
        }
    }
    let original = versions::get(tx, id, 0)?
        .ok_or_else(|| CoreError::NotFound(format!("アイテム {id} のバージョン 0")))?;
    versions::supersede_head(tx, id, head.version, &o.hash, &original.output_hash, now)?;
    let version = head.version + 1;
    let rebuilt = !o.reused_file;
    let record = VersionRecord {
        encoded: o.encoded.clone(),
        decoded: o.decoded.clone(),
        media: Some(o.media_record.clone()),
        warnings: o.warnings.clone(),
        revert: Some(RevertRecord {
            to: o.to,
            reused: o.reused_file,
            rebuilt,
        }),
        output_meta_resolved: o.output_meta_resolved,
        ..VersionRecord::new()
    };
    let vid = versions::insert_version(
        tx,
        &NewVersion {
            item_id: id,
            version,
            kind: VersionKind::Revert,
            doc_id: o.doc_id,
            base_version: Some(head.version),
            revert_to: Some(o.to),
            output_hash: o.hash,
            ext: &o.ext,
            size_bytes: o.size,
            format: o.format.as_deref(),
            value_digest: o.value_digest,
            width: o.media.width,
            height: o.media.height,
            duration_ms: o.media.duration_ms,
            record: &record,
            file_blob_id: Some(blob),
            file_state: FileState::Hold,
            replaced_at: None,
            job_id: o.version_job,
            now,
        },
    )?;
    let inputs: Vec<NewInput<'_>> = o
        .inputs
        .iter()
        .map(|i| NewInput {
            input: i.input,
            role: i.role,
            source_hash: i.source_hash,
            value_digest: i.value_digest,
            recorded: &i.recorded,
            anchor_id: i.anchor_id,
            blob_id: i.blob_id,
        })
        .collect();
    versions::insert_inputs(tx, vid, &inputs)?;
    let saved_doc = match o.doc_id {
        Some(doc) => Some(doc),
        None => drafts::empty_doc_id(tx)?,
    };
    let mut dropped = drafts::settle_after_save(
        tx,
        id,
        saved_doc,
        o.job,
        Base {
            hash: o.hash,
            version,
        },
    )?;
    dropped.sort_unstable();
    dropped.dedup();
    let released = if dropped.is_empty() {
        Vec::new()
    } else {
        // M26 段 3: 未ピン・参照ゼロになった `edit_ml_assets` 行を `ledger::release` より先に削除する
        crate::edit::ml_assets::delete_unreferenced_in_tx(tx, &dropped, pinned)?;
        ledger::release(tx, &dropped)?
    };
    ledger::clear_pending(tx, &o.announced)?;
    let outcome = json!({
        "outcome": if unchanged { "unchanged" } else { "saved" },
        "itemId": id,
        "version": version,
        "versionId": vid,
        "hash": hex(&o.hash),
        "ext": o.ext,
        "reused": o.shared,
        "anchor": o.anchor,
        "warnings": o.warnings,
        "revert": { "to": o.to, "reused": o.reused_file, "rebuilt": rebuilt },
    });
    record_result(tx, &outcome)?;
    Ok((outcome, released))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_before_the_head() {
        assert!(matches!(check_target(0, 0), Err(CoreError::Invalid(_))));
        assert!(check_target(0, 1).is_ok());
        assert!(check_target(2, 3).is_ok());
        for (to, head) in [(3, 3), (4, 3), (-1, 3)] {
            assert!(
                matches!(check_target(to, head), Err(CoreError::Invalid(_))),
                "{to} {head}"
            );
        }
    }

    /// 戻したバージョンのアイテムの mime・codec_info：同じ内容ならバージョンの記録、拡張子が違えば mime は拡張子、内容が違えば codec_info は空。
    #[test]
    fn media_record_keeps_the_recorded_values_only_for_the_same_contents() {
        let v = Version {
            id: 1,
            item_id: 1,
            version: 0,
            kind: VersionKind::Original,
            doc_id: None,
            base_version: None,
            revert_to: None,
            output_hash: [1; 32],
            ext: "heic".into(),
            size_bytes: 1,
            format: Some("heic".into()),
            value_digest: None,
            width: None,
            height: None,
            duration_ms: None,
            record: String::new(),
            file_blob_id: None,
            file_state: FileState::Hold,
            replaced_at: None,
            job_id: None,
            created_at: 1,
        };
        let record = VersionRecord {
            media: Some(MediaRecord {
                mime: Some("image/heic-x".into()),
                codec_info: Some("{}".into()),
            }),
            ..VersionRecord::new()
        };
        assert_eq!(
            media_record(&record, &v, "heic", true),
            MediaRecord {
                mime: Some("image/heic-x".into()),
                codec_info: Some("{}".into())
            }
        );
        let other_ext = media_record(&record, &v, "png", true);
        assert_eq!(other_ext.mime.as_deref(), Some("image/png"));
        assert_eq!(other_ext.codec_info.as_deref(), Some("{}"));
        assert_eq!(
            media_record(&record, &v, "png", false),
            MediaRecord {
                mime: Some("image/png".into()),
                codec_info: None
            }
        );
    }
}
