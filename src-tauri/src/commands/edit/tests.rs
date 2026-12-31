use super::*;
use crate::error::AppErrorCode;
use kura_core::edit::editor::audio::handles::{AudioNodeView, Handle, HandleMode, Marks};
use kura_core::edit::editor::audio::measure::{LoudnessState, LoudnessValues};
use kura_core::edit::editor::audio::peaks::PeaksInfo;
use kura_core::edit::editor::audio::spec::{SpecPortInfo, SpecRequest, SpecSide};
use kura_core::edit::editor::audio::spec_average::{
    SpecAveragePhase, SpecAverageRequest, SpecAverageState, SpecAverageStatus, SpecAverageValues,
};
use kura_core::edit::editor::audio::spectro::{SpectroChannels, SpectroInfo, SpectroRequest};
use kura_core::edit::editor::audio::timeline::SourcePiece;
use kura_core::edit::editor::{
    AudioSourceInfo, AudioViewInfo, AudioViewport, ChainTarget, ChangedSpans, ChangedTiles,
    DisplayColorSpace, DocDelta, EditorError, FrameInfo, ImageViewInfo, LayerKind, LayerMode,
    LayerSummary, LayerThumbInfo, LayerThumbOutcome, LayerTree, MlRemoveBgTarget, MlSelectOutcome,
    MlStepOutcome, NodeSummary, Opened, PaintTarget, Problem, ProblemCode, Rejected, SaveMode,
    SelectionOp, SelectionOpOutcome, SelectionRefineSummary, SelectionSummary, SourceInfo, Status,
    Step, StepOutcome, ViewInfo, ViewOutcome, Viewport,
};
use kura_core::ml_worker::MlGenerator;
use kura_engine::Issue;
use kura_engine::audio::spec::SpecChannel;
use kura_engine::doc::{FormatChoice, NodeId, PortRef};
use kura_engine::geom::{IPoint, IRect};
use kura_engine::imaging::warp::TransformCanvas;
use kura_engine::ops::image::perspective::PerspectiveMode;
use kura_engine::ops::layer::blend::LayerBlendMode;
use kura_engine::session::{CommitMode, Edit};
use serde_json::json;

