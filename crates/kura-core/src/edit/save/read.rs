//! 保存・作り直しの段 1・2：元の形を読み、計画と予算を作り（呼び出し側）、元を読む（docs/editing.md §14 の表・§9.4）。
//!
//! - 読み方は 3 つ（[`Reading`]）：アンカーから（記録はアンカーの元の読み取りの記録）、元を記録の識別子のデコーダで読み直す、
//!   元を組のデコーダで段の順に読む（アンカーがまだない保存）。
//! - アンカーが使えない（形・内容を読めない、ファイルがない、壊れている、別の値）ときは、保存（上書き・別名）もバージョンに戻す作り直しも、
//!   元を記録の識別子のデコーダで読み直して値のダイジェストを記録と照合する（[`read_recorded_input`]）。同じならその値で続け、
//!   通知をバージョンの記録の警告に残す（入力の記録は同じ値のアンカーを指したまま）。記録のデコーダがない・値が違えば Mismatch。
//! - OS のデコーダ（Platform の段。同じプロセスで動く）を通りうる読みは、見出し（形）を読む間と値を読む間に途中経過の
//!   `decoding` を真にしてコミットする（間の予算の確保を待つ間は外す。M14 段 4。落ちずに終われば、失敗・止めるときも偽に
//!   戻す）。そこで落ちると、次に動いたときに 0 の
//!   確認が 1 回だけ失敗にする（ADR-158 (3)(9) と同じ規則。解析のジョブの処理中のフラグと同じく、どの段が読むかは読む前に
//!   分からないので、組にその形式の Platform の段のデコーダがあれば付ける）。

use kura_engine::codec::{CodecSet, Decoder};

use super::*;
use crate::edit::EngineRuntime;

/// 読むのに使うもの（1 つのジョブの間は同じ）。
pub(super) struct ReadCx<'a> {
    pub(super) ctx: &'a dyn UnitCx,
    pub(super) runtime: &'a EngineRuntime,
    pub(super) codecs: &'a CodecSet,
    /// 元のファイル。
    pub(super) original: &'a Path,
    pub(super) limits: &'a Limits,
    pub(super) mon: &'a UnitMonitor<'a>,
}

/// 元の読み方（1 回分）。
pub(super) enum Reading<'a> {
    /// アンカーのファイル `path` を読み、`rec`（アンカーの元の読み取りの記録）と照合する。
    Anchor {
        path: PathBuf,
        rec: &'a RecordedInput,
    },
    /// 元を記録の識別子のデコーダ `decoder` で読み直し、値を `rec` と照合する。
    Recorded {
        decoder: Arc<dyn Decoder>,
        rec: &'a RecordedInput,
    },
    /// 元を組のデコーダで段の順に読む（形式 `format`・読み方 `opts`。アンカーがまだない保存）。
    Any {
        format: &'a str,
        opts: &'a DecodeOptions,
    },
}

impl Reading<'_> {
    /// OS のデコーダ（Platform の段）を通りうるか。組のどのデコーダが読むかは読む前に分からないので、組にその形式の Platform の
    /// 段のデコーダがあれば真（固定の段が先に読む形式も含む。解析のジョブと同じ判定）。
    fn platform(&self, codecs: &CodecSet) -> bool {
        match self {
            Self::Anchor { .. } => false,
            Self::Recorded { decoder, .. } => decoder.tier() == Tier::Platform,
            Self::Any { format, .. } => codecs
                .decoders_for(format)
                .iter()
                .any(|d| d.tier() == Tier::Platform),
        }
    }

    /// アンカーから読むか。
    fn is_anchor(&self) -> bool {
        matches!(self, Self::Anchor { .. })
    }

    /// 形（見出し）を読む。
    fn shape(&self, cx: &ReadCx<'_>) -> std::result::Result<Shape, EngineError> {
        match self {
            Self::Anchor { path, .. } => File::open(path)
                .map_err(EngineError::from)
                .and_then(|f| anchor::shape(&mut BufReader::new(f), cx.limits)),
            Self::Recorded { decoder, rec } => decoder
                .shape_file_monitored(cx.original, &rec.format, &rec.options, cx.limits, cx.mon)
                .and_then(|s| cx.limits.check(&s).map_err(EngineError::Limit).map(|()| s)),
            Self::Any { format, opts } => cx
                .codecs
                .shape_path_monitored(cx.original, format, opts, cx.limits, cx.mon)
                .map(|(shape, _)| shape),
        }
    }
}

