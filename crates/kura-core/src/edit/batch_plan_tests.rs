//! `batch_plan`（一括加工の純粋 FSM・段階的判断ロジック）の 3 系統オラクル単体テスト（ADR-305）。
//!
//! 1. **互換性オラクル（Compatibility）**: 短絡読み取り順序・エラー分類・命名・集計・後続ジョブ
//! 2. **独立不変条件オラクル（Independent Invariants）**: 粘着優先順位 30 状態独立期待表・活性不変条件・正規化
//! 3. **メタモルフィック・全組合せマトリクス**: 全ポリシー × 全属性カルテシアン積、全段エラー注入、前提条件短絡
//!
//! 実 DB・本番投入配線・ロック順・一過性譲り統合テストは `batch_plan_db_tests.rs` に分離。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kura_engine::EngineError;
use kura_engine::doc::NodeId;
use kura_engine::recipe::{BindError, SettingKey};
use serde_json::json;

use super::batch::{BatchMode, GROUP_ITEMS, GROUP_TIME, NAME_PLACEHOLDER};
use super::batch_plan::{
    BatchSkipPolicy, BatchStop, CancelAction, EnqueueRowState, NormalizedBatchMode, PLAN_INPUT_V1,
    PLAN_INPUT_V2, PlannedEnqueueRow, ProcessAction, ProcessActionInput, RowErrorDecision,
    RowReason, SkipHeadFacts, StagedSkipDecision, UndoVersionTarget, build_summary_json,
    check_batch_retry_preconditions, check_undo_enqueue_preconditions, decide_bind_failure,
    decide_commit_error, decide_follow_up_jobs, decide_prepare_error, decide_undo_error,
    decide_unwritable_fallbacks, dedup_item_ids, evaluate_skip_staged, evaluate_undo_version_match,
    is_supported_input_version, normalize_batch_request, observe_stop, plan_dispatch_count,
    plan_enqueue_rows, plan_process_action, plan_save_as_names,
};
use crate::CoreError;
use crate::import::MediaKind;
use crate::jobs::{Control, JobKind, JobState};

// ===== 1. 全組合せスキップマトリクス＋短絡読み取り順＋全段エラー注入 =====