/// フロントが送る編集操作の JSON を読める（編集操作は kura-engine の `Edit`。シードは文字列）。未知の種類・項目は拒否する。
#[test]
fn steps_are_read_from_the_front_json() {
    let steps: Vec<EditStepDto> = serde_json::from_value(json!([
        { "type": "commit", "mode": "step",
          "edit": { "type": "addNode", "at": 0, "op": "image.flip", "v": 1,
                    "params": { "axis": "vertical" }, "seed": null, "extraInputs": [] } },
        { "type": "preview", "edit": { "type": "setParam", "node": 1, "key": "axis", "value": "horizontal" } },
        { "type": "commitPreview", "mode": "merge" },
        { "type": "cancelPreview" },
        { "type": "undo" },
        { "type": "redo" },
        { "type": "seal" },
        { "type": "paint", "actions": [{ "type": "fill", "at": { "x": 1, "y": 2 },
            "color": { "rgba": [1, 2, 3, 255] }, "tolerance": 0, "connectivity": "four",
            "contiguous": true, "frame": 0 }] },
        { "type": "handle", "handle": { "type": "trim", "start": 5, "end": 900 }, "node": 3,
          "mode": "step" },
        { "type": "handle", "handle": { "type": "loop", "range": null }, "node": null,
          "mode": "preview" },
        { "type": "handle", "handle": { "type": "fadeOut", "start": 70 }, "mode": "merge" },
    ]))
    .unwrap();
    assert_eq!(steps.len(), 11);
    let steps: Vec<Step> = steps
        .into_iter()
        .map(TryInto::try_into)
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(matches!(
        &steps[0],
        Step::Commit {
            edit: Edit::AddNode { seed: None, .. },
            mode: CommitMode::Step
        }
    ));
    assert!(matches!(
        &steps[2],
        Step::CommitPreview {
            mode: CommitMode::Merge
        }
    ));
    assert!(matches!(
        &steps[7],
        Step::Paint {
            actions,
            target: PaintTarget::BackboneTail,
        } if actions.len() == 1
    ));
    assert_eq!(
        steps[8],
        Step::Handle {
            handle: Handle::Trim { start: 5, end: 900 },
            node: Some(NodeId(3)),
            mode: HandleMode::Commit(CommitMode::Step)
        }
    );
    assert_eq!(
        steps[9],
        Step::Handle {
            handle: Handle::Loop { range: None },
            node: None,
            mode: HandleMode::Preview
        }
    );
    assert_eq!(
        steps[10],
        Step::Handle {
            handle: Handle::FadeOut { start: 70 },
            node: None,
            mode: HandleMode::Commit(CommitMode::Merge)
        }
    );
    for bad in [
        json!({ "type": "jump" }),
        json!({ "type": "commit", "edit": { "type": "removeNode", "node": 1 } }),
        json!({ "type": "commit", "mode": "step", "edit": { "type": "removeNode", "node": 1, "x": 0 } }),
        json!({ "type": "paint", "actions": [], "extra": 0 }),
        json!({ "type": "handle", "handle": { "type": "trim", "start": 0 }, "mode": "step" }),
        json!({ "type": "handle", "handle": { "type": "fadeIn", "end": 1, "x": 0 }, "mode": "step" }),
        json!({ "type": "handle", "handle": { "type": "loop", "range": null }, "mode": "commit" }),
    ] {
        assert!(
            serde_json::from_value::<EditStepDto>(bad.clone()).is_err(),
            "{bad}"
        );
    }
    let vp: EditViewportDto = serde_json::from_value(json!({
        "type": "image", "frame": 0, "rect": { "x": -4, "y": 8, "w": 100, "h": 50 }, "scale": 0.5,
        "interacting": true, "focus": 3
    }))
    .unwrap();
    let Viewport::Image(vp) = Viewport::from(vp) else {
        panic!("画像のビューポートのはず");
    };
    assert_eq!(vp.rect, Some(IRect::new(-4, 8, 100, 50)));
    assert_eq!(vp.focus, Some(NodeId(3)));
    let vp: EditViewportDto = serde_json::from_value(json!({
        "type": "audio", "visible": { "start": 0, "end": 480000 },
        "spans": [{ "start": 65536, "end": 131072 }], "interacting": false, "focus": null, "work": true
    }))
    .unwrap();
    assert_eq!(
        Viewport::from(vp),
        Viewport::Audio(AudioViewport {
            visible: Some((0, 480_000)),
            spans: vec![(65_536, 131_072)],
            interacting: false,
            focus: None,
            work: true,
            spec: Vec::new(),
            spectro: None,
            audition: None,
            dynamics: None,
        })
    );
    // 圧縮量のレベルの要求（M18 段 5）：ノード・幅・作り始め位置。未知の項目は拒否する
    let vp: EditViewportDto = serde_json::from_value(json!({
        "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null, "work": true,
        "dynamics": { "node": 3, "width": 800, "anchor": 4800 }
    }))
    .unwrap();
    let Viewport::Audio(a) = Viewport::from(vp) else {
        panic!("音声の要求ではありません");
    };
    assert_eq!(
        a.dynamics,
        Some(kura_core::edit::editor::audio::dynamics::DynamicsRequest {
            node: NodeId(3),
            width: 800,
            anchor: Some(4_800),
        })
    );
    assert!(
        serde_json::from_value::<EditViewportDto>(json!({
            "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null,
            "work": true, "dynamics": { "node": 3, "width": 800, "anchor": null, "x": 1 }
        }))
        .is_err()
    );
    // 試聴の要求（M17 段 6）：外すノードと区間。未知の項目は拒否する
    let vp: EditViewportDto = serde_json::from_value(json!({
        "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null, "work": false,
        "audition": { "bypass": 4, "spans": [{ "start": 0, "end": 65536 }] }
    }))
    .unwrap();
    let Viewport::Audio(a) = Viewport::from(vp) else {
        panic!("音声の要求ではありません");
    };
    assert_eq!(
        a.audition,
        Some(kura_core::edit::editor::audio::audition::AuditionRequest {
            bypass: NodeId(4),
            spans: vec![(0, 65_536)],
        })
    );
    assert!(
        serde_json::from_value::<EditViewportDto>(json!({
            "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null, "work": false,
            "audition": { "bypass": 4, "spans": [], "solo": 1 }
        }))
        .is_err()
    );
    // スペクトルの要求（M17 段 4）
    let vp: EditViewportDto = serde_json::from_value(json!({
        "type": "audio", "visible": null, "spans": [], "interacting": false, "focus": null, "work": false,
        "spec": [
            { "node": null, "side": "output", "channel": { "type": "sum" }, "spans": [{ "start": 5, "end": 9 }] },
            { "node": 3, "side": "input", "channel": { "type": "index", "index": 1 }, "spans": [] }
        ]
    }))
    .unwrap();
    let Viewport::Audio(a) = Viewport::from(vp) else {
        panic!("音声の要求ではありません");
    };
    assert_eq!(
        a.spec,
        vec![
            SpecRequest {
                node: None,
                side: SpecSide::Output,
                channel: SpecChannel::Sum,
                spans: vec![(5, 9)],
            },
            SpecRequest {
                node: Some(NodeId(3)),
                side: SpecSide::Input,
                channel: SpecChannel::Index(1),
                spans: Vec::new(),
            },
        ]
    );
    for bad in [
        json!({ "node": null, "side": "output", "channel": { "type": "index" }, "spans": [] }),
        json!({ "node": null, "side": "after", "channel": { "type": "sum" }, "spans": [] }),
        json!({ "node": null, "side": "output", "channel": { "type": "sum", "x": 1 }, "spans": [] }),
        json!({ "node": null, "side": "output", "channel": { "type": "sum" }, "spans": [], "x": 1 }),
    ] {
        assert!(
            serde_json::from_value::<EditSpecRequestDto>(bad.clone()).is_err(),
            "{bad}"
        );
    }
    // スペクトログラムの要求（M17 段 8）
    let vp: EditViewportDto = serde_json::from_value(json!({
        "type": "audio", "visible": { "start": 0, "end": 480000 }, "spans": [], "interacting": false,
        "focus": null, "work": true,
        "spectro": { "node": 2, "side": "input", "channels": { "type": "one", "channel": { "type": "mid" } },
                     "width": 1200, "anchor": 96000 }
    }))
    .unwrap();
    let Viewport::Audio(a) = Viewport::from(vp) else {
        panic!("音声の要求ではありません");
    };
    assert_eq!(
        a.spectro,
        Some(SpectroRequest {
            node: Some(NodeId(2)),
            side: SpecSide::Input,
            channels: SpectroChannels::One(SpecChannel::Mid),
            width: 1200,
            anchor: Some(96_000),
        })
    );
    let split: EditSpectroRequestDto = serde_json::from_value(json!({
        "node": null, "side": "output", "channels": { "type": "split" }, "width": 0, "anchor": null
    }))
    .unwrap();
    assert_eq!(split.channels, EditSpectroChannelsDto::Split {});
    for bad in [
        json!({ "node": null, "side": "output", "channels": { "type": "split", "x": 1 }, "width": 1, "anchor": null }),
        json!({ "node": null, "side": "output", "channels": { "type": "one" }, "width": 1, "anchor": null }),
        json!({ "node": null, "side": "output", "channels": { "type": "split" }, "width": -1, "anchor": null }),
        json!({ "node": null, "side": "output", "channels": { "type": "split" }, "width": 1, "anchor": null, "x": 0 }),
    ] {
        assert!(
            serde_json::from_value::<EditSpectroRequestDto>(bad.clone()).is_err(),
            "{bad}"
        );
    }
    let avg: EditSpecAverageRequestDto = serde_json::from_value(json!({
        "node": null, "side": "output", "channel": { "type": "mid" }, "start": 10, "end": 20
    }))
    .unwrap();
    assert_eq!(
        SpecAverageRequest::from(avg),
        SpecAverageRequest {
            node: None,
            side: SpecSide::Output,
            channel: SpecChannel::Mid,
            start: 10,
            end: 20,
        }
    );
    assert_eq!(
        serde_json::to_value(EditSpecAverageDto::from(SpecAverageState::Ready(
            SpecAverageValues {
                frames: 3,
                mean: vec![-6.5],
                max: vec![-1.0],
            }
        )))
        .unwrap(),
        json!({ "type": "ready", "frames": 3, "mean": [-6.5], "max": [-1.0] })
    );
    assert_eq!(
        serde_json::to_value(EditSpecAverageDto::from(SpecAverageState::Measuring {
            progress: 0.5
        }))
        .unwrap(),
        json!({ "type": "measuring", "progress": 0.5 })
    );
    for bad in [
        json!({ "frame": 0, "rect": null, "scale": 1.0, "interacting": false, "focus": null }),
        json!({ "type": "image", "frame": 0, "rect": null, "scale": 1.0, "interacting": false,
                "focus": null, "extra": 1 }),
        json!({ "type": "audio", "visible": null, "spans": [{ "start": 0, "end": 1, "x": 0 }],
                "interacting": false, "focus": null, "work": false }),
        json!({ "type": "video" }),
    ] {
        assert!(
            serde_json::from_value::<EditViewportDto>(bad.clone()).is_err(),
            "{bad}"
        );
    }
    let mode: EditSaveModeDto =
        serde_json::from_value(json!({ "type": "saveAs", "title": "コピー", "stem": "copy" }))
            .unwrap();
    assert_eq!(
        SaveMode::from(mode),
        SaveMode::SaveAs {
            title: "コピー".into(),
            stem: "copy".into()
        }
    );
}