/// 読みでつまずいたとき：止める指示による中止は止め方に、アンカーのエラー（中止を除く）は使えないことに、ほかは失敗に。
fn trip_err(
    ctx: &dyn UnitCx,
    what: &str,
    e: EngineError,
    from_anchor: bool,
) -> Result<Flow<String>> {
    let canceled = matches!(e.root(), EngineError::Canceled);
    if canceled && let Some(end) = stop_end(ctx) {
        return Ok(Flow::Stop(end));
    }
    if from_anchor && !canceled {
        return Ok(Flow::Go(format!("{what}：{e}")));
    }
    Err(from_engine(what, e))
}

/// OS のデコーダを通りうる読み（`platform`）なら、`f` の前に途中経過の `decoding` を真にしてコミットし、`f` が落ちずに終われば
/// （失敗・止めるときも）偽に戻す。
pub(super) fn while_decoding<T>(
    ctx: &dyn UnitCx,
    platform: bool,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    while_decoding_at(ctx, platform, 0.15, || 0.3, f)
}

/// [`while_decoding`] のフラグを、割合 `before` と読み終えたときの `after()` で画面へ送る（ストリーミングで書く経路は今の回の割合で。進捗を戻さない。
/// M13 段 3 の検証後の修正）。DB に書くのはフラグだけ（[`UnitCx::mark`]）。
pub(super) fn while_decoding_at<T>(
    ctx: &dyn UnitCx,
    platform: bool,
    before: f64,
    after: impl FnOnce() -> f64,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if !platform {
        return f();
    }
    ctx.mark(DECODING, before, "元を読んでいます")?;
    let r = f();
    match ctx.mark(DECODED, after(), "元を読みました") {
        Ok(()) => r,
        Err(err) => match r {
            Ok(_) => Err(err),
            Err(first) => {
                tracing::warn!(%err, "元を読むフラグを外せませんでした");
                Err(first)
            }
        },
    }
}

/// 複数入力（主入力＋固定の素材。M20 段 7）の 1 入力分の仕様。
pub(crate) struct MultiInputSpec {
    pub(crate) id: InputId,
    pub(crate) original: PathBuf,
    pub(crate) format: String,
    pub(crate) opts: DecodeOptions,
    /// 既存の記録（作り直し・GC 照合は常に Some。保存は既存アンカーがあるときだけ Some）。
    pub(crate) recorded: Option<RecordedInput>,
    /// 既存のアンカー（あれば）。
    pub(crate) anchor: Option<Anchor>,
}

/// 形を読み終えた 1 入力分の読み方。
pub(crate) enum PlannedReading {
    Anchor {
        anchor: Anchor,
        path: PathBuf,
        rec: RecordedInput,
    },
    Recorded {
        fallback_from: Option<Anchor>,
        decoder: Arc<dyn Decoder>,
        rec: RecordedInput,
    },
    Any {
        format: String,
        opts: DecodeOptions,
    },
}

impl PlannedReading {
    fn as_reading(&self) -> Reading<'_> {
        match self {
            Self::Anchor { path, rec, .. } => Reading::Anchor {
                path: path.clone(),
                rec,
            },
            Self::Recorded { decoder, rec, .. } => Reading::Recorded {
                decoder: decoder.clone(),
                rec,
            },
            Self::Any { format, opts } => Reading::Any { format, opts },
        }
    }

    pub(crate) fn source<'s>(&'s self, codecs: &'s CodecSet) -> Source<'s> {
        match self {
            Self::Anchor { .. } => Source::Decoder {
                decoder: &anchor::AnchorDecoder,
                format: anchor::FORMAT,
            },
            Self::Recorded { decoder, rec, .. } => Source::Decoder {
                decoder: decoder.as_ref(),
                format: &rec.format,
            },
            Self::Any { format, .. } => Source::Decode { codecs, format },
        }
    }

    pub(crate) fn path<'p>(&'p self, original: &'p Path) -> &'p Path {
        match self {
            Self::Anchor { path, .. } => path,
            Self::Recorded { .. } | Self::Any { .. } => original,
        }
    }

    pub(super) fn is_any(&self) -> bool {
        matches!(self, Self::Any { .. })
    }
}