#[test]
fn staged_skip_cartesian_matrix_and_short_circuit_and_all_stage_errors() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct H {
        trashed: bool,
        kind: MediaKind,
    }

    let policies = [
        BatchSkipPolicy::for_overwrite(false),
        BatchSkipPolicy::for_overwrite(true),
        BatchSkipPolicy::for_save_as(),
        BatchSkipPolicy::for_merge(),
        BatchSkipPolicy::for_undo(),
    ];
    let kinds = [
        MediaKind::Image,
        MediaKind::Audio,
        MediaKind::Video,
        MediaKind::Font,
    ];

    // 1) 全 (policy × exists × trashed × kind × open × pending × draft) カルテシアン積 + 読取順トレース検証
    let mut combos = 0usize;
    for policy in policies {
        for exists in [false, true] {
            for trashed in [false, true] {
                for kind in kinds {
                    for open in [false, true] {
                        for pending in [false, true] {
                            for draft in [false, true] {
                                combos += 1;
                                let calls = Arc::new(Mutex::new(Vec::<&'static str>::new()));
                                let (c1, c2, c3, c4) = (
                                    Arc::clone(&calls),
                                    Arc::clone(&calls),
                                    Arc::clone(&calls),
                                    Arc::clone(&calls),
                                );
                                let res = evaluate_skip_staged(
                                    policy,
                                    move || {
                                        c1.lock().unwrap().push("head");
                                        Ok(exists.then_some(H { trashed, kind }))
                                    },
                                    |h| SkipHeadFacts {
                                        trashed: h.trashed,
                                        kind: h.kind,
                                    },
                                    move || {
                                        c2.lock().unwrap().push("open");
                                        open
                                    },
                                    move || {
                                        c3.lock().unwrap().push("pending");
                                        Ok(pending)
                                    },
                                    move || {
                                        c4.lock().unwrap().push("draft");
                                        Ok(draft)
                                    },
                                );

                                // 独立オラクル（期待結果＋期待呼出列）
                                let mut expected_calls = vec!["head"];
                                let expected_code: Option<&str> = if !exists {
                                    Some("Gone")
                                } else if trashed {
                                    Some("Trashed")
                                } else if !matches!(kind, MediaKind::Image | MediaKind::Audio) {
                                    Some("Kind")
                                } else {
                                    if policy.skip_open {
                                        expected_calls.push("open");
                                    }
                                    if policy.skip_open && open {
                                        Some("Open")
                                    } else {
                                        expected_calls.push("pending");
                                        if pending {
                                            Some("SavePending")
                                        } else {
                                            if policy.skip_drafts {
                                                expected_calls.push("draft");
                                            }
                                            if policy.skip_drafts && draft {
                                                Some("Draft")
                                            } else {
                                                None
                                            }
                                        }
                                    }
                                };

                                assert_eq!(*calls.lock().unwrap(), expected_calls);
                                match expected_code {
                                    None => assert_eq!(
                                        res,
                                        StagedSkipDecision::Proceed(H { trashed, kind })
                                    ),
                                    Some(code) => match res {
                                        StagedSkipDecision::Reject(r) => {
                                            assert_eq!(r.state, "skipped");
                                            assert_eq!(r.code, code);
                                        }
                                        other => panic!("expected skip {code}, got {other:?}"),
                                    },
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(combos, 5 * 2 * 2 * 4 * 2 * 2 * 2);

    // 2) 失敗しうる全 3 段（head / pending / draft）での DB エラー注入が failed に昇格すること
    let ok_head = H {
        trashed: false,
        kind: MediaKind::Image,
    };
    let head_err = evaluate_skip_staged(
        BatchSkipPolicy::for_undo(),
        || Err::<Option<H>, _>(CoreError::Invalid("head-err".into())),
        |h| SkipHeadFacts {
            trashed: h.trashed,
            kind: h.kind,
        },
        || panic!("unreachable"),
        || panic!("unreachable"),
        || panic!("unreachable"),
    );
    assert!(
        matches!(head_err, StagedSkipDecision::Reject(r) if r.state == "failed" && r.code == "Invalid")
    );

    let pend_err = evaluate_skip_staged(
        BatchSkipPolicy::for_undo(),
        || Ok(Some(ok_head)),
        |h| SkipHeadFacts {
            trashed: h.trashed,
            kind: h.kind,
        },
        || false,
        || Err(CoreError::Invalid("pending-err".into())),
        || panic!("pending 失敗後に draft を呼んではならない"),
    );
    assert!(
        matches!(pend_err, StagedSkipDecision::Reject(r) if r.state == "failed" && r.code == "Invalid")
    );

    let draft_err = evaluate_skip_staged(
        BatchSkipPolicy::for_undo(),
        || Ok(Some(ok_head)),
        |h| SkipHeadFacts {
            trashed: h.trashed,
            kind: h.kind,
        },
        || false,
        || Ok(false),
        || Err(CoreError::Invalid("draft-err".into())),
    );
    assert!(
        matches!(draft_err, StagedSkipDecision::Reject(r) if r.state == "failed" && r.code == "Invalid")
    );
}

#[test]
fn undo_version_match_and_bind_fallback_summary_follow_up_contracts() {
    assert_eq!(
        evaluate_undo_version_match(1, None),
        Err(RowReason::skipped(
            "Gone",
            "元の一括処理で追加したバージョンがありません".into(),
        ))
    );
    let changed = evaluate_undo_version_match(3, Some((2, Some(1)))).unwrap_err();
    assert_eq!(
        (changed.state, changed.code.as_str()),
        ("skipped", "Changed")
    );
    assert!(changed.message.contains("バージョン 2") && changed.message.contains("バージョン 3"));
    assert_eq!(
        evaluate_undo_version_match(2, Some((2, Some(1)))),
        Ok(UndoVersionTarget {
            at: 2,
            before: Some(1)
        })
    );

    let miss = decide_bind_failure(BindError::Missing {
        node: NodeId(1),
        param: "grid".into(),
        key: SettingKey::Grid,
    });
    assert_eq!(
        (miss.state, miss.code.as_str()),
        ("skipped", "NotApplicable")
    );
    assert_eq!(
        decide_bind_failure(BindError::NoLength {
            node: NodeId(1),
            param: "at".into(),
        })
        .code,
        "NotApplicable"
    );
    let kind_err = decide_bind_failure(BindError::Kind);
    assert_eq!(
        (kind_err.state, kind_err.code.as_str()),
        ("failed", "Invalid")
    );
    let recipe_err = decide_bind_failure(BindError::Recipe(EngineError::Limit("huge".into())));
    assert_eq!(
        (recipe_err.state, recipe_err.code.as_str()),
        ("failed", "TooLarge")
    );

    assert_eq!(
        decide_unwritable_fallbacks(true, MediaKind::Image),
        &[] as &[&str]
    );
    assert_eq!(
        decide_unwritable_fallbacks(true, MediaKind::Audio),
        &[] as &[&str]
    );
    assert_eq!(
        decide_unwritable_fallbacks(false, MediaKind::Image),
        &["png"]
    );
    assert_eq!(
        decide_unwritable_fallbacks(false, MediaKind::Audio),
        &["ogg", "wav"]
    );

    assert_eq!(
        build_summary_json(&[("saved".into(), 3), ("skipped".into(), 1)]),
        json!({
            "v": 1,
            "counts": {
                "saved": 3, "unchanged": 0, "existing": 0, "skipped": 1,
                "failed": 0, "canceled": 0, "pending": 0,
            }
        })
    );
    assert_eq!(decide_follow_up_jobs(&[]), vec![]);
    assert_eq!(
        decide_follow_up_jobs(&[MediaKind::Image]),
        vec![JobKind::Thumbnail, JobKind::Analyze]
    );
    assert_eq!(
        decide_follow_up_jobs(&[MediaKind::Audio]),
        vec![JobKind::Thumbnail, JobKind::Analyze, JobKind::Proxy]
    );
    assert_eq!(
        decide_follow_up_jobs(&[MediaKind::Font]),
        vec![JobKind::Thumbnail]
    );
}

// ===== 2. 独立期待表による粘着停止 30 状態＋活性不変条件＋正規化 =====

#[test]
fn sticky_stop_fsm_exhaustive_30_state_independent_oracle_and_lazy_yield() {
    let controls = [Control::Continue, Control::Pause, Control::Cancel];
    let yields = [false, true];
    let prevs = [
        None,
        Some(BatchStop::Yield),
        Some(BatchStop::Paused),
        Some(BatchStop::Canceled),
        Some(BatchStop::Finished),
    ];

    let mut visited = 0usize;
    for &ctrl in &controls {
        for &yld in &yields {
            for &prev in &prevs {
                visited += 1;
                let yield_calls = AtomicUsize::new(0);
                let tr = observe_stop(
                    ctrl,
                    || {
                        yield_calls.fetch_add(1, Ordering::Relaxed);
                        yld
                    },
                    prev,
                );

                // 独立期待仕様（実装の式を再利用しない）
                let expected_next = match (ctrl, prev, yld) {
                    (Control::Cancel, _, _) | (_, Some(BatchStop::Canceled), _) => {
                        Some(BatchStop::Canceled)
                    }
                    (Control::Pause, _, _) => Some(BatchStop::Paused),
                    (Control::Continue, Some(p), _) => Some(p),
                    (Control::Continue, None, true) => Some(BatchStop::Yield),
                    (Control::Continue, None, false) => None,
                };
                let expected_cancel_action = if expected_next == Some(BatchStop::Canceled)
                    && prev != Some(BatchStop::Canceled)
                {
                    CancelAction::CancelPendingRowsAndDropReady
                } else {
                    CancelAction::None
                };
                let expected_set_yielding = expected_next == Some(BatchStop::Yield);
                let expected_yield_calls = usize::from(ctrl == Control::Continue && prev.is_none());

                assert_eq!(
                    tr.next, expected_next,
                    "ctrl={ctrl:?}, yld={yld}, prev={prev:?}"
                );
                assert_eq!(tr.cancel_action, expected_cancel_action);
                assert_eq!(tr.set_yielding, expected_set_yielding);
                assert_eq!(
                    yield_calls.load(Ordering::Relaxed),
                    expected_yield_calls,
                    "should_yield は Continue && prev.is_none() のときのみ評価されること"
                );
            }
        }
    }
    assert_eq!(visited, 30);
}

#[test]
fn request_normalization_dedup_and_save_as_names_invariants() {
    assert!(is_supported_input_version(PLAN_INPUT_V1));
    assert!(is_supported_input_version(PLAN_INPUT_V2));
    assert!(!is_supported_input_version(0));
    assert!(!is_supported_input_version(3));

    let ids = vec![5, 2, 5, 8, 2, 1, 8];
    let d1 = dedup_item_ids(&ids);
    assert_eq!(d1, vec![5, 2, 8, 1]);
    assert_eq!(dedup_item_ids(&d1), d1);

    assert!(matches!(
        normalize_batch_request(&[1], &BatchMode::SaveAs { name: "   ".into() }, false),
        Err(CoreError::Invalid(_))
    ));
    assert!(matches!(
        normalize_batch_request(&[], &BatchMode::Overwrite, false),
        Err(CoreError::Invalid(_))
    ));
    let n = normalize_batch_request(
        &[3, 1, 3],
        &BatchMode::SaveAs {
            name: "  が\u{3099} {名前}  ".into(),
        },
        true,
    )
    .unwrap();
    assert_eq!(n.items, vec![3, 1]);
    assert_eq!(n.input_v, PLAN_INPUT_V2);
    assert!(matches!(n.mode, NormalizedBatchMode::SaveAs { ref name } if name.starts_with('が')));

    let rows = plan_enqueue_rows(&[10, 20, 30], Some(20));
    assert_eq!(
        rows,
        vec![
            PlannedEnqueueRow {
                ord: 0,
                item_id: 10,
                state: EnqueueRowState::Pending,
            },
            PlannedEnqueueRow {
                ord: 1,
                item_id: 20,
                state: EnqueueRowState::SkippedOpen {
                    code: "Open",
                    message: "エディタで開いているのでスキップしました",
                },
            },
            PlannedEnqueueRow {
                ord: 2,
                item_id: 30,
                state: EnqueueRowState::Pending,
            },
        ]
    );
    assert!(
        plan_enqueue_rows(&[10, 20], None)
            .iter()
            .all(|r| r.state == EnqueueRowState::Pending)
    );

    let (name, stem) = plan_save_as_names(&format!("{NAME_PLACEHOLDER}/a\0b"), "絵");
    assert_eq!((name.as_str(), stem.as_str()), ("絵/a\0b", "絵_a_b"));
    assert_eq!(
        plan_save_as_names("   {名前}   ", "   "),
        ("コピー".into(), "コピー".into())
    );
}

// ===== 3. メタモルフィック・活性不変条件・競合リトライ・前提条件短絡マトリクス =====

#[test]
fn process_dispatch_and_action_liveness_and_boundary_invariants() {
    // max_workers == 0 でも最低 1 にクランプされ活性を維持する
    assert_eq!(plan_dispatch_count(None, 0, 0, 3), 1);
    assert_eq!(plan_dispatch_count(None, 2, 5, 3), 0);

    // 網羅的活性不変条件: 配分後に PollWorker を返すなら必ず処理中ワーカーが存在する（in_flight_after > 0）
    let stops = [
        None,
        Some(BatchStop::Paused),
        Some(BatchStop::Yield),
        Some(BatchStop::Canceled),
    ];
    let elapsed_opts = [
        None,
        Some(Duration::from_millis(1)),
        Some(GROUP_TIME - Duration::from_millis(1)),
        Some(GROUP_TIME),
    ];
    for &stop in &stops {
        for max_workers in [0usize, 1, 2] {
            for in_flight in [0usize, 1, 2] {
                for queue_len in [0usize, 1, 3] {
                    for ready_len in [0usize, 1, GROUP_ITEMS - 1, GROUP_ITEMS] {
                        for &group_elapsed in &elapsed_opts {
                            let disp = plan_dispatch_count(stop, max_workers, in_flight, queue_len);
                            let in_flight_after = in_flight + disp;
                            let queue_after = queue_len - disp;
                            let act = plan_process_action(ProcessActionInput {
                                stop,
                                in_flight: in_flight_after,
                                queue_len: queue_after,
                                ready_len,
                                group_elapsed,
                            });
                            if act == ProcessAction::PollWorker {
                                assert!(
                                    in_flight_after > 0,
                                    "活性違反 (in_flight_after==0 で PollWorker): stop={stop:?} max={max_workers} in_flight={in_flight} q={queue_len} ready={ready_len}"
                                );
                            }
                            if stop == Some(BatchStop::Canceled) {
                                assert_ne!(act, ProcessAction::FlushCommitGroup);
                            }
                        }
                    }
                }
            }
        }
    }

    // 具体的な境界契約:
    // 1) 末尾 1 件ドレイン時は GROUP_TIME 未満でも即時 FlushCommitGroup（|| drained の固定）
    assert_eq!(
        plan_process_action(ProcessActionInput {
            stop: None,
            in_flight: 0,
            queue_len: 0,
            ready_len: 1,
            group_elapsed: Some(Duration::from_millis(1)),
        }),
        ProcessAction::FlushCommitGroup
    );
    // 2) 未配分 1 件が残っていれば配分が優先され PollWorker になる
    let d = plan_dispatch_count(None, 2, 0, 1);
    assert_eq!(d, 1);
    assert_eq!(
        plan_process_action(ProcessActionInput {
            stop: None,
            in_flight: d,
            queue_len: 0,
            ready_len: 1,
            group_elapsed: Some(Duration::from_millis(1)),
        }),
        ProcessAction::PollWorker
    );
    // 3) Canceled + in_flight == 0 + ready_len > 0 でもライブロックせず ExitLoop(Canceled)
    assert_eq!(
        plan_process_action(ProcessActionInput {
            stop: Some(BatchStop::Canceled),
            in_flight: 0,
            queue_len: 5,
            ready_len: 2,
            group_elapsed: Some(GROUP_TIME),
        }),
        ProcessAction::ExitLoop(BatchStop::Canceled)
    );
}

#[test]
fn conflict_retry_and_undo_retry_preconditions_independent_oracle_and_short_circuit() {
    for attempt in 0..=3u8 {
        let c = CoreError::Conflict("changed".into());
        let expected = if attempt == 0 {
            RowErrorDecision::Retry { next_attempt: 1 }
        } else {
            RowErrorDecision::Finish(RowReason::skipped("Conflict", c.to_string()))
        };
        assert_eq!(decide_prepare_error(&c, attempt), expected);
        assert_eq!(decide_commit_error(&c, attempt), expected);
        assert_eq!(decide_undo_error(&c, attempt), expected);
    }
    assert!(matches!(
        decide_prepare_error(&CoreError::Unwritable("no enc".into()), 0),
        RowErrorDecision::Finish(RowReason { state: "skipped", ref code, .. }) if code == "FormatUnavailable"
    ));
    assert!(matches!(
        decide_prepare_error(&CoreError::Unfit("bad".into()), 0),
        RowErrorDecision::Finish(RowReason { state: "skipped", ref code, .. }) if code == "NotApplicable"
    ));
    assert!(matches!(
        decide_commit_error(&CoreError::Unfit("bad".into()), 0),
        RowErrorDecision::Finish(RowReason {
            state: "failed",
            ..
        })
    ));

    // 明示的期待表（本番の is_terminal_job_state を参照しない独立オラクル）
    let expected_terminal = [
        (JobState::Queued, false),
        (JobState::Running, false),
        (JobState::Paused, false),
        (JobState::Done, true),
        (JobState::Failed, true),
        (JobState::Canceled, true),
    ];
    for (st, is_term) in expected_terminal {
        // source が非終了なら先行 undo 読込クロージャを一切呼ばず即時 Busy
        let loader_called = AtomicUsize::new(0);
        let r_enq = check_undo_enqueue_preconditions(Some(st), || {
            loader_called.fetch_add(1, Ordering::Relaxed);
            Ok(vec![])
        });
        assert_eq!(r_enq.is_ok(), is_term);
        assert_eq!(loader_called.load(Ordering::Relaxed), usize::from(is_term));
        if !is_term {
            assert!(matches!(r_enq, Err(CoreError::Busy(_))));
        }

        // source が終了済みで sibling が st のとき
        let r_sib = check_undo_enqueue_preconditions(Some(JobState::Done), || Ok(vec![st]));
        assert_eq!(r_sib.is_ok(), is_term);

        // Undo retry: source 未終了時は短絡、source 終了済みで sibling が st のときも検証
        let retry_loader = AtomicUsize::new(0);
        let r_ur = check_batch_retry_preconditions(true, Some(st), || {
            retry_loader.fetch_add(1, Ordering::Relaxed);
            Ok(vec![])
        });
        assert_eq!(r_ur.is_ok(), is_term);
        assert_eq!(retry_loader.load(Ordering::Relaxed), usize::from(is_term));
        assert_eq!(
            check_batch_retry_preconditions(true, Some(JobState::Done), || Ok(vec![st])).is_ok(),
            is_term
        );
        assert_eq!(
            check_batch_retry_preconditions(false, None, || Ok(vec![st])).is_ok(),
            is_term
        );
    }
    assert!(matches!(
        check_undo_enqueue_preconditions(None, || panic!("source 不在時は呼ばない")),
        Err(CoreError::Busy(_))
    ));
    assert!(matches!(
        check_batch_retry_preconditions(true, None, || panic!("source 不在時は呼ばない")),
        Err(CoreError::Busy(_))
    ));
}