/// 結果の JSON の形（camelCase・`type` で分ける）。
#[test]
fn results_serialize_for_the_front() {
    let out = StepOutcome {
        status: Status {
            rev: 3,
            head: 3,
            provisional: false,
            can_undo: true,
            can_redo: false,
            dirty: true,
            saving: None,
            needs_reopen: false,
        },
        created: vec![NodeId(2)],
        rejected: Some(Rejected {
            index: 1,
            problem: Problem {
                code: ProblemCode::Invalid,
                message: "x".into(),
                issues: vec![Issue::error(kura_engine::IssueCode::OutOfRange, "y").param("axis")],
            },
        }),
        doc: DocDelta {
            base: Some(2),
            order: vec![NodeId(2)],
            nodes: Vec::new(),
            outputs: None,
        },
        view: ViewOutcome::Shown(ViewInfo::Image(Box::new(ImageViewInfo {
            rev: 3,
            level: 1,
            fallback: None,
            full: (600, 400),
            canvas: (300, 200),
            frames: vec![FrameInfo {
                index: 0,
                rect: IRect::new(0, 0, 300, 200),
                duration_ms: None,
            }],
            format: Some("rgba8".into()),
            color_space: DisplayColorSpace::Srgb,
            unmanaged_color_profile: None,
            nodes: Vec::new(),
            layers: None,
            space_reset: false,
            tile: 256,
            changed: ChangedTiles::Tiles(vec![(0, vec![[1, 0]])]),
            meta_changed: false,
            warnings: Vec::new(),
            drawn_nodes: 2,
            ms: 1.5,
        }))),
        notices: Vec::new(),
        selection: None,
    };
    // 開いた結果は元のファイルの形式を持つ（`originalFormat`。画素の形式 `source.format` とは別）
    let opened = serde_json::to_value(EditOpenedDto::from(Opened {
        session: "aa01".into(),
        item_id: 7,
        base_version: 1,
        source: SourceInfo {
            kind: "image",
            width: 600,
            height: 400,
            frames: None,
            format: Some("rgba8".into()),
            audio: None,
        },
        original_format: "heic".into(),
        pixel_art: false,
        draft: kura_core::edit::editor::DraftInfo {
            exists: false,
            fresh: true,
            updated_at: None,
            opened: false,
        },
        outcome: out.clone(),
        recipe: None,
        layers_unfolded: false,
        layer_import_warnings: Vec::new(),
    }))
    .unwrap();
    assert_eq!(opened["originalFormat"], json!("heic"));
    assert_eq!(opened["source"]["format"], json!("rgba8"));
    let json = serde_json::to_value(EditStepResultDto::from(out)).unwrap();
    assert_eq!(json["status"]["canUndo"], json!(true));
    assert_eq!(json["status"]["needsReopen"], json!(false));
    assert_eq!(json["created"], json!([2]));
    assert_eq!(json["rejected"]["problem"]["code"], json!("Invalid"));
    assert_eq!(
        json["rejected"]["problem"]["issues"][0]["param"],
        json!("axis")
    );
    assert_eq!(json["view"]["type"], json!("shown"));
    assert_eq!(json["view"]["view"]["type"], json!("image"));
    assert_eq!(json["view"]["view"]["fullWidth"], json!(600));
    assert_eq!(
        json["view"]["view"]["changed"],
        json!({ "type": "tiles", "frames": [{ "frame": 0, "tiles": [[1, 0]] }] })
    );
    assert_eq!(
        serde_json::to_value(EditViewOutcomeDto::from(ViewOutcome::Superseded)).unwrap(),
        json!({ "type": "superseded" })
    );
    // 音声の表示
    let audio = EditViewOutcomeDto::from(ViewOutcome::Shown(ViewInfo::Audio(Box::new(
        AudioViewInfo {
            rev: 4,
            rate: 48_000,
            channels: 2,
            frames: 96_000,
            loop_range: Some((10, 90_000)),
            markers: vec![(5, "a".into())],
            samples_id: "0123456789abcdef".into(),
            changed: ChangedSpans::Spans(vec![(0, 65_536)]),
            meta_changed: false,
            valid: vec![(0, 96_000)],
            peaks: PeaksInfo {
                rev: Some(3),
                rate: 48_000,
                channels: 2,
                frames: 96_000,
                bins: vec![256, 1_024],
                tile_bins: 1_024,
                changed: ChangedSpans::All,
                pending: true,
            },
            source_map: Some(vec![SourcePiece {
                out_start: 0,
                out_end: 96_000,
                in_start: 100,
                in_rate: 48_000,
                out_rate: 48_000,
            }]),
            nodes: vec![AudioNodeView {
                id: NodeId(2),
                op: "audio.fade".into(),
                enabled: true,
                in_rate: 48_000,
                in_frames: 96_000,
                in_channels: 2,
                marks: Some(Marks::Fade {
                    in_start: Some(-5),
                    in_end: Some(10),
                    out_start: None,
                    out_end: None,
                }),
            }],
            loudness: LoudnessState::Ready {
                samples_id: "0123456789abcdef".into(),
                values: LoudnessValues {
                    loudness: Some(-14.25),
                    loudness_reason: None,
                    loudness_range: None,
                    true_peak: Some(-1.0),
                    sample_peak: Some(-1.5),
                },
            },
            work: true,
            work_stalled: true,
            warnings: Vec::new(),
            drawn_nodes: 1,
            ms: 2.0,
            solving: Some(0.25),
            spec: vec![SpecPortInfo {
                node: None,
                side: SpecSide::Output,
                channel: SpecChannel::Side,
                key: "00112233445566778899aabbccddeeff".into(),
                rate: 48_000,
                frames: 96_000,
                n: 4096,
                hop: 1024,
                bands: 491,
                map: Vec::new(),
                max_chunks: 135,
                ready: vec![(0, 2)],
                pending: false,
            }],
            spectro: Some(SpectroInfo {
                node: Some(NodeId(2)),
                side: SpecSide::Input,
                port_channels: 2,
                channels: vec![SpecChannel::Index(0), SpecChannel::Index(1)],
                key: "00112233445566778899aabbccddeeff".into(),
                rate: 48_000,
                frames: 96_000,
                n: 4096,
                hop: 1024,
                bands: 491,
                map: Vec::new(),
                level: 2,
                per_column: 16,
                ready: vec![(0, 1)],
                pending: true,
                wanted: 2,
                built: 1,
            }),
            dynamics: Some(kura_core::edit::editor::audio::dynamics::DynamicsInfo {
                node: NodeId(3),
                key: "00112233445566778899aabbccddeeff".into(),
                rate: 48_000,
                frames: 96_000,
                in_channels: 2,
                out_channels: 2,
                layout: vec![
                    kura_engine::op::SeriesSlot {
                        band: None,
                        signal: kura_engine::op::SeriesSignal::Mid,
                        active: true,
                    },
                    kura_engine::op::SeriesSlot {
                        band: Some(4),
                        signal: kura_engine::op::SeriesSignal::Channel(1),
                        active: false,
                    },
                ],
                map: Vec::new(),
                bin: 1_024,
                ready: vec![(0, 1)],
                fine: Vec::new(),
                pending: true,
                extent: Some((-650, 120)),
                complete: false,
            }),
            spec_average: vec![SpecAverageStatus {
                request: SpecAverageRequest {
                    node: None,
                    side: SpecSide::Output,
                    channel: SpecChannel::Index(0),
                    start: 0,
                    end: 100,
                },
                key: "00112233445566778899aabbccddeeff".into(),
                phase: SpecAveragePhase::Measuring { progress: 0.25 },
            }],
            audition_id: "fedcba9876543210".into(),
            audition: Some(kura_core::edit::editor::audio::audition::AuditionInfo {
                node: NodeId(3),
                phase: kura_core::edit::editor::audio::audition::AuditionPhase::Solving(0.5),
                valid: vec![(0, 65_536)],
                loudness: LoudnessState::Idle,
            }),
            input_loudness: LoudnessState::Idle,
        },
    ))));
    let json = serde_json::to_value(audio).unwrap();
    assert_eq!(json["view"]["type"], json!("audio"));
    assert_eq!(json["view"]["loop"], json!({ "start": 10, "end": 90000 }));
    assert_eq!(json["view"]["solving"], json!(0.25));
    assert_eq!(
        json["view"]["spec"],
        json!([{ "node": null, "side": "output", "channel": { "type": "side" },
                 "key": "00112233445566778899aabbccddeeff", "rate": 48000, "frames": 96000, "n": 4096,
                 "hop": 1024, "bands": 491, "map": [], "maxChunks": 135, "ready": [{ "start": 0, "end": 2 }],
                 "pending": false }])
    );
    assert_eq!(
        json["view"]["spectro"],
        json!({ "node": 2, "side": "input", "portChannels": 2,
                "channels": [{ "type": "index", "index": 0 }, { "type": "index", "index": 1 }],
                "key": "00112233445566778899aabbccddeeff", "rate": 48000, "frames": 96000, "n": 4096,
                "hop": 1024, "bands": 491, "map": [], "level": 2, "perColumn": 16,
                "ready": [{ "start": 0, "end": 1 }], "pending": true, "wanted": 2, "built": 1 })
    );
    assert_eq!(
        json["view"]["dynamics"],
        json!({ "node": 3, "key": "00112233445566778899aabbccddeeff", "rate": 48000, "frames": 96000,
                "inChannels": 2, "outChannels": 2,
                "layout": [
                    { "band": null, "signal": { "type": "mid" }, "active": true },
                    { "band": 4, "signal": { "type": "channel", "index": 1 }, "active": false }
                ],
                "map": [], "bin": 1024, "ready": [{ "start": 0, "end": 1 }], "fine": [], "pending": true,
                "extent": { "low": -650, "high": 120 }, "complete": false })
    );
    assert_eq!(
        json["view"]["specAverage"],
        json!([{ "request": { "node": null, "side": "output", "channel": { "type": "index", "index": 0 },
                              "start": 0, "end": 100 },
                 "key": "00112233445566778899aabbccddeeff",
                 "phase": { "type": "measuring", "progress": 0.25 } }])
    );
    assert_eq!(json["view"]["samplesId"], json!("0123456789abcdef"));
    assert_eq!(json["view"]["auditionId"], json!("fedcba9876543210"));
    assert_eq!(
        json["view"]["audition"],
        json!({ "node": 3, "phase": { "type": "solving", "progress": 0.5 },
                "valid": [{ "start": 0, "end": 65536 }], "loudness": { "type": "idle" } })
    );
    assert_eq!(json["view"]["workStalled"], json!(true));
    assert_eq!(
        json["view"]["changed"],
        json!({ "type": "spans", "spans": [{ "start": 0, "end": 65536 }] })
    );
    assert_eq!(json["view"]["markers"], json!([{ "pos": 5, "name": "a" }]));
    assert_eq!(json["view"]["valid"], json!([{ "start": 0, "end": 96000 }]));
    assert_eq!(json["view"]["work"], json!(true));
    assert_eq!(json["view"]["peaks"]["tileBins"], json!(1024));
    assert_eq!(json["view"]["peaks"]["changed"], json!({ "type": "all" }));
    assert_eq!(
        json["view"]["sourceMap"],
        json!([{ "outStart": 0, "outEnd": 96000, "inStart": 100, "inRate": 48000, "outRate": 48000 }])
    );
    assert_eq!(
        json["view"]["nodes"][0]["marks"],
        json!({ "type": "fade", "inStart": -5, "inEnd": 10, "outStart": null, "outEnd": null })
    );
    assert_eq!(json["view"]["nodes"][0]["inFrames"], json!(96000));
    assert_eq!(json["view"]["nodes"][0]["inChannels"], json!(2));
    // イコライザの範囲と既定（EQ_LIMITS）
    assert_eq!(
        serde_json::to_value(eq_limits()).unwrap(),
        json!({ "maxBands": 24, "maxSections": 48, "freqMin": 10.0, "freqMax": 30000.0,
                "nyquistGuard": 0.49, "gainMax": 30.0, "qMin": 0.1, "qMax": 40.0, "shelfQMax": 4.0,
                "defaultQ": std::f64::consts::FRAC_1_SQRT_2, "slopes": [6, 12, 18, 24, 36, 48, 72, 96],
                "defaultSlope": 12,
                "dynamic": { "thresholdMin": -60.0, "thresholdMax": 0.0, "rangeMax": 30.0,
                    "attackMin": 0.1, "attackMax": 250.0, "releaseMin": 10.0, "releaseMax": 2500.0,
                    "ratioMin": 1.0, "ratioMax": 100.0, "defaultThreshold": -24.0, "defaultRange": -6.0,
                    "defaultAttack": 10.0, "defaultRelease": 150.0, "defaultRatio": 4.0 } })
    );
    assert_eq!(
        json["view"]["loudness"],
        json!({ "type": "ready", "samplesId": "0123456789abcdef", "loudness": {
            "loudness": -14.25, "loudnessReason": null, "loudnessRange": null,
            "truePeak": -1.0, "samplePeak": -1.5 } })
    );
    assert_eq!(
        serde_json::to_value(EditLoudnessStateDto::from(LoudnessState::Measuring {
            samples_id: "ab".into(),
            progress: 0.5
        }))
        .unwrap(),
        json!({ "type": "measuring", "samplesId": "ab", "progress": 0.5 })
    );
    let source = EditSourceDto::from(SourceInfo {
        kind: "audio",
        width: 0,
        height: 0,
        frames: None,
        format: None,
        audio: Some(AudioSourceInfo {
            rate: 44_100,
            channels: 1,
            frames: 10,
            bits: Some(16),
            float: false,
            loop_range: None,
            decoder: "wav-rs-dec/1".into(),
            lazy: true,
        }),
    });
    let json = serde_json::to_value(source).unwrap();
    assert_eq!(json["audio"]["loop"], json!(null));
    assert_eq!(json["audio"]["lazy"], json!(true));
}