/// 複数入力の 1 入力分の読み結果。
pub(crate) struct DecodedMultiInput {
    pub(crate) value: Value,
    pub(crate) decoded: DecodeStamp,
    pub(super) anchor: AnchorUse,
}

/// 複数入力の読みの結果。
pub(crate) enum MultiRead<P> {
    Read {
        inputs: Vec<DecodedMultiInput>,
        prep: P,
    },
    Unavailable(String),
    Mismatch(String),
}

impl<P> MultiRead<P> {
    pub(crate) fn or_mismatch(self) -> Result<(Vec<DecodedMultiInput>, P)> {
        match self {
            Self::Read { inputs, prep } => Ok((inputs, prep)),
            Self::Unavailable(why) | Self::Mismatch(why) => Err(CoreError::Mismatch(why)),
        }
    }
}

/// 1 入力分の形を読む。
fn read_shape_only(
    cx: &ReadCx<'_>,
    how: &Reading<'_>,
) -> Result<Flow<std::result::Result<Shape, String>>> {
    let platform = how.platform(cx.codecs);
    let from_anchor = how.is_anchor();
    match while_decoding_at(cx.ctx, platform, 0.1, || 0.1, || Ok(how.shape(cx)))? {
        Ok(shape) => Ok(Flow::Go(Ok(shape))),
        Err(e) => match trip_err(cx.ctx, "元の大きさを読めません", e, from_anchor)? {
            Flow::Stop(end) => Ok(Flow::Stop(end)),
            Flow::Go(why) => Ok(Flow::Go(Err(why))),
        },
    }
}

/// 1 入力分の値を読む。
fn read_value_only(
    cx: &ReadCx<'_>,
    how: &Reading<'_>,
) -> Result<Flow<std::result::Result<(Value, DecodeStamp), String>>> {
    let platform = how.platform(cx.codecs);
    let from_anchor = how.is_anchor();
    while_decoding(cx.ctx, platform, || {
        cx.ctx.progress(0.15, "元を読んでいます");
        let (codecs, original, limits, mon) = (cx.codecs, cx.original, cx.limits, cx.mon);
        let matched = |r: Recorded, rec: &RecordedInput| match r {
            Recorded::Matched { input, .. } => Ok((input.value, rec.decoded.clone())),
            Recorded::Mismatched { mismatch, .. } => Err(mismatch.to_string()),
        };
        let read = cx.runtime.bulk(|_| match how {
            Reading::Anchor { path, rec } => recorded::read_recorded(
                codecs,
                rec,
                Some(recorded::Source::Path(path)),
                None,
                limits,
                mon,
            )
            .map(|r| matched(r, rec)),
            Reading::Recorded { rec, .. } => recorded::read_recorded(
                codecs,
                rec,
                None,
                Some(recorded::Source::Path(original)),
                limits,
                mon,
            )
            .map(|r| matched(r, rec)),
            Reading::Any { format, opts } => codecs
                .decode_path(original, format, opts, limits, mon)
                .map(Ok),
        });
        match read {
            Ok(Ok(pair)) => Ok(Flow::Go(Ok(pair))),
            Ok(Err(why)) => Ok(Flow::Go(Err(why))),
            Err(e) => match trip_err(cx.ctx, "元を読めません", e, from_anchor)? {
                Flow::Stop(end) => Ok(Flow::Stop(end)),
                Flow::Go(why) => Ok(Flow::Go(Err(why))),
            },
        }
    })
}