/// 書ける形式の一覧の JSON の形（camelCase。保存できるものは形式の表の値。今の出力の形式と、書けない理由のツール）。
#[test]
fn formats_serialize_for_the_front() {
    use kura_core::edit::editor::formats::formats_for;
    use kura_engine::codec::CodecSet;
    let shape = kura_engine::Shape::Audio {
        rate: 44_100,
        channels: 2,
        frames: kura_engine::Dim::Exact(1_000),
    };
    let dto: EditFormatsDto =
        formats_for(&CodecSet::pinned(), &FormatChoice::Keep, "mp3", &shape).into();
    let json = serde_json::to_value(&dto).unwrap();
    assert_eq!(json["fallback"], json!("ogg"));
    assert_eq!(json["current"], json!("mp3"));
    let rows = json["formats"].as_array().unwrap();
    let row = |id: &str| rows.iter().find(|r| r["format"] == id).unwrap().clone();
    assert_eq!(
        row("mp3"),
        json!({
            "format": "mp3",
            "ext": "mp3",
            "available": false,
            "missingTool": "ffmpeg",
            "lossless": false,
            "loopPoints": false,
            "markers": false,
            "highBitDepth": false,
        })
    );
    assert_eq!(
        row("flac"),
        json!({
            "format": "flac",
            "ext": "flac",
            "available": true,
            "missingTool": null,
            "lossless": true,
            "loopPoints": true,
            "markers": false,
            "highBitDepth": true,
        })
    );
}

/// エディタのエラーは画面で分ける code にする。
#[test]
fn editor_errors_map_to_codes() {
    for (err, code) in [
        (EditorError::NoSession, AppErrorCode::NotFound),
        (EditorError::TooLarge("x".into()), AppErrorCode::TooLarge),
        (EditorError::Busy("x".into()), AppErrorCode::Busy),
        (
            EditorError::SavePending { job: 9 },
            AppErrorCode::SavePending,
        ),
        (
            EditorError::ToolMissing("ffmpeg".into()),
            AppErrorCode::ToolMissing,
        ),
        (
            EditorError::Invalid {
                message: "x".into(),
                issues: Vec::new(),
            },
            AppErrorCode::Invalid,
        ),
        (EditorError::Mismatch("x".into()), AppErrorCode::Conflict),
        (
            EditorError::FormatUnavailable {
                format: "mp3".into(),
                fallback: Some("ogg".into()),
            },
            AppErrorCode::FormatUnavailable,
        ),
        (
            EditorError::Core(kura_core::CoreError::NotFound("x".into())),
            AppErrorCode::NotFound,
        ),
    ] {
        assert_eq!(AppError::from(err).code, code);
    }
}

/// 操作のカタログ：今のバージョンの操作が入り、引数の記述に表示の条件がある。
#[test]
fn the_catalog_lists_current_ops_with_visibility() {
    let ops = edit_ops();
    let json = serde_json::to_value(&ops).unwrap();
    let convert = json
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == "image.convert")
        .unwrap();
    assert_eq!(
        convert["schema"]["params"][1]["visible"],
        json!({ "key": "format", "values": ["indexed8"] })
    );
    assert!(ops.iter().any(|o| o.id == "paint.actions"));
}

/// M21 段 4：選択操作 DTO・適用 `EditStepDto`・`EditNodeDto.inputs`・`EditSelectionDto` の JSON 形。
#[test]
fn selection_dtos_and_new_steps_deserialize_and_serialize() {
    let ops: Vec<EditSelectionOpDto> = serde_json::from_value(json!([
        {
            "type": "shape",
            "kind": "rect",
            "rect": { "x": 256, "y": 512, "w": 2560, "h": 1280 },
            "combine": "add"
        },
        {
            "type": "shape",
            "kind": "path",
            "path": [[[0, 0], [2560, 0], [1280, 2560]]],
            "fillRule": "evenodd",
            "antialias": false
        },
        {
            "type": "wand",
            "at": { "x": 10, "y": 20 },
            "tolerance": 32,
            "connectivity": "eight",
            "contiguous": false
        },
        {
            "type": "colorRange",
            "color": [10, 20, 30],
            "tolerance": 24,
            "softness": 12
        },
        { "type": "refine", "morph": -3, "feather": 2.5, "invert": true, "preview": true },
        { "type": "commitPreview" },
        { "type": "cancelPreview" },
        { "type": "selectAll" },
        { "type": "invert" },
        { "type": "clear" },
        { "type": "undo" },
        { "type": "redo" },
        { "type": "loadFromNode", "node": 5, "combine": "intersect" },
        { "type": "view" }
    ]))
    .unwrap();
    assert_eq!(ops.len(), 14);
    assert!(matches!(
        SelectionOp::from(ops[4].clone()),
        SelectionOp::Refine {
            morph: -3,
            invert: true,
            preview: true,
            ..
        }
    ));

    let steps: Vec<EditStepDto> = serde_json::from_value(json!([
        { "type": "applySelectionAdjust", "op": "adjust.exposure", "v": 1, "params": { "ev": 0.5 }, "at": 0 },
        { "type": "applySelectionFill", "color": [255, 0, 0, 255], "opacity": 0.8, "blend": "replace" },
        { "type": "applySelectionErase", "opacity": 1.0 },
        { "type": "applySelectionCrop" },
        { "type": "paintNodeMask", "node": 4, "actions": [] },
        { "type": "removeNodeMask", "node": 4 },
        { "type": "unifiedUndo" },
        { "type": "unifiedRedo" }
    ]))
    .unwrap();
    assert_eq!(steps.len(), 8);
    assert!(matches!(
        Step::try_from(steps[0].clone()).unwrap(),
        Step::ApplySelectionAdjust { at: Some(0), .. }
    ));
    assert!(matches!(
        Step::try_from(steps[6].clone()).unwrap(),
        Step::UnifiedUndo
    ));

    let node_json = serde_json::to_value(EditNodeDto::from(NodeSummary {
        id: NodeId(3),
        op: "layer.blend".into(),
        v: 2,
        enabled: true,
        inputs: vec![
            PortRef::Input {
                id: kura_engine::doc::InputId(0),
            },
            PortRef::Node { id: NodeId(2) },
            PortRef::Node { id: NodeId(1) },
        ],
        params: json!({}),
        log: None,
        meta: None,
    }))
    .unwrap();
    assert_eq!(
        node_json["inputs"],
        json!([
            { "from": "input", "id": 0 },
            { "from": "node", "id": 2 },
            { "from": "node", "id": 1 }
        ])
    );

    let sel_json = serde_json::to_value(EditSelectionResultDto::from(SelectionOpOutcome::Shown(
        Box::new(SelectionSummary {
            active: true,
            provisional: false,
            generation: 7,
            level: 2,
            full: (6000, 4000),
            canvas: (1500, 1000),
            tile: 256,
            bounds: Some(IRect::new(10, 20, 300, 400)),
            tiles: vec![[0, 0], [1, 0]],
            empty: false,
            refine: SelectionRefineSummary {
                morph: 2,
                feather: 4.5,
                invert: false,
            },
            can_undo: true,
            can_redo: false,
            unified_can_undo: true,
            unified_can_redo: false,
        }),
    )))
    .unwrap();
    assert_eq!(sel_json["type"], json!("shown"));
    assert_eq!(sel_json["selection"]["gen"], json!(7));
    assert_eq!(sel_json["selection"]["fullWidth"], json!(6000));
    assert_eq!(sel_json["selection"]["unifiedCanUndo"], json!(true));
}