/// 記録のデコーダを解決する（`allow_platform` が偽で Platform デコーダなら Unavailable）。
fn resolve_recorded_decoder(
    codecs: &CodecSet,
    rec: &RecordedInput,
    cant: &str,
    allow_platform: bool,
    unusable: Option<&str>,
) -> std::result::Result<Arc<dyn Decoder>, String> {
    let also = match unusable {
        Some(why) => format!("（アンカーも使えません：{why}）"),
        None => String::new(),
    };
    let Some(decoder) = codecs
        .decoder_by_id(&rec.decoded.codec)
        .filter(|d| d.can_decode(&rec.format))
        .cloned()
    else {
        return Err(format!(
            "{cant}：記録のデコーダ {} がこの環境にありません{also}",
            rec.decoded.codec
        ));
    };
    if !allow_platform && decoder.tier() == Tier::Platform {
        return Err(format!(
            "{cant}：記録のデコーダ {} は OS のデコーダなので、ここでは読みません{also}",
            rec.decoded.codec
        ));
    }
    Ok(decoder)
}

/// 複数入力（主入力＋固定素材）を 3 段で読む：(1) 全入力の形を読む（アンカー見出し不可時は記録デコーダへフォールバック）、
/// (2) 全入力の形で計画・予算確保（`plan_fn`）、(3) 全入力の値を読む（アンカー本文不可時は記録デコーダへフォールバック）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_multi_inputs<P>(
    ctx: &dyn UnitCx,
    runtime: &EngineRuntime,
    codecs: &CodecSet,
    layout: &Layout,
    limits: &Limits,
    mon: &UnitMonitor<'_>,
    specs: &[MultiInputSpec],
    cant: &str,
    allow_platform: bool,
    warnings: &mut Vec<String>,
    plan_fn: impl FnOnce(
        &[(InputId, &MultiInputSpec, &PlannedReading)],
        &BTreeMap<InputId, Shape>,
    ) -> Result<Flow<P>>,
) -> Result<Flow<MultiRead<P>>> {
    let mut planned_opt: Vec<Option<PlannedReading>> = (0..specs.len()).map(|_| None).collect();
    let mut shapes: BTreeMap<InputId, Shape> = BTreeMap::new();

    // 1a. 同一ファイル×同一形式の `Any` 複数入力は `shapes_path_batch` で 1 パス一括取得する（M22 段 3）
    let mut any_shape_groups: BTreeMap<(PathBuf, String), Vec<usize>> = BTreeMap::new();
    let mut rec_shape_groups: BTreeMap<(PathBuf, String, String), Vec<usize>> = BTreeMap::new();
    for (idx, spec) in specs.iter().enumerate() {
        match (&spec.recorded, &spec.anchor) {
            (None, _) => {
                any_shape_groups
                    .entry((spec.original.clone(), spec.format.clone()))
                    .or_default()
                    .push(idx);
            }
            (Some(rec), None) => {
                rec_shape_groups
                    .entry((
                        spec.original.clone(),
                        rec.format.clone(),
                        rec.decoded.codec.clone(),
                    ))
                    .or_default()
                    .push(idx);
            }
            (Some(_), Some(_)) => {}
        }
    }
    for ((path, format), indices) in any_shape_groups {
        if indices.len() < 2 {
            continue;
        }
        let opts: Vec<DecodeOptions> = indices.iter().map(|&i| specs[i].opts.clone()).collect();
        let platform = codecs
            .decoders_for(&format)
            .iter()
            .any(|d| d.tier() == Tier::Platform);
        let batch = while_decoding_at(
            ctx,
            platform,
            0.1,
            || 0.1,
            || Ok(runtime.bulk(|_| codecs.shapes_path_batch(&path, &format, &opts, limits, mon))),
        )?;
        match batch {
            Ok((batch_shapes, _)) => {
                for (&idx, shape) in indices.iter().zip(batch_shapes) {
                    shapes.insert(specs[idx].id, shape);
                    planned_opt[idx] = Some(PlannedReading::Any {
                        format: specs[idx].format.clone(),
                        opts: specs[idx].opts.clone(),
                    });
                }
            }
            Err(e) => match trip_err(ctx, "元の大きさを読めません", e, false)? {
                Flow::Stop(end) => return Ok(Flow::Stop(end)),
                Flow::Go(why) => {
                    return Ok(Flow::Go(MultiRead::Mismatch(format!("{cant}：{why}"))));
                }
            },
        }
    }
    for ((path, format, _codec_id), indices) in rec_shape_groups {
        if indices.len() < 2 {
            continue;
        }
        let Some(first_rec) = specs[indices[0]].recorded.as_ref() else {
            continue;
        };
        let decoder = match resolve_recorded_decoder(codecs, first_rec, cant, allow_platform, None)
        {
            Ok(d) => d,
            Err(msg) => return Ok(Flow::Go(MultiRead::Unavailable(msg))),
        };
        let opts: Vec<DecodeOptions> = indices.iter().map(|&i| specs[i].opts.clone()).collect();
        let platform = decoder.tier() == Tier::Platform;
        let batch = while_decoding_at(
            ctx,
            platform,
            0.1,
            || 0.1,
            || {
                Ok(runtime.bulk(|_| {
                    if opts.iter().any(|o| o.layer.is_some())
                        && !decoder.supports_layer_decode(&format)
                    {
                        return Err(EngineError::Unsupported(format!(
                            "デコーダ {} はレイヤー指定読み出しに対応していません",
                            decoder.id()
                        )));
                    }
                    let batch_shapes =
                        decoder.shapes_file_batch(&path, &format, &opts, limits, mon)?;
                    for sh in &batch_shapes {
                        limits.check(sh).map_err(EngineError::Limit)?;
                    }
                    Ok(batch_shapes)
                }))
            },
        )?;
        match batch {
            Ok(batch_shapes) => {
                for (&idx, shape) in indices.iter().zip(batch_shapes) {
                    let Some(rec) = specs[idx].recorded.clone() else {
                        continue;
                    };
                    shapes.insert(specs[idx].id, shape);
                    planned_opt[idx] = Some(PlannedReading::Recorded {
                        fallback_from: None,
                        decoder: decoder.clone(),
                        rec,
                    });
                }
            }
            Err(e) => match trip_err(ctx, "元の大きさを読めません", e, false)? {
                Flow::Stop(end) => return Ok(Flow::Stop(end)),
                Flow::Go(why) => {
                    return Ok(Flow::Go(MultiRead::Mismatch(format!("{cant}：{why}"))));
                }
            },
        }
    }

    // 1b. 残りの単独・アンカー入力の形を個別に読む
    for (idx, spec) in specs.iter().enumerate() {
        if planned_opt[idx].is_some() {
            continue;
        }
        let cx = ReadCx {
            ctx,
            runtime,
            codecs,
            original: &spec.original,
            limits,
            mon,
        };
        let (reading, shape) = match (&spec.recorded, &spec.anchor) {
            (Some(rec), Some(a)) => {
                let path = layout.content_path(&a.hash, &a.ext);
                let anchor_how = Reading::Anchor {
                    path: path.clone(),
                    rec,
                };
                match read_shape_only(&cx, &anchor_how)? {
                    Flow::Stop(end) => return Ok(Flow::Stop(end)),
                    Flow::Go(Ok(shape)) => (
                        PlannedReading::Anchor {
                            anchor: a.clone(),
                            path,
                            rec: rec.clone(),
                        },
                        shape,
                    ),
                    Flow::Go(Err(why)) => {
                        warnings.push(format!(
                            "アンカーが使えないので、元を読み直しました（{why}）"
                        ));
                        let decoder = match resolve_recorded_decoder(
                            codecs,
                            rec,
                            cant,
                            allow_platform,
                            Some(&why),
                        ) {
                            Ok(d) => d,
                            Err(msg) => return Ok(Flow::Go(MultiRead::Unavailable(msg))),
                        };
                        let rec_how = Reading::Recorded {
                            decoder: decoder.clone(),
                            rec,
                        };
                        match read_shape_only(&cx, &rec_how)? {
                            Flow::Stop(end) => return Ok(Flow::Stop(end)),
                            Flow::Go(Ok(shape)) => (
                                PlannedReading::Recorded {
                                    fallback_from: Some(a.clone()),
                                    decoder,
                                    rec: rec.clone(),
                                },
                                shape,
                            ),
                            Flow::Go(Err(err)) => {
                                return Ok(Flow::Go(MultiRead::Mismatch(format!(
                                    "{cant}：{err}（アンカーも使えません：{why}）"
                                ))));
                            }
                        }
                    }
                }
            }
            (Some(rec), None) => {
                let decoder =
                    match resolve_recorded_decoder(codecs, rec, cant, allow_platform, None) {
                        Ok(d) => d,
                        Err(msg) => return Ok(Flow::Go(MultiRead::Unavailable(msg))),
                    };
                let rec_how = Reading::Recorded {
                    decoder: decoder.clone(),
                    rec,
                };
                match read_shape_only(&cx, &rec_how)? {
                    Flow::Stop(end) => return Ok(Flow::Stop(end)),
                    Flow::Go(Ok(shape)) => (
                        PlannedReading::Recorded {
                            fallback_from: None,
                            decoder,
                            rec: rec.clone(),
                        },
                        shape,
                    ),
                    Flow::Go(Err(err)) => {
                        return Ok(Flow::Go(MultiRead::Mismatch(format!("{cant}：{err}"))));
                    }
                }
            }
            (None, _) => {
                let any_how = Reading::Any {
                    format: &spec.format,
                    opts: &spec.opts,
                };
                match read_shape_only(&cx, &any_how)? {
                    Flow::Stop(end) => return Ok(Flow::Stop(end)),
                    Flow::Go(Ok(shape)) => (
                        PlannedReading::Any {
                            format: spec.format.clone(),
                            opts: spec.opts.clone(),
                        },
                        shape,
                    ),
                    Flow::Go(Err(err)) => {
                        return Ok(Flow::Go(MultiRead::Mismatch(format!("{cant}：{err}"))));
                    }
                }
            }
        };
        shapes.insert(spec.id, shape);
        planned_opt[idx] = Some(reading);
    }
    let mut planned: Vec<PlannedReading> = Vec::with_capacity(specs.len());
    for p in planned_opt {
        planned.push(p.ok_or_else(|| CoreError::Invalid("入力の形が揃いませんでした".into()))?);
    }

    // 2. 全入力の形で計画と予算を作る
    let refs: Vec<(InputId, &MultiInputSpec, &PlannedReading)> = specs
        .iter()
        .zip(&planned)
        .map(|(s, p)| (s.id, s, p))
        .collect();
    let prep = match plan_fn(&refs, &shapes)? {
        Flow::Go(prep) => prep,
        Flow::Stop(end) => return Ok(Flow::Stop(end)),
    };

    // 3a. 同一ファイルの複数 `Any` / `Recorded` 入力を 1 パス一括読み込みする（M22 段 3）
    let mut decoded_slots: Vec<Option<DecodedMultiInput>> =
        (0..specs.len()).map(|_| None).collect();
    let mut any_val_groups: BTreeMap<(PathBuf, String), Vec<usize>> = BTreeMap::new();
    let mut rec_val_groups: BTreeMap<(PathBuf, String, String), Vec<usize>> = BTreeMap::new();
    for (idx, (spec, reading)) in specs.iter().zip(&planned).enumerate() {
        match reading {
            PlannedReading::Any { format, .. } => {
                any_val_groups
                    .entry((spec.original.clone(), format.clone()))
                    .or_default()
                    .push(idx);
            }
            PlannedReading::Recorded { decoder, rec, .. } => {
                rec_val_groups
                    .entry((
                        spec.original.clone(),
                        rec.format.clone(),
                        decoder.id().to_string(),
                    ))
                    .or_default()
                    .push(idx);
            }
            PlannedReading::Anchor { .. } => {}
        }
    }
    for ((path, format), indices) in any_val_groups {
        if indices.len() < 2 {
            continue;
        }
        let opts: Vec<DecodeOptions> = indices.iter().map(|&i| specs[i].opts.clone()).collect();
        let platform = codecs
            .decoders_for(&format)
            .iter()
            .any(|d| d.tier() == Tier::Platform);
        let batch = while_decoding(ctx, platform, || {
            ctx.progress(0.15, "元を読んでいます");
            match runtime.bulk(|_| codecs.decode_path_batch(&path, &format, &opts, limits, mon)) {
                Ok(pairs) => Ok(Flow::Go(Ok(pairs))),
                Err(e) => match trip_err(ctx, "元を読めません", e, false)? {
                    Flow::Stop(end) => Ok(Flow::Stop(end)),
                    Flow::Go(why) => Ok(Flow::Go(Err(why))),
                },
            }
        })?;
        match batch {
            Flow::Stop(end) => return Ok(Flow::Stop(end)),
            Flow::Go(Err(why)) => {
                return Ok(Flow::Go(MultiRead::Mismatch(format!("{cant}：{why}"))));
            }
            Flow::Go(Ok(pairs)) => {
                for (&idx, (value, decoded)) in indices.iter().zip(pairs) {
                    decoded_slots[idx] = Some(DecodedMultiInput {
                        value,
                        decoded,
                        anchor: AnchorUse::None,
                    });
                }
            }
        }
    }
    for ((path, format, codec_id), indices) in rec_val_groups {
        if indices.len() < 2 {
            continue;
        }
        let opts: Vec<DecodeOptions> = indices.iter().map(|&i| specs[i].opts.clone()).collect();
        let platform = codecs
            .decoder_by_id(&codec_id)
            .is_some_and(|d| d.tier() == Tier::Platform);
        let batch = while_decoding(ctx, platform, || {
            ctx.progress(0.15, "元を読んでいます");
            match runtime.bulk(|_| {
                codecs.decode_with_path_batch(&codec_id, &path, &format, &opts, limits, mon)
            }) {
                Ok(pairs) => Ok(Flow::Go(Ok(pairs))),
                Err(e) => match trip_err(ctx, "元を読めません", e, false)? {
                    Flow::Stop(end) => Ok(Flow::Stop(end)),
                    Flow::Go(why) => Ok(Flow::Go(Err(why))),
                },
            }
        })?;
        match batch {
            Flow::Stop(end) => return Ok(Flow::Stop(end)),
            Flow::Go(Err(why)) => {
                let any_fallback = indices.iter().any(|&i| {
                    matches!(
                        &planned[i],
                        PlannedReading::Recorded {
                            fallback_from: Some(_),
                            ..
                        }
                    )
                });
                let suffix = if any_fallback {
                    "（アンカーも使えません）"
                } else {
                    ""
                };
                return Ok(Flow::Go(MultiRead::Mismatch(format!(
                    "{cant}：{why}{suffix}"
                ))));
            }
            Flow::Go(Ok(pairs)) => {
                for (&idx, (value, stamp)) in indices.iter().zip(pairs) {
                    let PlannedReading::Recorded {
                        fallback_from, rec, ..
                    } = &planned[idx]
                    else {
                        continue;
                    };
                    if stamp.value_digest != rec.decoded.value_digest {
                        let mismatch = kura_engine::error::Mismatch::SourceChanged {
                            codec: codec_id.clone(),
                            expected: rec.decoded.value_digest,
                            got: stamp.value_digest,
                        };
                        let suffix = if fallback_from.is_some() {
                            "（アンカーも使えません）"
                        } else {
                            ""
                        };
                        return Ok(Flow::Go(MultiRead::Mismatch(format!(
                            "{cant}：{mismatch}{suffix}"
                        ))));
                    }
                    let anchor = match fallback_from {
                        Some(a) => AnchorUse::Fallback(a.clone()),
                        None => AnchorUse::None,
                    };
                    decoded_slots[idx] = Some(DecodedMultiInput {
                        value,
                        decoded: rec.decoded.clone(),
                        anchor,
                    });
                }
            }
        }
    }

    // 3b. 残りの単独・アンカー入力の値を個別に読む
    for (idx, (spec, reading)) in specs.iter().zip(planned).enumerate() {
        if decoded_slots[idx].is_some() {
            continue;
        }
        let cx = ReadCx {
            ctx,
            runtime,
            codecs,
            original: &spec.original,
            limits,
            mon,
        };
        let how = reading.as_reading();
        match (read_value_only(&cx, &how)?, reading) {
            (Flow::Stop(end), _) => return Ok(Flow::Stop(end)),
            (Flow::Go(Ok((value, decoded))), PlannedReading::Anchor { anchor, .. }) => {
                decoded_slots[idx] = Some(DecodedMultiInput {
                    value,
                    decoded,
                    anchor: AnchorUse::Existing(anchor),
                });
            }
            (Flow::Go(Ok((value, decoded))), PlannedReading::Recorded { fallback_from, .. }) => {
                let anchor = match fallback_from {
                    Some(a) => AnchorUse::Fallback(a),
                    None => AnchorUse::None,
                };
                decoded_slots[idx] = Some(DecodedMultiInput {
                    value,
                    decoded,
                    anchor,
                });
            }
            (Flow::Go(Ok((value, decoded))), PlannedReading::Any { .. }) => {
                decoded_slots[idx] = Some(DecodedMultiInput {
                    value,
                    decoded,
                    anchor: AnchorUse::None,
                });
            }
            (Flow::Go(Err(why)), PlannedReading::Anchor { anchor, rec, .. }) => {
                // アンカーのヘッダは読めたが内容が壊れていた／食い違った：元を記録デコーダで読み直す
                warnings.push(format!(
                    "アンカーが使えないので、元を読み直しました（{why}）"
                ));
                let decoder = match resolve_recorded_decoder(
                    codecs,
                    &rec,
                    cant,
                    allow_platform,
                    Some(&why),
                ) {
                    Ok(d) => d,
                    Err(msg) => return Ok(Flow::Go(MultiRead::Unavailable(msg))),
                };
                let rec_how = Reading::Recorded { decoder, rec: &rec };
                match read_value_only(&cx, &rec_how)? {
                    Flow::Stop(end) => return Ok(Flow::Stop(end)),
                    Flow::Go(Ok((value, decoded))) => {
                        if shapes.get(&spec.id) != Some(&value.shape()) {
                            return Ok(Flow::Go(MultiRead::Mismatch(format!(
                                "{cant}：元を読み直した大きさがアンカーと違います（アンカーも使えません：{why}）"
                            ))));
                        }
                        decoded_slots[idx] = Some(DecodedMultiInput {
                            value,
                            decoded,
                            anchor: AnchorUse::Fallback(anchor),
                        });
                    }
                    Flow::Go(Err(err)) => {
                        return Ok(Flow::Go(MultiRead::Mismatch(format!(
                            "{cant}：{err}（アンカーも使えません：{why}）"
                        ))));
                    }
                }
            }
            (Flow::Go(Err(why)), PlannedReading::Recorded { fallback_from, .. }) => {
                let suffix = if fallback_from.is_some() {
                    "（アンカーも使えません）"
                } else {
                    ""
                };
                return Ok(Flow::Go(MultiRead::Mismatch(format!(
                    "{cant}：{why}{suffix}"
                ))));
            }
            (Flow::Go(Err(why)), PlannedReading::Any { .. }) => {
                return Ok(Flow::Go(MultiRead::Mismatch(format!("{cant}：{why}"))));
            }
        }
    }
    let mut decoded_inputs = Vec::with_capacity(specs.len());
    for slot in decoded_slots {
        decoded_inputs.push(
            slot.ok_or_else(|| CoreError::Invalid("入力の読み込み結果が揃いませんでした".into()))?,
        );
    }
    Ok(Flow::Go(MultiRead::Read {
        inputs: decoded_inputs,
        prep,
    }))
}