/// M22 段 2 のレイヤー `EditStepDto`・`EditLayerTreeDto`・`EditLayerThumbResultDto` の JSON 変換。
#[test]
fn layer_steps_and_dtos_round_trip() {
    let steps: Vec<EditStepDto> = serde_json::from_value(json!([
        { "type": "addPixelLayer", "name": "線画" },
        { "type": "addImageLayer", "itemId": 42, "target": { "type": "group", "node": 3 }, "at": 0, "offset": { "x": 10, "y": -5 } },
        { "type": "addAdjustmentLayer", "op": "adjust.exposure", "v": 1, "params": { "ev": 0.5 }, "attachSelection": true },
        { "type": "addGroupLayer", "passThrough": false, "name": "背景群" },
        { "type": "moveLayer", "layer": 4, "target": { "type": "clip", "node": 2 }, "at": 0 },
        { "type": "groupLayers", "layers": [2, 3], "passThrough": true },
        { "type": "ungroupLayer", "layer": 5 },
        { "type": "setLayerClipped", "layer": 4, "clipped": true },
        { "type": "setLayerMeta", "layer": 2, "name": "空", "locked": true },
        { "type": "setLayerMeta", "layer": 2, "clearName": true },
        { "type": "setLayerVisible", "layer": 2, "visible": false },
        { "type": "setLayerBlend", "layer": 2, "mode": "softLight", "opacity": 0.75, "commitMode": "preview" },
        { "type": "setLayerBlend", "layer": 5, "mode": "passThrough" },
        { "type": "addLayerMask", "layer": 2, "init": "revealAll" },
        { "type": "removeLayerMask", "layer": 2 },
        { "type": "setLayerTransform", "layer": 2, "offset": { "x": 12, "y": 34 }, "resize": { "width": 200, "height": 100, "interpolation": "nearest" }, "commitMode": "merge" },
        { "type": "paint", "actions": [], "targetLayer": 2 },
        { "type": "mergeDown", "layer": 3 },
        { "type": "mergeLayers", "layers": [2, 3] },
        { "type": "flattenLayers" },
        { "type": "removeLayer", "layer": 2 },
        { "type": "duplicateLayer", "layer": 2 }
    ]))
    .unwrap();
    let converted: Vec<Step> = steps
        .into_iter()
        .map(TryInto::try_into)
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(converted.len(), 22);
    assert!(matches!(
        &converted[8],
        Step::SetLayerMeta {
            layer: NodeId(2),
            name: Some(Some(n)),
            locked: Some(true),
        } if n == "空"
    ));
    assert!(matches!(
        &converted[9],
        Step::SetLayerMeta {
            layer: NodeId(2),
            name: Some(None),
            locked: None,
        }
    ));
    assert!(matches!(
        &converted[11],
        Step::SetLayerBlend {
            layer: NodeId(2),
            mode: Some(LayerMode::Blend(LayerBlendMode::SoftLight)),
            opacity: Some(op),
            commit_mode: HandleMode::Preview,
        } if (*op - 0.75).abs() < 1e-12
    ));
    assert!(matches!(
        &converted[12],
        Step::SetLayerBlend {
            layer: NodeId(5),
            mode: Some(LayerMode::PassThrough),
            opacity: None,
            commit_mode: HandleMode::Commit(CommitMode::Step),
        }
    ));
    assert!(matches!(
        &converted[16],
        Step::Paint {
            target: PaintTarget::Layer(NodeId(2)),
            ..
        }
    ));

    let thumb_json = serde_json::to_value(EditLayerThumbResultDto::from(LayerThumbOutcome::Shown(
        Box::new(LayerThumbInfo {
            key: "0123456789abcdef".into(),
            rev: 4,
            node: NodeId(9),
            level: 3,
            full: (6000, 4000),
            canvas: (750, 500),
            tile: 256,
            tiles: vec![[0, 0]],
            empty: false,
            color_space: DisplayColorSpace::DisplayP3,
            ms: 1.2,
        }),
    )))
    .unwrap();
    assert_eq!(thumb_json["type"], json!("shown"));
    assert_eq!(thumb_json["thumb"]["key"], json!("0123456789abcdef"));
    assert_eq!(thumb_json["thumb"]["colorSpace"], json!("display-p3"));

    let psd_json = serde_json::to_value(EditPsdExportedDto::from(editor::PsdExportResult {
        path: std::path::PathBuf::from("/tmp/out.psd"),
        size_bytes: 12345,
        width: 1920,
        height: 1080,
        depth: 16,
        layer_count: 8,
    }))
    .unwrap();
    assert_eq!(psd_json["path"], json!("/tmp/out.psd"));
    assert_eq!(psd_json["sizeBytes"], json!(12345));
    assert_eq!(psd_json["depth"], json!(16));
    assert_eq!(psd_json["layerCount"], json!(8));
}

/// M23 段 4：`EditPaintTargetDto`・`EditStepDto::{Paint, PaintStream}`・同時指定拒否・`EditLayerTreeDto` 新規項目の変換。
#[test]
fn m23_stage4_paint_target_stream_and_layer_tree_dtos() {
    let ok_steps: Vec<EditStepDto> = serde_json::from_value(json!([
        { "type": "paint", "actions": [] },
        { "type": "paint", "actions": [], "targetLayer": 7 },
        { "type": "paint", "actions": [], "target": { "type": "backboneTail" } },
        { "type": "paint", "actions": [], "target": { "type": "background" } },
        { "type": "paint", "actions": [], "target": { "type": "layer", "node": 9 } },
        { "type": "paintStream", "actions": [] },
        { "type": "paintStream", "actions": [], "target": { "type": "background" } },
        { "type": "paintStream", "actions": [], "target": { "type": "layer", "node": 11 } },
    ]))
    .unwrap();
    let converted: Vec<Step> = ok_steps
        .into_iter()
        .map(TryInto::try_into)
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(matches!(
        converted[0],
        Step::Paint {
            target: PaintTarget::BackboneTail,
            ..
        }
    ));
    assert!(matches!(
        converted[1],
        Step::Paint {
            target: PaintTarget::Layer(NodeId(7)),
            ..
        }
    ));
    assert!(matches!(
        converted[2],
        Step::Paint {
            target: PaintTarget::BackboneTail,
            ..
        }
    ));
    assert!(matches!(
        converted[3],
        Step::Paint {
            target: PaintTarget::Background,
            ..
        }
    ));
    assert!(matches!(
        converted[4],
        Step::Paint {
            target: PaintTarget::Layer(NodeId(9)),
            ..
        }
    ));
    assert!(matches!(
        converted[5],
        Step::PaintStream {
            target: PaintTarget::BackboneTail,
            ..
        }
    ));
    assert!(matches!(
        converted[6],
        Step::PaintStream {
            target: PaintTarget::Background,
            ..
        }
    ));
    assert!(matches!(
        converted[7],
        Step::PaintStream {
            target: PaintTarget::Layer(NodeId(11)),
            ..
        }
    ));

    // target と targetLayer の同時指定は Invalid で拒否
    let conflict: EditStepDto = serde_json::from_value(json!({
        "type": "paint",
        "actions": [],
        "targetLayer": 2,
        "target": { "type": "background" }
    }))
    .unwrap();
    let err = Step::try_from(conflict).unwrap_err();
    assert_eq!(err.code, AppErrorCode::Invalid);

    // 単位変種への未知項目も deny_unknown_fields で拒否
    assert!(
        serde_json::from_value::<EditPaintTargetDto>(json!({
            "type": "background",
            "extra": 1
        }))
        .is_err()
    );

    let tree_json = serde_json::to_value(EditLayerTreeDto::from(LayerTree {
        root_input: PortRef::Input {
            id: kura_engine::doc::InputId(0),
        },
        root_paint_node: Some(NodeId(4)),
        root_transform_node: None,
        root_warp_node: None,
        root_liquify_node: None,
        root_has_alpha: false,
        root_format: Some("rgb8".into()),
        canvas: (1920, 1080),
        layers: Vec::new(),
    }))
    .unwrap();
    assert_eq!(tree_json["rootInput"], json!({ "from": "input", "id": 0 }));
    assert_eq!(tree_json["rootPaintNode"], json!(4));
    assert_eq!(tree_json["rootTransformNode"], json!(null));
    assert_eq!(tree_json["rootWarpNode"], json!(null));
    assert_eq!(tree_json["rootLiquifyNode"], json!(null));
    assert_eq!(tree_json["rootHasAlpha"], json!(false));
    assert_eq!(tree_json["rootFormat"], json!("rgb8"));
}

/// M24 段 4：変形 7 `EditStepDto`・選択変形 2 `EditSelectionOpDto`・`EditLayerTreeDto`/`EditSaveStartedDto` 変換。
#[test]
fn m24_stage4_transform_dtos_deserialize_and_convert() {
    let steps: Vec<EditStepDto> = serde_json::from_value(json!([
        {
            "type": "setLayerFreeTransform",
            "target": { "type": "layer", "node": 5 },
            "corners": [[0.0, 0.0], [1.0, 0.1], [0.9, 1.0], [0.0, 0.9]],
            "canvas": "expand",
            "outside": "transparent",
            "filter": "lanczos3",
            "commitMode": "preview"
        },
        {
            "type": "setLayerWarp",
            "target": { "type": "background" },
            "cols": 1,
            "rows": 1,
            "points": [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            "canvas": "keep",
            "outside": "clamp",
            "filter": "bilinear",
            "commitMode": "step"
        },
        {
            "type": "applyPerspective",
            "mode": "sliders",
            "vertical": 15.0,
            "horizontal": -5.0,
            "aspect": 0.0,
            "canvas": "crop",
            "filter": "lanczos3",
            "commitMode": "step"
        },
        {
            "type": "liquifyStream",
            "target": { "type": "backboneTail" },
            "strokes": [],
            "filter": "bilinear",
            "edge": "clamp",
            "stream": true
        },
        {
            "type": "transformNodeMask",
            "node": 9,
            "corners": [[0.1, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            "commitMode": "step"
        },
        {
            "type": "warpNodeMask",
            "node": 9,
            "cols": 1,
            "rows": 1,
            "points": [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            "commitMode": "preview"
        },
        {
            "type": "transformSelectedPixels",
            "target": { "type": "layer", "node": 7 },
            "corners": [[0.05, 0.05], [0.95, 0.05], [0.95, 0.95], [0.05, 0.95]],
            "filter": "lanczos3",
            "commitMode": "step"
        }
    ]))
    .unwrap();
    let converted: Vec<Step> = steps
        .into_iter()
        .map(|s| Step::try_from(s).unwrap())
        .collect();
    assert!(matches!(
        converted[0],
        Step::SetLayerFreeTransform {
            target: PaintTarget::Layer(NodeId(5)),
            canvas: TransformCanvas::Expand,
            ..
        }
    ));
    assert!(matches!(
        converted[1],
        Step::SetLayerWarp {
            target: PaintTarget::Background,
            cols: 1,
            rows: 1,
            ..
        }
    ));
    assert!(matches!(
        converted[2],
        Step::ApplyPerspective {
            mode: PerspectiveMode::Sliders,
            ..
        }
    ));
    assert!(matches!(
        converted[3],
        Step::LiquifyStream {
            target: PaintTarget::BackboneTail,
            stream: true,
            ..
        }
    ));
    assert!(matches!(
        converted[4],
        Step::TransformNodeMask {
            node: NodeId(9),
            ..
        }
    ));
    assert!(matches!(
        converted[5],
        Step::WarpNodeMask {
            node: NodeId(9),
            ..
        }
    ));
    assert!(matches!(
        converted[6],
        Step::TransformSelectedPixels {
            target: PaintTarget::Layer(NodeId(7)),
            ..
        }
    ));

    let sel_ops: Vec<EditSelectionOpDto> = serde_json::from_value(json!([
        {
            "type": "transform",
            "corners": [[0.0, 0.0], [1.0, 0.0], [0.9, 1.0], [0.1, 1.0]],
            "filter": "bilinear",
            "preview": true
        },
        {
            "type": "warp",
            "cols": 1,
            "rows": 1,
            "points": [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            "preview": false
        }
    ]))
    .unwrap();
    let sel_converted: Vec<SelectionOp> = sel_ops.into_iter().map(Into::into).collect();
    assert!(matches!(
        sel_converted[0],
        SelectionOp::Transform { preview: true, .. }
    ));
    assert!(matches!(
        sel_converted[1],
        SelectionOp::Warp { preview: false, .. }
    ));
}

#[test]
fn m25_stage4_text_shape_effects_step_and_summary_dtos_roundtrip() {
    let steps: Vec<EditStepDto> = serde_json::from_value(json!([
        {
            "type": "addTextLayer",
            "fontItemId": 42,
            "fallbackFontItemIds": [43, 44],
            "params": { "text": "Kura 文字", "fontSize": 36.0 },
            "anchor": { "x": 120, "y": 80 },
            "target": { "type": "root" },
            "name": "見出し"
        },
        {
            "type": "updateTextLayer",
            "layer": 10,
            "params": { "text": "更新後", "fontSize": 48.0 },
            "fontItemIds": [42],
            "commitMode": "merge"
        },
        {
            "type": "addShapeLayer",
            "params": { "shape": { "kind": "rect", "width": 120.0, "height": 80.0 } },
            "anchor": { "x": 10, "y": 20 }
        },
        {
            "type": "updateShapeLayer",
            "layer": 12,
            "params": { "shape": { "kind": "ellipse", "width": 100.0, "height": 60.0 } },
            "commitMode": "preview"
        },
        {
            "type": "convertShapeToPath",
            "layer": 12
        },
        {
            "type": "setLayerEffects",
            "layer": 10,
            "params": {
                "dropShadow": {
                    "enabled": true,
                    "color": [0, 0, 0, 255],
                    "opacity": 60,
                    "offsetX": 4,
                    "offsetY": 6,
                    "blur": 8,
                    "spread": 0
                }
            },
            "commitMode": "step"
        },
        {
            "type": "removeLayerEffects",
            "layer": 10
        },
        {
            "type": "wrapMaskedLayerForEffects",
            "layer": 10
        }
    ]))
    .unwrap();
    let converted: Vec<Step> = steps
        .into_iter()
        .map(|s| Step::try_from(s).unwrap())
        .collect();
    assert!(matches!(
        &converted[0],
        Step::AddTextLayer {
            font_item_id: 42,
            fallback_font_item_ids,
            anchor: IPoint { x: 120, y: 80 },
            ..
        } if fallback_font_item_ids == &[43, 44]
    ));
    assert!(matches!(
        &converted[1],
        Step::UpdateTextLayer {
            layer: NodeId(10),
            font_item_ids: Some(ids),
            commit_mode: HandleMode::Commit(CommitMode::Merge),
            ..
        } if ids == &[42]
    ));
    assert!(matches!(
        converted[2],
        Step::AddShapeLayer {
            anchor: IPoint { x: 10, y: 20 },
            ..
        }
    ));
    assert!(matches!(
        converted[3],
        Step::UpdateShapeLayer {
            layer: NodeId(12),
            commit_mode: HandleMode::Preview,
            ..
        }
    ));
    assert!(matches!(
        converted[4],
        Step::ConvertShapeToPath { layer: NodeId(12) }
    ));
    assert!(matches!(
        converted[5],
        Step::SetLayerEffects {
            layer: NodeId(10),
            commit_mode: HandleMode::Commit(CommitMode::Step),
            ..
        }
    ));
    assert!(matches!(
        converted[6],
        Step::RemoveLayerEffects { layer: NodeId(10) }
    ));
    assert!(matches!(
        converted[7],
        Step::WrapMaskedLayerForEffects { layer: NodeId(10) }
    ));

    // LayerSummary -> EditLayerSummaryDto の新規 M25 フィールドと EditLayerKindDto::{Text, Shape}
    assert_eq!(
        serde_json::to_value(EditLayerKindDto::Text).unwrap(),
        json!("text")
    );
    assert_eq!(
        serde_json::to_value(EditLayerKindDto::Shape).unwrap(),
        json!("shape")
    );
    let summary = LayerSummary {
        id: NodeId(10),
        kind: LayerKind::Text,
        parent: None,
        chain: ChainTarget::Root,
        index_in_chain: 0,
        clipped: false,
        clipped_base: false,
        depth: 0,
        name: Some("タイトル".into()),
        locked: false,
        visible: true,
        mode: LayerMode::Blend(LayerBlendMode::Normal),
        opacity: 1.0,
        offset: IPoint { x: 96, y: 40 },
        width: Some(180),
        height: Some(72),
        format: Some("rgba8".into()),
        op_node: None,
        op_name: None,
        mask_node: None,
        has_mask: false,
        mask_reads_prev_pixels: false,
        resize_node: None,
        interpolation: None,
        transform_node: None,
        warp_node: None,
        liquify_node: None,
        transform_base_width: None,
        transform_base_height: None,
        paint_node: None,
        fixed_input: None,
        standalone: false,
        text_node: Some(NodeId(9)),
        shape_node: None,
        effects_node: Some(NodeId(11)),
        effects_enabled: true,
        effects_pad: Some([4, 2, 12, 14]),
        text_origin: Some([-2, -38]),
        text_font_hashes: Some(vec!["00".repeat(32)]),
        shape_origin: None,
        has_downstream_transform: false,
        ml_mask_generator: Some("vision.foreground/1".into()),
        ml_mask_stale: true,
        ml_patch_generator: Some("coreml.lama/1".into()),
        ml_patch_stale: true,
    };
    let dto: EditLayerSummaryDto = summary.into();
    let val = serde_json::to_value(&dto).unwrap();
    assert_eq!(val["kind"], json!("text"));
    assert_eq!(val["textNode"], json!(9));
    assert_eq!(val["shapeNode"], json!(null));
    assert_eq!(val["effectsNode"], json!(11));
    assert_eq!(val["effectsEnabled"], json!(true));
    assert_eq!(val["effectsPad"], json!([4, 2, 12, 14]));
    assert_eq!(val["textOrigin"], json!([-2, -38]));
    assert_eq!(val["shapeOrigin"], json!(null));
    assert_eq!(val["hasDownstreamTransform"], json!(false));
    assert_eq!(val["mlMaskGenerator"], json!("vision.foreground/1"));
    assert_eq!(val["mlMaskStale"], json!(true));
    assert_eq!(val["mlPatchGenerator"], json!("coreml.lama/1"));
    assert_eq!(val["mlPatchStale"], json!(true));

    let err = EditorError::ModelUnavailable {
        model_id: "coreml.lama/1".into(),
        corrupt: false,
        message: "未導入".into(),
    };
    let app_err = AppError::from(err);
    assert_eq!(app_err.code, crate::error::AppErrorCode::ModelUnavailable);
}

/// M26 段 3（E92）ML コマンド入力・出力 DTO のシリアライズ／デシリアライズ往復検証。
#[test]
fn m26_ml_dtos_roundtrip() {
    let fg: EditMlGeneratorDto = serde_json::from_value(json!("vision.foreground/1")).unwrap();
    let person: EditMlGeneratorDto = serde_json::from_value(json!("vision.person/1")).unwrap();
    let birefnet: EditMlGeneratorDto = serde_json::from_value(json!("coreml.birefnet/1")).unwrap();
    assert_eq!(MlGenerator::from(fg), MlGenerator::Foreground);
    assert_eq!(MlGenerator::from(person), MlGenerator::Person);
    assert_eq!(MlGenerator::from(birefnet), MlGenerator::BiRefNet);
    assert_eq!(
        serde_json::to_value(fg).unwrap(),
        json!("vision.foreground/1")
    );
    assert_eq!(
        serde_json::to_value(person).unwrap(),
        json!("vision.person/1")
    );
    assert_eq!(
        serde_json::to_value(birefnet).unwrap(),
        json!("coreml.birefnet/1")
    );

    let bg: EditMlRemoveBgTargetDto =
        serde_json::from_value(json!({ "type": "background" })).unwrap();
    let layer: EditMlRemoveBgTargetDto =
        serde_json::from_value(json!({ "type": "layer", "node": 42 })).unwrap();
    assert_eq!(MlRemoveBgTarget::from(bg), MlRemoveBgTarget::Background);
    assert_eq!(
        MlRemoveBgTarget::from(layer),
        MlRemoveBgTarget::Layer(NodeId(42))
    );

    let empty: EditMlSelectOutcomeDto = MlSelectOutcome::Empty {
        message: "被写体が見つかりませんでした".into(),
    }
    .into();
    assert_eq!(
        serde_json::to_value(&empty).unwrap(),
        json!({ "type": "empty", "message": "被写体が見つかりませんでした" })
    );
    assert_eq!(
        serde_json::to_value(EditMlSelectOutcomeDto::from(MlSelectOutcome::Canceled)).unwrap(),
        json!({ "type": "canceled" })
    );
    assert_eq!(
        serde_json::to_value(EditMlSelectOutcomeDto::from(MlSelectOutcome::Superseded)).unwrap(),
        json!({ "type": "superseded" })
    );
    let failed: EditMlStepOutcomeDto = MlStepOutcome::Failed(Problem {
        code: ProblemCode::TooLarge,
        message: "大きすぎます".into(),
        issues: Vec::new(),
    })
    .into();
    assert_eq!(
        serde_json::to_value(&failed).unwrap(),
        json!({
            "type": "failed",
            "problem": {
                "code": "TooLarge",
                "message": "大きすぎます",
                "issues": []
            }
        })
    );
}
