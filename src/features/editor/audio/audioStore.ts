/**
 * 音声エディタの表示・再生・選択の状態と操作（M13 の段 6。設計 §2.1〜§2.5、design.md §3.1 の「音声エディタ」の案文）。
 *
 * - コアの `EditorAdapter` を音声で作る（`AUDIO_ADAPTER`）。波形の面は React の外の `WaveController`、編集中の試聴は
 *   `EditorPlayer`（PCM は `PcmFeed`）。開くたびに作り、閉じたら捨てる。
 * - 画面に出すもの（表示の要約・見ている区間・カーソル・選択・ツール・切り詰めの枠・ドラッグの手元の値・再生の状態・
 *   聞き比べ・ラウドネス・波形のレベルの状態）は Zustand（`useAudioStore`）。文書・状態・保存はコアのストア。
 * - 結果 1 つ分の変更はためて、`settle` で 1 回で適用する（画像と同じ）。
 * - 選択は文書に入れない（⌘Z の外）。Space はカーソルから鳴らし、止めた位置が新しいカーソル。選択があれば選択の始めから
 *   終わりまで鳴らして止まる（カーソルは動かさない。途中で止めたら止めた位置）。
 * - ほかの音との排他：鳴らし始めたらプレーヤーを一時停止し、試聴・効果音を止める。プレーヤーが鳴り始めたら止める。
 * - ラウドネスは、仮でない結果が届いたときに、今の出力（`samplesId`）を計測していなければ `edit_measure` で要求する。計測して
 *   いる間・古い間は前の値を出す（`loudnessFresh` が偽）。長い音声を計測している間（Measuring）は、計測が進むよう
 *   work: true で要求し続ける。一時的なエラー（Busy）は保持せずに再要求する。
 * - スペクトログラムの面（M17 段 8）：波形の面（`WaveController`）のレーンの内容を、下に敷いた `SpectrogramController` が描く。
 *   表示の設定（チャンネル・下限）は localStorage、表示対象は開いている間だけ保持する。
 */

import { create } from 'zustand';

import { ja } from '../../../i18n/ja';
import {
  autoTrimAudioSilenceEdit,
  type EditAudioAutoTrimSilenceOutcomeDto,
  type EditAudioAutoTrimSilenceRequestDto,
  type EditAudioNodeDto,
  type EditAudioSourceDto,
  type EditAudioView,
  type EditAudioViewport,
  type EditLoudnessStateDto,
  type EditMarkerDto,
  type EditSourcePieceDto,
  type EditSpanDto,
  type EditStepDto,
  type EditViewportDto,
  eqCurve,
  measureEdit,
  specAverageEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { isIpcError } from '../../../ipc/result';
import { notify } from '../../../stores/noticeStore';
import { audioRuntime, holdAudio } from '../../asset/audioRuntime';
import { stopAudition } from '../../asset/auditionStore';
import { playerController } from '../../player/playerActions';
import { usePlayerStore } from '../../player/playerStore';
import {
  applyEditorStatus,
  type EditorAdapter,
  type EditorAdapterContext,
  type EditorAdapterFactory,
  type EditorDoc,
  sendParam,
  useEditorStore,
  whenEditorSettled,
} from '../editorStore';
import { addSteps, type ParamGesture } from '../paramSend';
import {
  approxCompatible,
  bandsJson,
  bandsParamOf,
  type BandsParam,
  type EqBand,
  type EqParams,
  eqJson,
  isMoving,
  readEqOf,
  soloBandOf,
} from './eqModel';
import { defaultParams, opSpec } from '../opsCatalog';
import { drawSpectrum } from './drawSpectrum';
import { dbToGain, type MatchLevels, matchGains } from './loudnessMatch';
import { drawWave } from './drawWave';
import { bandMotion } from './dynTiles';
import { targetNode } from './handles';
import {
  type CrossfadeRecord,
  EditorPlayer,
  PcmFeed,
  type PlacedRecord,
  type PlayRequest,
  type PlaySource,
  type SourceInfo,
  playbackChange,
} from './playback';
import {
  DEFAULT_SPECTRUM_SETTINGS,
  SPECTRUM_CHOICES,
  SpectrumController,
  type SpectrumSettings,
} from './spectrumController';
import {
  OUTPUT_PORT,
  SpectrogramController,
  type SpectroPort,
  type SpectroSettings,
} from './spectrogramController';
import {
  BAND_EDIT_DEFAULT_FFT,
  type BandEditDraft,
  type BandEditRegion,
  type BandEditSelection,
  DEFAULT_BAND_EDIT_DRAFT,
  MAX_BAND_REGIONS,
  bandRegionsJson,
  clampBandRegion,
  parseBandRegionsExact,
  projectBandRegions,
  resolveBandChannelForChannels,
} from './bandEditMath';
import {
  parseSpectroSettings,
  type PortShapeOf,
  SPECTRO_SETTINGS_KEY,
  samePort,
  spectroLaneNames,
  spectroPortShape,
  usableSpectroChannels,
} from './spectrogramModel';
import { specBands } from './spectrumMath';
import { fromSource, toSource } from './timeline';
import { trimFrameOf } from './trim';
import { EMPTY_OVERLAY, type FetchBytes, WaveController, type WaveOverlay } from './waveController';
import type { FrameSpan, WaveWindow } from './waveMath';

const t = ja.editor.audio;

/** ツール。 */
export type AudioTool = 'select' | 'trim' | 'fade' | 'loop';
export const AUDIO_TOOLS: readonly AudioTool[] = ['select', 'trim', 'fade', 'loop'];

/** 表示の要約。 */
export interface AudioViewSummary {
  rev: number;
  rate: number;
  channels: number;
  frames: number;
  loop: EditSpanDto | null;
  markers: EditMarkerDto[];
  samplesId: string;
  valid: EditSpanDto[];
  sourceMap: EditSourcePieceDto[] | null;
  nodes: EditAudioNodeDto[];
  /**
   * ストリーミング求解の進み（0〜1。M17 段 3）。null でなければ、この表示はヘッドの文書より古い（最後に公開した rev の計画で描いた
   * もの）。手元の値・枠をこの表示から戻さず、解き終えた表示を待つ。
   */
  solving: number | null;
  /** 試聴の情報（外して聞いている間。M17 段 6）。 */
  audition: EditAudioView['audition'];
}

/** 切り詰めの枠（T）。 */
export interface AudioTrim {
  /** 修正する切り詰めのノード（null は末尾に足す）。 */
  node: number | null;
  start: number;
  end: number;
  /** 枠を動かせる長さ（その操作の入力を表示し終えるまで null）。 */
  bounds: number | null;
  /** その操作を仮に無効にして入力を表示している。 */
  previewed: boolean;
}

/** ドラッグの途中の手元の値（フェード・ループ。届くまで描く値）。 */
export interface AudioLocal {
  fadeIn?: number;
  fadeOut?: number;
  loop?: FrameSpan | null;
}

/** 舞台の面（文書に入らない。開くと毎回波形から。M17 段 5・8）。 */
export const AUDIO_FACES = ['wave', 'spectrum', 'spectrogram'] as const;
export type AudioFace = (typeof AUDIO_FACES)[number];

/** 表示の設定を保持する箇所（見た目の設定なので localStorage。ライブラリのデータではない）。 */
const SPECTRUM_SETTINGS_KEY = 'kura.audioSpectrum.v1';

/** 保持した表示の設定（読めなければ既定）。 */
export function loadSpectrumSettings(): SpectrumSettings {
  try {
    const raw = localStorage.getItem(SPECTRUM_SETTINGS_KEY);
    if (!raw) return DEFAULT_SPECTRUM_SETTINGS;
    const v = JSON.parse(raw) as Partial<SpectrumSettings>;
    const num = (x: unknown, d: number) => (typeof x === 'number' && Number.isFinite(x) ? x : d);
    const d = DEFAULT_SPECTRUM_SETTINGS;
    const ch = v.channel;
    const channel =
      ch && typeof ch === 'object' && 'type' in ch
        ? ch.type === 'index'
          ? Number.isInteger((ch as { index?: unknown }).index)
            ? ch
            : d.channel
          : ['sum', 'mid', 'side'].includes(ch.type)
            ? ch
            : d.channel
        : d.channel;
    // 選べる値だけを受ける（壊れた値で描けない・要求できないことがないように）
    const pick = (x: unknown, choices: readonly number[], dv: number) => {
      const n = num(x, dv);
      return choices.includes(n) ? n : dv;
    };
    const index = channel.type === 'index' ? channel.index : 0;
    return {
      fall: pick(v.fall, SPECTRUM_CHOICES.fall, d.fall),
      tilt: pick(v.tilt, SPECTRUM_CHOICES.tilt, d.tilt),
      channel: index >= 0 && index <= 0xfffc ? channel : d.channel,
      range: pick(v.range, SPECTRUM_CHOICES.range, d.range),
      eqScale: pick(v.eqScale, SPECTRUM_CHOICES.eqScale, d.eqScale),
    };
  } catch {
    return DEFAULT_SPECTRUM_SETTINGS;
  }
}

/** 保持したスペクトログラムの表示の設定（M17 段 8。読めなければ既定）。 */
export function loadSpectroSettings(): SpectroSettings {
  try {
    return parseSpectroSettings(localStorage.getItem(SPECTRO_SETTINGS_KEY));
  } catch {
    return parseSpectroSettings(null);
  }
}

function saveSpectroSettings(settings: SpectroSettings): void {
  try {
    localStorage.setItem(SPECTRO_SETTINGS_KEY, JSON.stringify(settings));
  } catch {
    // 保持できなくても表示は続ける
  }
}

function saveSpectrumSettings(settings: SpectrumSettings): void {
  try {
    localStorage.setItem(SPECTRUM_SETTINGS_KEY, JSON.stringify(settings));
  } catch {
    // 保持できなくても表示は続ける
  }
}

/** スペクトログラムの応答のうち画面に出すもの（表示対象とその形・作っている様子。M17 段 8）。 */
export interface SpectroState extends PortShapeOf {
  building: boolean;
  percent: number;
}

/** 再生の状態。 */
export interface AudioPlayState {
  status: 'idle' | 'playing';
  /** カーソルから・選択だけ・ループを試聴。 */
  mode: 'cursor' | 'selection' | 'loop';
}

export interface AudioEditorState {
  view: AudioViewSummary | null;
  /** 元の形（開いたときの `source.audio`）。 */
  source: EditAudioSourceDto | null;
  window: WaveWindow;
  /** 波形のレベルを作り直している・まだない。 */
  peaksPending: boolean;
  peaksBuilding: boolean;
  cursor: number;
  selection: FrameSpan | null;
  tool: AudioTool;
  trim: AudioTrim | null;
  local: AudioLocal | null;
  play: AudioPlayState;
  /** 聞き比べ：鳴らす音（編集後・元）。 */
  ab: PlaySource;
  /** 最後に分かったラウドネス（古いかは `loudnessFresh`）。 */
  loudness: EditLoudnessStateDto;
  loudnessFresh: boolean;
  /** ラウドネスの目標（LUFS。既定 −23）。 */
  loudnessTarget: number;
  /** ループのマーカーを離したらゼロ交差に寄せる。 */
  snapZero: boolean;
  /** 舞台の面（波形・スペクトル・スペクトログラム）。 */
  face: AudioFace;
  /** スペクトログラム面のツール（時間選択 vs 帯域選択・消しゴム。M34a）。 */
  spectroTool: 'select' | 'band';
  /** スペクトログラム上の 2D 帯域ドラッグ選択（適用前。M34a）。 */
  bandSelection: BandEditSelection | null;
  /** 帯域選択ツールの現在の減衰・フェザー・チャンネル設定（M34a）。 */
  bandEditDraft: BandEditDraft;
  /** クリックしたレーンからチャンネルを自動設定してよいか（ドロップダウンで手動選択すると false。分割切替・ノード/セッション切替で true に戻す）。 */
  bandChannelAuto: boolean;
  /**
   * 連続適用・連続編集で先の未応答変更が失われないように持つチケット付き手元 `regions`（`eqLocal` と同じ設計。M34a）。
   */
  bandRegionsLocal: Record<number, { regions: BandEditRegion[]; ticket: number | null }>;
  /** EQ マッチダイアログの開閉と対象 `audio.eq` ノード（null は新規追加。M34a）。 */
  eqMatchDialog: { node: number | null } | null;
  /** スペクトルの面の表示の設定。 */
  spectrum: SpectrumSettings;
  /** スペクトログラムの面の表示の設定（M17 段 8。localStorage に保持する）。 */
  spectrogram: SpectroSettings;
  /** スペクトログラムの表示対象（開いている間だけ保持する。ノードが消えたら出力）。 */
  spectroPort: SpectroPort;
  /** スペクトログラムの応答（ラベルの選択肢・左下の「作っています」。まだなければ null）。 */
  spectroState: SpectroState | null;
  /** 面と右パネルで選んだイコライザのバンド（番号）とポインタを載せたバンド。 */
  eqBand: number | null;
  eqHover: number | null;
  /**
   * 面でサイドチェーンのフィルタを修正しているコンプレッサー（M18 段 5。［スペクトルで直す］で入る。ほかのノードを選ぶ・
   * スペクトルの面を離れる・ノードが消えたらやめる）。
   */
  sidechainEdit: number | null;
  /**
   * 送ったバンドの列を手元に持つ（応答の前に続けて変えても前の編集操作を土台にする。`ticket` は送った編集操作の番号で、`acked` が
   * それ以上になったら、または文書の値が同じになったらやめる。ドラッグの間は `ticket` が null）。ノードがまだない（足す
   * 前のピークからのドラッグ）ときは `node` が null。
   */
  eqLocal: { node: number | null; bands: EqBand[]; ticket: number | null } | null;
  /** キーの編集操作のあとに読み上げる選んだバンドの読み（面の `aria-live`）。 */
  eqAnnounce: string;
  /**
   * 一時的に外して聞くノード（M17 段 6。文書に入らない・取り消しの外。スペクトルの面のイコライザだけ。面・見るノードが
   * 替わった・ノードが消えた・閉じたらやめる）。
   */
  bypass: number | null;
  /** ［ソロで聞く］を押してある（M17 段 6。選んだバンドに付いて行く）。 */
  soloOn: boolean;
  /** スペクトルの面で Q を押している間（M17 段 6）。 */
  soloHeld: boolean;
  /** 音量を合わせて聞く（M17 段 6。アプリを開いている間だけ保持する。localStorage には置かない）。 */
  matchOn: boolean;
  /** 無音自動トリムの実行中フラグ（二重実行・操作競合の抑止。M27 段 3）。 */
  autoTrimBusy: boolean;
  /** 最適ループ点探索の実行中フラグ（M34b）。 */
  loopSnapBusy: boolean;
  /** スマートループ点探索で高相関時に提案する曲線既定（M34b。利用者はいつでも切替可）。 */
  loopCurveHint: { curve: 'equalPower' | 'linear'; seq: number } | null;
  /**
   * 合わせている様子（押してある間だけ）：鳴らす音ごとの下げる量（dB）と、比べる音を計測しているか。
   */
  matchInfo: {
    source: number;
    edited: number;
    bypassing: boolean;
    /** 比べる音をまだ計測している（分からない）。 */
    pending: boolean;
    /** 計測できない音（無音など）があって、比べる音が 2 つそろわない。 */
    unmeasured: boolean;
  } | null;
}

const IDLE_PLAY: AudioPlayState = { status: 'idle', mode: 'cursor' };

function initialState(
  keep?: Pick<
    AudioEditorState,
    'loudnessTarget' | 'snapZero' | 'spectrum' | 'spectrogram' | 'matchOn'
  >,
): AudioEditorState {
  return {
    view: null,
    source: null,
    window: { start: 0, span: 1 },
    peaksPending: true,
    peaksBuilding: true,
    cursor: 0,
    selection: null,
    tool: 'select',
    trim: null,
    local: null,
    play: IDLE_PLAY,
    ab: 'edited',
    loudness: { type: 'idle' },
    loudnessFresh: false,
    loudnessTarget: keep?.loudnessTarget ?? -23,
    snapZero: keep?.snapZero ?? true,
    face: 'wave',
    spectroTool: 'select',
    bandSelection: null,
    bandEditDraft: DEFAULT_BAND_EDIT_DRAFT,
    bandChannelAuto: true,
    bandRegionsLocal: {},
    eqMatchDialog: null,
    eqBand: null,
    eqHover: null,
    sidechainEdit: null,
    eqLocal: null,
    eqAnnounce: '',
    bypass: null,
    soloOn: false,
    soloHeld: false,
    matchOn: keep?.matchOn ?? false,
    autoTrimBusy: false,
    loopSnapBusy: false,
    loopCurveHint: null,
    matchInfo: null,
    spectrum: keep?.spectrum ?? loadSpectrumSettings(),
    spectrogram: keep?.spectrogram ?? loadSpectroSettings(),
    spectroPort: OUTPUT_PORT,
    spectroState: null,
  };
}

export const useAudioStore = create<AudioEditorState>(() => initialState());

// ===== 純粋な関数 =====

/** 表示の結果の要約。 */
export function summarizeAudioView(view: EditAudioView): AudioViewSummary {
  return {
    rev: view.rev,
    rate: view.rate,
    channels: view.channels,
    frames: view.frames,
    loop: view.loop,
    markers: view.markers,
    samplesId: view.samplesId,
    valid: view.valid,
    sourceMap: view.sourceMap,
    nodes: view.nodes,
    solving: view.solving,
    audition: view.audition,
  };
}

/** 最後の有効なノード（その操作のもの）。 */
export function lastNodeOf(
  nodes: readonly EditAudioNodeDto[],
  op: string,
): EditAudioNodeDto | null {
  for (let i = nodes.length - 1; i >= 0; i--) {
    const n = nodes[i];
    if (n && n.op === op && n.enabled) return n;
  }
  return null;
}

/**
 * 曲線・欄に出すフェードのノード。フェードのツールではドラッグ・欄が修正するのと同じノード（選んだフェード、なければ最後の
 * フェード。外していても：修正すると有効に戻る）、ほかのツールでは音に効いている有効なノードだけ（対象が外れていれば最後の
 * 有効なフェード）。
 */
export function fadeNodeOf(s: AudioEditorState): EditAudioNodeDto | null {
  const view = s.view;
  if (!view) return null;
  const editor = useEditorStore.getState();
  const id = targetNode(editor.doc, editor.selected, 'audio.fade');
  const target = id === null ? null : (view.nodes.find((n) => n.id === id) ?? null);
  if (s.tool === 'fade') return target ?? lastNodeOf(view.nodes, 'audio.fade');
  return target?.enabled ? target : lastNodeOf(view.nodes, 'audio.fade');
}

/** 波形に重ねるもの（ストアの状態から）。 */
export function overlayOf(s: AudioEditorState): WaveOverlay {
  const view = s.view;
  if (!view) return EMPTY_OVERLAY;
  const total = view.frames;
  const fadeNode = fadeNodeOf(s);
  const marks = fadeNode?.marks?.type === 'fade' ? fadeNode.marks : null;
  const inEnd = s.local?.fadeIn ?? marks?.inEnd ?? 0;
  const outStart = s.local?.fadeOut ?? marks?.outStart ?? total;
  // 曲線の見かけの始まり・終わり（マーカーのまま。null は写像できないので描かない）。ノードがなければ末尾に足す（下流がない）ので
  // 0 と出力の長さ
  const inStart = fadeNode === null ? 0 : (marks?.inStart ?? null);
  const outEnd = fadeNode === null ? total : (marks?.outEnd ?? null);
  // スペクトログラムの面はフェードの曲線を出さない（M17 段 8。F で波形に戻して修正する）
  const showFade =
    s.face !== 'spectrogram' &&
    (s.tool === 'fade' || (marks !== null && (inEnd > 0 || outStart < total)));
  const loop = s.local && 'loop' in s.local ? (s.local.loop ?? null) : view.loop;
  const bandRegions = s.face === 'spectrogram' ? activeBandEditRegions(s) : [];
  const bandChannelsMode =
    s.face === 'spectrogram'
      ? usableSpectroChannels(s.spectrogram.channels, s.spectroState?.portChannels ?? view.channels)
      : undefined;
  return {
    cursor: Math.min(total, Math.max(0, s.cursor)),
    selection: s.selection,
    trim: s.trim && s.trim.bounds !== null ? { start: s.trim.start, end: s.trim.end } : null,
    fade: showFade
      ? {
          inStart,
          inEnd: Math.min(total, Math.max(0, inEnd)),
          outStart: Math.min(total, Math.max(0, outStart)),
          outEnd,
          curve: curveOf(fadeNode),
          handles: s.tool === 'fade',
        }
      : null,
    loop,
    loopFlags: s.tool === 'loop' || loop !== null,
    markers: view.markers,
    bandSelection: s.face === 'spectrogram' ? s.bandSelection : null,
    bandRegions,
    bandChannelsMode,
  };
}

/** ノードの現在の `regions`（未応答のチケット付きローカル状態優先・既存浮動小数精度を保持）。 */
export function bandRegionsForNode(node: number): BandEditRegion[] {
  const local = useAudioStore.getState().bandRegionsLocal[node];
  if (local) return local.regions;
  return parseBandRegionsExact(useEditorStore.getState().doc.nodes[node]?.params);
}

/** 選択中または最新の有効な `audio.band_edit` ノードの領域一覧（下流 trim / resample を順射影して重ね表示）。 */
function activeBandEditRegions(s: AudioEditorState): BandEditRegion[] {
  const { doc, selected } = useEditorStore.getState();
  const nodeId = targetNode(doc, selected, 'audio.band_edit');
  if (nodeId === null) return [];
  const node = doc.nodes[nodeId];
  if (!node || !node.enabled) return [];
  const regions = s.bandRegionsLocal[nodeId]?.regions ?? parseBandRegionsExact(node.params);
  const viewNode = s.view?.nodes.find((n) => n.id === nodeId);
  if (!viewNode) return regions;
  const map = viewNode.marks?.type === 'bandEdit' ? viewNode.marks.map : null;
  return projectBandRegions(regions, map);
}

/** フェードの曲線（ノードの引数。なければ直線）。 */
function curveOf(node: EditAudioNodeDto | null): string {
  if (!node) return 'linear';
  const n = useEditorStore.getState().doc.nodes[node.id];
  const p = n?.params;
  return p && typeof p === 'object' && !Array.isArray(p) && typeof p.curve === 'string'
    ? p.curve
    : 'linear';
}

// ===== React の外の持ち物 =====

interface AudioRuntime {
  ctx: EditorAdapterContext;
  controller: WaveController;
  /** スペクトルの面（M17 段 5）。 */
  spectrum: SpectrumController;
  /** スペクトログラムの面（M17 段 8）。 */
  spectrogram: SpectrogramController;
  feed: PcmFeed;
  player: EditorPlayer;
  patch: Partial<AudioEditorState>;
  /** `edit_measure` を要求した出力（同じものは再要求しない）。 */
  measuredFor: string | null;
  /** 計測している（Measuring）出力。計測し終えるまで work: true で要求し続ける。 */
  measuringFor: string | null;
  /** 計測していると分かったときに送り終えていた要求の番号（それより後の要求の表示だけで「途中の計測を捨てた」とみる）。 */
  measuringAfter: number;
  /** 最後に送った要求の番号。 */
  lastSentSeq: number;
  lastView: EditAudioView | null;
  /** ドラッグの途中（取り消しを止める）。 */
  dragging: boolean;
  /** 無音自動トリムの実行世代（セッション跨ぎ・遅延 finally 解除のガード用。M27 段 3）。 */
  autoTrimSeq: number;
  unsubscribe: () => void;
  /** 音量を合わせて聞く（M17 段 6）：役ごとの最後に分かったラウドネス・要求した計測・鳴らす音ごとの倍率。 */
  match: MatchState;
}

/** 音量を合わせて聞くの手元の状態。 */
interface MatchState {
  /** 役ごとの最後に分かったラウドネス（undefined はまだ分からない、null は計測できない）。 */
  levels: { input?: number | null; output?: number | null; audition?: number | null };
  /** `audition` の値を計測した外したノード（替わったら捨てる）。 */
  auditionNode: number | null;
  /** 元の計測を要求した。 */
  inputAsked: boolean;
  /** 計測を要求した外して聞く音の id。 */
  auditionAsked: string | null;
  /** 鳴らす音ごとの倍率。 */
  gains: { source: number; edited: number };
}

let current: AudioRuntime | null = null;

/** kura:// の応答が 2xx でなかった。 */
class FetchError extends Error {
  constructor(readonly status: number) {
    super(`HTTP ${status}`);
  }
}

const realFetch: FetchBytes = async (url) => {
  const res = await fetch(url);
  if (!res.ok) throw new FetchError(res.status);
  return res.arrayBuffer();
};

let fetchImpl: FetchBytes = realFetch;
let drawImpl = drawWave;

/** テストで取る API・描く関数を差し替える（null で元に戻す）。 */
export function setAudioIoForTest(io: {
  fetch?: FetchBytes | null;
  draw?: typeof drawWave | null;
}): void {
  fetchImpl = io.fetch ?? realFetch;
  drawImpl = io.draw ?? drawWave;
}

/**
 * 音声エディタの自己点検（dev。`VITE_KURA_CHECK=1` のときだけ読み込む `src/dev/waveCheck.ts`）が受けるもの：継ぎ目
 * （置いた区間）・交差フェード・往復の時間（送った編集操作と表示）・PCM を取る時間・波形の描画。
 */
export interface AudioCheck {
  attach(parts: {
    player: EditorPlayer;
    controller: WaveController;
    spectrum: SpectrumController;
    spectrogram: SpectrogramController;
    session: () => string | null;
  }): void;
  /** エディタを捨てるとき（`controller` を付けた点検だけを外す。後から開いたエディタの点検は外さない）。 */
  detach?(controller: WaveController): void;
  sent?(seq: number, steps: readonly EditStepDto[]): void;
  shown?(seq: number, view: EditAudioView): void;
  placed?(record: PlacedRecord): void;
  crossfade?(record: CrossfadeRecord): void;
  fetched?(url: string, ms: number): void;
}

let checkHook: AudioCheck | null = null;

// 通常のビルドでは import.meta.env.VITE_KURA_CHECK が undefined に置き換わり、このブランチごと消える
if (import.meta.env.VITE_KURA_CHECK === '1') {
  void import('../../../dev/waveCheck').then(
    (m) => {
      checkHook = m.createAudioCheck();
    },
    () => undefined,
  );
}

/** 取る（自己点検があれば時間を渡す）。 */
function fetchTimed(url: string): Promise<ArrayBuffer> {
  const hook = checkHook;
  if (!hook?.fetched) return fetchImpl(url);
  const t0 = performance.now();
  return fetchImpl(url).then((buf) => {
    hook.fetched?.(url, performance.now() - t0);
    return buf;
  });
}

/** 今の波形の面の制御（開いていなければ null）。 */
export function audioController(): WaveController | null {
  return live()?.controller ?? null;
}

/** 圧縮量のレベルの受け手（右パネルのメーター・曲線の点。M18 段 6）。 */
const dynListeners = new Set<() => void>();

/**
 * 圧縮量のレベルが届いた・替わった（タイル・状態・要求するノード）ことを受ける。止まっている間のメーターは、これとカーソルが
 * 替わったときだけ読み直す（描く時刻のループを回し続けない。M18 段 6）。外す関数を返す。
 */
export function subscribeDynamics(listener: () => void): () => void {
  dynListeners.add(listener);
  return () => {
    dynListeners.delete(listener);
  };
}

/** 今のスペクトルの面（開いていなければ null）。 */
export function spectrumController(): SpectrumController | null {
  return live()?.spectrum ?? null;
}

/** 今のスペクトログラムの面（開いていなければ null。M17 段 8）。 */
export function spectrogramController(): SpectrogramController | null {
  return live()?.spectrogram ?? null;
}

/** 圧縮量のレベルを要求する操作（M18 段 5）。 */
export const DYNAMICS_OPS: readonly string[] = ['audio.compress', 'audio.limit'];

/**
 * 圧縮量のレベルを要求するノード：選んだノードがコンプレッサー・リミッターならそれ。そうでなく、スペクトルの面が出すイコライザに
 * 動くバンドがあれば、そのイコライザ（輪の中のいま動いている利得）。なければ null。
 */
export function dynamicsNode(): number | null {
  const { doc, selected } = useEditorStore.getState();
  const op = selected === null ? undefined : doc.nodes[selected]?.op;
  if (op !== undefined && DYNAMICS_OPS.includes(op)) return selected;
  if (useAudioStore.getState().face !== 'spectrum') return null;
  const edit = spectrumEdit();
  if (edit === null || edit.param !== 'bands') return null;
  const n = doc.nodes[edit.node];
  return readEqOf(n?.op, n?.params).bands.some(isMoving) ? edit.node : null;
}

/** スペクトルの面が修正するバンドの列（M18 段 5）：ノードと引数（イコライザの `bands` かコンプレッサーの `sidechain`）。 */
export interface SpectrumEdit {
  node: number;
  param: BandsParam;
}

/**
 * 面が修正するバンドの列を決める：サイドチェーンを修正しているならそのコンプレッサー、なければ選んだイコライザ、なければ最後の
 * イコライザ（なければ null）。
 */
export function spectrumEditOf(
  doc: EditorDoc,
  selected: number | null,
  sidechain: number | null,
): SpectrumEdit | null {
  if (sidechain !== null && doc.nodes[sidechain]?.op === 'audio.compress') {
    return { node: sidechain, param: 'sidechain' };
  }
  const node = targetNode(doc, selected, 'audio.eq');
  return node === null ? null : { node, param: 'bands' };
}

/** 今の面が修正するバンドの列。 */
export function spectrumEdit(): SpectrumEdit | null {
  const { doc, selected } = useEditorStore.getState();
  return spectrumEditOf(doc, selected, useAudioStore.getState().sidechainEdit);
}

/** 面の見るノード（修正するバンドの列のノード。なければ null）。 */
export function spectrumTarget(): number | null {
  return spectrumEdit()?.node ?? null;
}

/** 面が修正するバンドの列（React から。ノードと、サイドチェーンか）。 */
export function useSpectrumEdit(): { node: number | null; sidechain: boolean } {
  const chain = useAudioStore((s) => s.sidechainEdit);
  const node = useEditorStore((e) => spectrumEditOf(e.doc, e.selected, chain)?.node ?? null);
  const sidechain = useEditorStore(
    (e) => spectrumEditOf(e.doc, e.selected, chain)?.param === 'sidechain',
  );
  return { node, sidechain };
}

/**
 * コンプレッサーのサイドチェーンのフィルタをスペクトルの面で直す（M18 段 5。［スペクトルで直す］）：面をスペクトルに替え、
 * 面の編集先をそのノードの `sidechain` にする（アナライザはそのノードの入力。動き・直線位相・外して聞く・ソロはない）。
 */
export function editSidechain(node: number): void {
  if (isAudioEditBusy()) return;
  if (useEditorStore.getState().doc.nodes[node]?.op !== 'audio.compress') return;
  if (live()?.dragging) return;
  sealEq();
  const s = useAudioStore.getState();
  if (s.sidechainEdit !== node) {
    useAudioStore.setState({ sidechainEdit: node, eqBand: null, eqLocal: null, bypass: null });
  }
  setAudioFace('spectrum');
}

/** サイドチェーンを修正するのをやめる（面はスペクトルのまま、見るイコライザに戻る）。 */
export function endSidechainEdit(): void {
  if (isAudioEditBusy()) return;
  if (useAudioStore.getState().sidechainEdit === null || live()?.dragging) return;
  sealEq();
  useAudioStore.setState({ sidechainEdit: null, eqBand: null, eqLocal: null });
}

/** 音声エディタ全体の排他処理中か（無音自動トリム走査中・ループ点探索中・ML 処理中）。 */
export function isAudioEditBusy(): boolean {
  const s = useAudioStore.getState();
  return useEditorStore.getState().mlBusy || s.autoTrimBusy || s.loopSnapBusy;
}

/** EQ マッチの起動・適用を抑止すべき状態か（編集中ビジー・保存中・開き直し待ち・仮値プレビュー中）。 */
export function isEqMatchBlocked(): boolean {
  const ed = useEditorStore.getState();
  return (
    isAudioEditBusy() ||
    ed.status?.saving != null ||
    Boolean(ed.status?.needsReopen) ||
    Boolean(ed.status?.provisional)
  );
}

/** EQ マッチの抑止状態（React コンポーネント用）。 */
export function useEqMatchBlocked(): boolean {
  const autoTrimBusy = useAudioStore((s) => s.autoTrimBusy);
  const edBlocked = useEditorStore(
    (s) =>
      s.mlBusy ||
      s.status?.saving != null ||
      Boolean(s.status?.needsReopen) ||
      Boolean(s.status?.provisional),
  );
  return autoTrimBusy || edBlocked;
}

/**
 * 面を替える（スペクトル・スペクトログラムへ替えるときは切り詰め・フェード・ループのツールを片付けて「選択」に戻す。どちらの
 * 面でも切り詰め・フェード・ループは波形に戻して行う）。
 */
export function setAudioFace(face: AudioFace): void {
  if (isAudioEditBusy()) return;
  const s = useAudioStore.getState();
  if (s.face === face) return;
  // ドラッグの途中は替えない（面を替えると押した要素が消えて離す編集操作が来ず、ドラッグのフラグ・仮の値が残る）
  if (live()?.dragging) return;
  // 外して聞くのはスペクトルの面のイコライザだけ（M17 段 6）：面を替えたらやめる
  if (s.bypass !== null) useAudioStore.setState({ bypass: null });
  // サイドチェーンを修正するのはスペクトルの面だけ（面を離れたらやめる。M18 段 5）
  if (face !== 'spectrum' && s.sidechainEdit !== null) {
    sealEq();
    useAudioStore.setState({ sidechainEdit: null, eqBand: null, eqLocal: null });
  }
  if (face !== 'wave') {
    if (s.trim) cancelTrim();
    useAudioStore.setState({
      face,
      tool: 'select',
      local: null,
      ...(face !== 'spectrogram' ? { bandSelection: null } : {}),
    });
  } else {
    useAudioStore.setState({ face, bandSelection: null });
  }
}

/** EQ マッチダイアログを開く（`node` が null なら適用時に新規 `audio.eq` を追加。M34a）。 */
export function openEqMatch(node: number | null): void {
  if (isEqMatchBlocked()) return;
  useAudioStore.setState({ eqMatchDialog: { node } });
}

/** EQ マッチダイアログを閉じる（M34a）。 */
export function closeEqMatch(): void {
  if (useAudioStore.getState().eqMatchDialog !== null) {
    useAudioStore.setState({ eqMatchDialog: null });
  }
}

/** スペクトログラム面のツール（時間選択 / 帯域選択）を切り替える（M34a）。 */
export function setSpectroTool(spectroTool: 'select' | 'band'): void {
  if (isAudioEditBusy()) return;
  const s = useAudioStore.getState();
  if (s.spectroTool === spectroTool) return;
  useAudioStore.setState({
    spectroTool,
    ...(spectroTool === 'select' ? { bandSelection: null } : {}),
  });
}

/** スペクトログラム面のツールをトグルする（E キー。M34a）。 */
export function toggleSpectroTool(): void {
  const cur = useAudioStore.getState().spectroTool;
  setSpectroTool(cur === 'band' ? 'select' : 'band');
}

/** スペクトログラム上の 2D 帯域選択を更新する（M34a）。 */
export function setBandSelection(bandSelection: BandEditSelection | null): void {
  useAudioStore.setState({ bandSelection });
}

/** スペクトログラム上の 2D 帯域選択を解除する（Esc 等。解除できたら true。M34a）。 */
export function clearBandSelection(): boolean {
  if (useAudioStore.getState().bandSelection === null) return false;
  useAudioStore.setState({ bandSelection: null });
  return true;
}

/** 帯域選択ツールのドラフト設定を更新する（`manualChannel` 指定時は自動追従を止め手動選択を保持。M34a）。 */
export function setBandEditDraft(
  patch: Partial<BandEditDraft>,
  opts?: { manualChannel?: boolean },
): void {
  const s = useAudioStore.getState();
  const outCh = s.view?.channels ?? s.source?.channels ?? 2;
  const merged = { ...s.bandEditDraft, ...patch };
  merged.channel = resolveBandChannelForChannels(merged.channel, outCh);
  useAudioStore.setState({
    bandEditDraft: merged,
    ...(opts?.manualChannel ? { bandChannelAuto: false } : {}),
  });
}

/** `audio.band_edit` ノードの `regions` をチケット付き手元バッファ経由で 1 Undo 単位送信する（連続操作ロスト防止。M34a）。 */
export function sendBandRegions(node: number, regions: BandEditRegion[]): number | null {
  if (isAudioEditBusy()) return null;
  const ticket = sendParam(node, 'regions', {
    kind: 'set',
    value: bandRegionsJson(regions),
  });
  if (ticket === null && live() !== null) return null;
  const cur = useAudioStore.getState().bandRegionsLocal;
  useAudioStore.setState({
    bandRegionsLocal: { ...cur, [node]: { regions, ticket } },
  });
  return ticket;
}

/**
 * 現在の 2D 帯域選択を `audio.band_edit` v1 へ 1 Undo 単位で適用する（M34a）。
 * 選択中または最新の有効かつ空きのある `audio.band_edit` ノード（下流に時間変換操作がない場合）へ追記し、
 * 無効ノード・64 領域満杯・下流 trim/resample ありの場合は末尾へ新規有効ノードを追加する。
 */
export function applyBandSelection(): boolean {
  if (isAudioEditBusy()) return false;
  const rt = live();
  const s = useAudioStore.getState();
  const sel = s.bandSelection;
  if (!rt || !sel || sel.endFrame <= sel.startFrame || sel.highHz <= sel.lowHz) return false;

  const { doc, selected } = useEditorStore.getState();
  const draft = s.bandEditDraft;
  const outChannels = s.view?.channels ?? s.source?.channels ?? 2;
  const effectiveChannel = resolveBandChannelForChannels(draft.channel, outChannels);
  const region = clampBandRegion({
    startFrame: sel.startFrame,
    endFrame: sel.endFrame,
    lowHz: sel.lowHz,
    highHz: sel.highHz,
    gainDb: draft.gainDb,
    featherMs: draft.featherMs,
    featherOct: draft.featherOct,
    channel: effectiveChannel,
  });

  // 既存 `audio.band_edit` ノードへ追記できるのは、有効で 64 領域未満かつ下流に時間変換操作がない場合のみ
  const candidate = targetNode(doc, selected, 'audio.band_edit');
  const candidateExisting = candidate !== null ? bandRegionsForNode(candidate) : [];
  const canAppend = (() => {
    if (candidate === null) return false;
    const node = doc.nodes[candidate];
    if (!node || !node.enabled) return false;
    if (candidateExisting.length >= MAX_BAND_REGIONS) return false;
    const idx = doc.order.indexOf(candidate);
    if (idx < 0) return false;
    for (let i = idx + 1; i < doc.order.length; i++) {
      const id = doc.order[i];
      const n = id === undefined ? undefined : doc.nodes[id];
      if (n && n.enabled && (n.op === 'audio.trim' || n.op === 'audio.resample')) {
        return false;
      }
    }
    return true;
  })();

  if (canAppend && candidate !== null) {
    const ticket = sendBandRegions(candidate, [...candidateExisting, region]);
    if (ticket === null) return false;
    useAudioStore.setState({ bandSelection: null });
    notify(t.bandEdit.appliedNotice);
    return true;
  }

  const desc = opSpec('audio.band_edit');
  if (!desc) return false;
  const params = {
    fftSize: BAND_EDIT_DEFAULT_FFT,
    regions: bandRegionsJson([region]),
  } as unknown as Record<string, never>;
  const pushed = rt.ctx.push(
    addSteps(doc.order.length, desc.id, desc.version, params).map((step) => ({ step })),
    { selectCreated: true },
  );
  if (!pushed) return false;
  useAudioStore.setState({ bandSelection: null });
  notify(t.bandEdit.appliedNotice);
  return true;
}

/**
 * 一時的に外して聞く（M17 段 6）：押すたびに、スペクトルの面が出すイコライザを外した音と今の音を切り替える。文書は変えない。
 */
export function toggleBypass(): void {
  const s = useAudioStore.getState();
  if (s.bypass !== null) {
    useAudioStore.setState({ bypass: null });
    return;
  }
  const edit = spectrumEdit();
  // サイドチェーンは外して聞かない（M18 段 5）
  if (s.face !== 'spectrum' || edit === null || edit.param !== 'bands') return;
  useAudioStore.setState({ bypass: edit.node });
}

/** ［ソロで聞く］（M17 段 6）：押すたびに、選んだバンドだけを鳴らすのと全体を切り替える。 */
export function toggleSolo(): void {
  const s = useAudioStore.getState();
  useAudioStore.setState({ soloOn: !s.soloOn });
}

/** Q を押している間のソロ（M17 段 6。離す・フォーカスが外れる・窓が隠れるとやめる）。 */
export function setSoloHeld(on: boolean): void {
  if (useAudioStore.getState().soloHeld !== on) useAudioStore.setState({ soloHeld: on });
}

/** 面が出すイコライザの入力のレート（周波数を収める・軸。なければ出力のレート）。 */
export function eqInputRate(): number {
  const s = useAudioStore.getState();
  const node = spectrumTarget();
  const viewNode = node === null ? undefined : s.view?.nodes.find((n) => n.id === node);
  return viewNode?.inRate ?? s.view?.rate ?? s.source?.rate ?? 48_000;
}

/** 面が出すイコライザの入力のチャンネル数（チャンネルの選び方。なければ出力の数）。 */
export function eqInputChannels(): number {
  const s = useAudioStore.getState();
  const node = spectrumTarget();
  const viewNode = node === null ? undefined : s.view?.nodes.find((n) => n.id === node);
  return viewNode?.inChannels ?? s.view?.channels ?? s.source?.channels ?? 2;
}

/** 面が出すイコライザの入力のレートとチャンネル数（React から。値が変われば描き直す）。 */
export function useEqPort(): { rate: number; channels: number } {
  const { node } = useSpectrumEdit();
  const rate = useAudioStore((s) => {
    const n = node === null ? undefined : s.view?.nodes.find((v) => v.id === node);
    return n?.inRate ?? s.view?.rate ?? s.source?.rate ?? 48_000;
  });
  const channels = useAudioStore((s) => {
    const n = node === null ? undefined : s.view?.nodes.find((v) => v.id === node);
    return n?.inChannels ?? s.view?.channels ?? s.source?.channels ?? 2;
  });
  return { rate, channels };
}

/**
 * 面が出すイコライザの今の引数（ヘッドの文書 ＋ 手元の値。ノードがなければ null）。サイドチェーンを修正しているなら、その
 * フィルタ（最小位相・利得 0。M18 段 5）。
 */
export function eqTargetParams(): { node: number; params: EqParams; param: BandsParam } | null {
  const edit = spectrumEdit();
  if (edit === null) return null;
  const node = edit.node;
  const n = useEditorStore.getState().doc.nodes[node];
  const params = readEqOf(n?.op, n?.params);
  const local = useAudioStore.getState().eqLocal;
  return {
    node,
    params: local && local.node === node ? { ...params, bands: local.bands } : params,
    param: edit.param,
  };
}

/**
 * イコライザのバンドの列を送る（手元に持つ）。ドラッグの途中は preview、離したら commitPreview、キー・ホイールは merge
 * （同じバンド・同じ項目の続きを 1 操作に。替わったら先に seal）、ほかは 1 操作。送った編集操作の番号を返す。
 */
let eqMergeKey: string | null = null;
export function sendEqBands(
  node: number,
  bands: EqBand[],
  gesture: ParamGesture['kind'],
  mergeKey: string | null = null,
): number | null {
  if (isAudioEditBusy()) return null;
  if (gesture === 'nudge' && mergeKey !== eqMergeKey) sealEq();
  if (gesture === 'nudge') eqMergeKey = mergeKey;
  const g: ParamGesture =
    gesture === 'drag' || gesture === 'nudge' || gesture === 'set'
      ? { kind: gesture, value: bandsJson(bands) }
      : gesture === 'release'
        ? { kind: 'release' }
        : gesture === 'cancel'
          ? { kind: 'cancel' }
          : { kind: 'seal' };
  const ticket = sendParam(node, bandsParam(node), g);
  // 実セッションが開いているのに sendParam が拒否された場合は eqLocal を汚さない
  if (ticket === null && live() !== null) return null;
  if (gesture === 'cancel') {
    useAudioStore.setState({ eqLocal: null });
  } else if (gesture !== 'seal') {
    useAudioStore.setState({
      eqLocal: { node, bands, ticket: gesture === 'drag' ? null : ticket },
    });
  }
  return ticket;
}

/** ノードのバンドの列の引数（コンプレッサーならサイドチェーン）。 */
function bandsParam(node: number): BandsParam {
  return bandsParamOf(useEditorStore.getState().doc.nodes[node]?.op);
}

/** キー・ホイールのまとめを閉じる（バンド・項目が替わった・ポインタの編集操作を始めた・面からフォーカスが出た）。 */
export function sealEq(): void {
  if (eqMergeKey === null) return;
  eqMergeKey = null;
  const node = spectrumTarget();
  if (node !== null) sendParam(node, bandsParam(node), { kind: 'seal' });
}

/** バンドを選ぶ（null で外す）。 */
export function setEqBand(band: number | null): void {
  if (useAudioStore.getState().eqBand === band) return;
  sealEq();
  useAudioStore.setState({ eqBand: band });
}

/** ポインタを載せたバンド。 */
export function setEqHover(band: number | null): void {
  if (useAudioStore.getState().eqHover !== band) useAudioStore.setState({ eqHover: band });
}

/**
 * イコライザを足す（面のダブルクリック・ピークからのドラッグで、イコライザがないとき。P5・P6）：正規化があればその前、なければ
 * 末尾に、バンドの列 `bands` で 1 操作で足し、足したノードを選ぶ。送信できたか真偽を返す。
 */
export function addEqNode(bands: EqBand[]): boolean {
  if (isAudioEditBusy()) return false;
  const rt = live();
  if (!rt) return false;
  const order = useEditorStore.getState().doc.order;
  const nodes = useEditorStore.getState().doc.nodes;
  const norm = order.findIndex((id) => nodes[id]?.op === 'audio.normalize');
  const at = norm >= 0 ? norm : order.length;
  const desc = opSpec('audio.eq');
  if (!desc) return false;
  const params = eqJson({ bands, phase: 'minimum', gainDb: 0 }) as Record<string, never>;
  const pushed = rt.ctx.push(
    addSteps(at, desc.id, desc.version, params).map((step) => ({ step })),
    { selectCreated: true },
  );
  if (!pushed) return false;
  useAudioStore.setState({ eqLocal: null, eqBand: 0 });
  return true;
}

/**
 * EQ マッチ結果を既存 `audio.eq` ノードへ 1 Undo 単位で適用する（無効ノードは同時に有効化。M34a）。
 * 送信できたか真偽を返す。
 */
export function applyEqMatchToNode(node: number, bands: EqBand[]): boolean {
  if (isEqMatchBlocked()) return false;
  const rt = live();
  if (!rt) return false;
  const target = useEditorStore.getState().doc.nodes[node];
  if (!target || target.op !== 'audio.eq') return false;
  const pushed = rt.ctx.push(
    [{ step: { type: 'applyEqMatch', node, bands: bandsJson(bands) } }],
    {},
  );
  if (!pushed) return false;
  useAudioStore.setState({ eqLocal: null, eqBand: 0 });
  return true;
}

/** スペクトルの面の表示の設定を替える（保持する）。 */
export function setSpectrumSettings(patch: Partial<SpectrumSettings>): void {
  const next = { ...useAudioStore.getState().spectrum, ...patch };
  saveSpectrumSettings(next);
  useAudioStore.setState({ spectrum: next });
}

/** スペクトログラムの表示の設定を替える（M17 段 8。見た目の設定なので localStorage に保持する）。 */
export function setSpectrogramSettings(patch: Partial<SpectroSettings>): void {
  const cur = useAudioStore.getState().spectrogram;
  const next = { ...cur, ...patch };
  saveSpectroSettings(next);
  const channelsChanged =
    patch.channels !== undefined && JSON.stringify(patch.channels) !== JSON.stringify(cur.channels);
  useAudioStore.setState({
    spectrogram: next,
    ...(channelsChanged ? { bandChannelAuto: true } : {}),
  });
}

/** スペクトログラムの表示対象を替える（M17 段 8。開いている間だけ保持する）。 */
export function setSpectroPort(port: SpectroPort): void {
  const now = useAudioStore.getState().spectroPort;
  if (samePort(now, port)) return;
  useAudioStore.setState({
    spectroPort: port.node === null ? OUTPUT_PORT : port,
    bandChannelAuto: true,
  });
}

/** 選んでよいチャンネルにする（入力のチャンネル数で選べないものは和に）。 */
export function usableChannel(
  channel: SpectrumSettings['channel'],
  channels: number,
): SpectrumSettings['channel'] {
  if (channel.type === 'index') return channel.index < channels ? channel : { type: 'sum' };
  if (channel.type === 'mid' || channel.type === 'side') {
    return channels === 2 ? channel : { type: 'sum' };
  }
  return channel;
}

/** 今の試聴（開いていなければ null。自己点検・テスト）。 */
export function audioPlayer(): EditorPlayer | null {
  return live()?.player ?? null;
}

function live(): AudioRuntime | null {
  return current?.ctx.current() ? current : null;
}

/** 開いていて編集操作を送れる持ち物（セッションがまだなら null）。 */
export function openedAudio(): AudioRuntime | null {
  const rt = live();
  return rt?.ctx.session() ? rt : null;
}

/** 結果 1 つ分の変更に足す（結果の外なら、すぐ適用する）。 */
function patchState(rt: AudioRuntime, patch: Partial<AudioEditorState>, now: boolean): void {
  if (now) useAudioStore.setState(patch);
  else Object.assign(rt.patch, patch);
}

/** 元の形（聞き比べの「元」）。 */
function sourceInfo(s: AudioEditorState): SourceInfo | null {
  const a = s.source;
  return a ? { rate: a.rate, channels: a.channels, frames: a.frames } : null;
}

/** 出力の形。 */
function outputInfo(s: AudioEditorState): SourceInfo | null {
  const v = s.view;
  return v ? { rate: v.rate, channels: v.channels, frames: v.frames } : null;
}

/** 出力の位置を鳴らす音の位置にする（元なら sourceMap で。写像できなければ null）。 */
function toPlayPos(s: AudioEditorState, ab: PlaySource, pos: number): number | null {
  if (ab === 'edited') return pos;
  return toSource(pos, s.view?.sourceMap ?? null);
}

/** 鳴らしている音の位置を出力の位置にする（写像できなければ null）。 */
function toOutputPos(s: AudioEditorState, ab: PlaySource, pos: number): number | null {
  if (ab === 'edited') return pos;
  return fromSource(pos, s.view?.sourceMap ?? null);
}

/** 再生位置（出力のフレーム。鳴らしていない・写像できなければ null）。波形の面が描く時刻ごとに読む。 */
export function audioPlayhead(): number | null {
  const rt = live();
  const pos = rt?.player.position() ?? null;
  if (!rt || pos === null) return null;
  const s = useAudioStore.getState();
  return toOutputPos(s, rt.player.source ?? s.ab, pos);
}

/** バックグラウンド処理を進める要求（音声のビューポートの `work: true`）か。 */
function isWorkRequest(viewport: EditViewportDto): boolean {
  return viewport.type === 'audio' && viewport.work;
}

/** 音声のアダプタを作る。 */
function createAudioAdapter(_item: ItemSummaryDto, ctx: EditorAdapterContext): EditorAdapter {
  const controller = new WaveController({
    draw: (canvas, scene) => drawImpl(canvas, scene),
    fetch: fetchTimed,
    onInfo: (info) => {
      if (!ctx.current()) return;
      useAudioStore.setState({
        window: info.window,
        peaksPending: info.pending,
        peaksBuilding: info.building,
      });
    },
    onIdle: (viewport, force) => {
      if (ctx.current()) ctx.requestView(viewport, force);
    },
    // 圧縮量のレベルが届いた（M18 段 5）：止まっていてもスペクトルの面の今の利得・右パネルのメーターと曲線の点を描き直す
    onDynamics: () => {
      if (!ctx.current()) return;
      if (useAudioStore.getState().face === 'spectrum') spectrum.invalidate();
      for (const f of [...dynListeners]) {
        try {
          f();
        } catch (e) {
          // 受け手のエラーで、レベルの取得（pump）・表示の当てはめを止めない
          console.error(e);
        }
      }
    },
    // 圧縮量のタイルがストアから追い出されていた（M18 段 5）：表示を再要求する
    onDynStale: () => {
      if (ctx.current()) ctx.requestView(controller.viewport(), true);
    },
    // スペクトログラムの面（M17 段 8）：波形の面が描いた同じ描く時刻に、同じ窓と割り付けで下の canvas を描く
    onRender: (scene) => {
      if (!scene.spectro) return;
      spectrogram.setGeometry({
        inner: scene.inner,
        lanes: scene.layout.lanes,
        window: scene.window,
      });
      spectrogram.drawNow();
    },
  });
  const feed = new PcmFeed({
    fetch: fetchTimed,
    output: controller.pcm,
    onLoaded: () => {
      if (ctx.current()) rt.player.tick();
    },
    onFailed: (source, index, count) => {
      if (ctx.current()) rt.player.chunkFailed(source, index, count);
    },
  });
  const player = new EditorPlayer({
    pool: audioRuntime().pool,
    peek: (source, i) => feed.peek(source, i),
    want: (source, i) => feed.want(source, i),
    need: (source, spans) => {
      if (source !== 'edited') return;
      // スペクトルの面の要求も再生の区間（チャンク揃え）にしてから、再生の要求を出す（波形のときも区間は保持する：
      // 再生中にスペクトルへ替えたら、すぐ今の区間で要求する）
      spectrum.setPlaybackSpans(spans);
      if (useAudioStore.getState().face === 'spectrum') {
        controller.setSpec(spectrum.specRequests());
      }
      // 圧縮量のレベルの作り始め位置を再生位置に寄せる（タイル 1 枚ごと。M18 段 5）
      syncDynamics();
      controller.setPlaybackSpans(spans);
    },
    volume: () => usePlayerStore.getState().prefs.volume / 100,
    // 音量を合わせて聞く（M17 段 6）：大きいほうを下げる倍率
    level: (source) => (source === 'source' ? rt.match.gains.source : rt.match.gains.edited),
    hold: holdAudio,
    onEnded: (pos, source) => {
      if (ctx.current()) playEnded(pos, source);
    },
    onPlaced: (record) => checkHook?.placed?.(record),
    onCrossfade: (record) => checkHook?.crossfade?.(record),
    onSwitchFailed: (reason) => {
      // 待っていた聞き比べの替えをやめた：表示を鳴っている音に戻す
      if (!ctx.current()) return;
      useAudioStore.setState({ ab: rt.player.source ?? useAudioStore.getState().ab });
      notify(reason === 'unmappable' ? t.abUnavailable : t.playFailed(t.pcmUnavailable));
    },
    onFailed: () => {
      if (ctx.current()) playFailed();
    },
  });
  const spectrum = new SpectrumController({
    fetch: fetchTimed,
    playhead: () => (player.playing ? audioPlayhead() : null),
    average: (session, request) => specAverageEdit(session, request),
    draw: (canvas, scene) => {
      const c2d = canvas.getContext('2d');
      if (c2d) drawSpectrum(c2d, scene);
    },
    onStale: () => {
      if (ctx.current()) ctx.requestView(controller.viewport(), true);
    },
    onWork: (on) => controller.setExtraWork(on, 'specAverage'),
  });
  const spectrogram = new SpectrogramController({
    fetch: fetchTimed,
    onStale: () => {
      if (ctx.current()) ctx.requestView(controller.viewport(), true);
    },
    onRequest: () => {
      if (useAudioStore.getState().face === 'spectrogram') {
        controller.setSpectro(spectrogram.request());
      }
    },
    onFallback: (what) => {
      // 見ていたノードが消えた：表示対象を出力に戻す（結果を受け終えてから適用する）
      if (what === 'port') rt.patch.spectroPort = OUTPUT_PORT;
    },
  });
  /**
   * スペクトログラムの面の入力（表示対象・チャンネル・下限・作り始め位置・レーンの目盛り）を渡し、要求の spectro を替える
   * （M17 段 8）。チャンネルは表示対象のチャンネルの数で選べるものにする（選べなければ分ける。保持した設定は変えない）。
   */
  const syncSpectrogram = () => {
    const s = useAudioStore.getState();
    if (s.face !== 'spectrogram') {
      controller.setSpectrogram(null);
      controller.setSpectro(null);
      return;
    }
    const view = rt.lastView;
    // 結果を受けている間に出力へ戻した表示対象（まだストアに適用していない）を先に見る
    const port = rt.patch.spectroPort ?? s.spectroPort;
    const output = {
      rate: view?.rate ?? s.source?.rate ?? 48_000,
      channels: view?.channels ?? s.source?.channels ?? 2,
    };
    const shape = spectroPortShape(port, view?.nodes ?? [], output, view?.spectro ?? null);
    const channels = usableSpectroChannels(s.spectrogram.channels, shape.channels);
    spectrogram.setPort(port);
    spectrogram.setSettings({ channels, floor: s.spectrogram.floor });
    // 作り始め位置：鳴らしていれば再生位置、止まっていればカーソル
    spectrogram.setAnchor(s.play.status === 'playing' ? (audioPlayhead() ?? s.cursor) : s.cursor);
    const info = spectrogram.state;
    controller.setSpectrogram({
      names: spectroLaneNames(channels, shape.channels),
      bands: info?.bands ?? specBands(shape.rate).length,
      nyquist: (info?.rate ?? shape.rate) / 2,
    });
    controller.setSpectro(spectrogram.request());
  };
  /**
   * 圧縮量のレベルの要求（M18 段 5）：選んだノードがコンプレッサー・リミッターなら、そのノードを要求し（右パネルのメーター・曲線の
   * 点も読む）、波形の面なら波形に重ねる。作り始め位置は、鳴らしていれば再生位置、止まっていればカーソル。
   */
  const syncDynamics = () => {
    const s = useAudioStore.getState();
    const node = dynamicsNode();
    const anchor = s.play.status === 'playing' ? (audioPlayhead() ?? s.cursor) : s.cursor;
    controller.setDynamics({ node, anchor, overlay: node !== null && s.face === 'wave' });
  };
  /**
   * ダイナミック EQ のバンドのいま動いている利得（M18 段 5）：スペクトルの面が描くたびに、要求しているノードが面のイコライザ
   * なら、再生位置（止まっていればカーソル）の列から読む。
   */
  spectrum.setMotion((band) => {
    const dyn = controller.dyn;
    const info = dyn.state;
    const node = spectrumEdit();
    if (!info || node === null || node.param !== 'bands' || dyn.target !== node.node) return null;
    const s = useAudioStore.getState();
    const frame = s.play.status === 'playing' ? (audioPlayhead() ?? s.cursor) : s.cursor;
    const read = dyn.readAt(frame);
    const channel = usableChannel(s.spectrum.channel, eqInputChannels());
    return read ? bandMotion(read.layout, read.sample, band, channel) : null;
  });
  // スペクトルの面の入力（面・設定・見るノード・止まっているときのカーソルと選択・再生）を制御に渡し、要求の spec を替える
  let stillTimer: ReturnType<typeof setTimeout> | null = null;
  /** 見るノードとチャンネル（入力のチャンネル数で選べるもの）を渡す（表示の結果が届くたびにも：上流でチャンネルの数が変わる）。 */
  const syncTarget = () => {
    const s = useAudioStore.getState();
    const edit = spectrumEdit();
    spectrum.setTarget(edit?.node ?? null, edit?.param === 'sidechain');
    spectrum.setSettings({
      ...s.spectrum,
      channel: usableChannel(s.spectrum.channel, eqInputChannels()),
    });
  };
  const syncSpectrum = (immediateStill: boolean) => {
    const s = useAudioStore.getState();
    const onFace = s.face === 'spectrum';
    controller.setStrip(onFace);
    if (!onFace) {
      controller.setSpec(null);
      spectrum.setPlaying(false);
      return;
    }
    syncTarget();
    spectrum.setPlaying(s.play.status === 'playing');
    const applyStill = () => {
      const now = useAudioStore.getState();
      spectrum.setStill({ cursor: now.cursor, selection: now.selection });
      controller.setSpec(spectrum.specRequests());
    };
    if (stillTimer !== null) clearTimeout(stillTimer);
    stillTimer = null;
    if (immediateStill || rt.dragging) {
      if (!rt.dragging) applyStill();
      else controller.setSpec(spectrum.specRequests());
    } else {
      // 選択・カーソルは操作が止まってから（ドラッグのたびに平均を要求しない）
      stillTimer = setTimeout(() => {
        stillTimer = null;
        if (live() === rt) applyStill();
      }, 150);
      controller.setSpec(spectrum.specRequests());
    }
  };
  // イコライザの重ね：ヘッドの文書 ＋ 手元の値の曲線を、引数が変わるたびに求める。要求は 1 本ずつ（届くまで次を出さず、届いたら
  // そのときの引数で再要求する。直線位相は 1 回ごとに FIR を設計するので、ドラッグの間に要求を投入しない。M17 段 7）
  let curveSeq = 0;
  let curveKey = '';
  let curveBusy = false;
  let curve: import('./spectrumController').EqCurve | null = null;
  let lastTarget: number | null = null;
  const refreshEq = () => {
    const s = useAudioStore.getState();
    // 見るイコライザが替わった：選んだバンドを外す（面によらない：右パネルの表は波形のときも出る）。外して聞いていたら
    // やめる（外すのは面が出すイコライザだけ。M17 段 6）
    const targetNow = spectrumTarget();
    if (targetNow !== lastTarget) {
      lastTarget = targetNow;
      const patch: Partial<AudioEditorState> = {};
      if (s.bypass !== null && s.bypass !== targetNow) patch.bypass = null;
      if (s.eqBand !== null) patch.eqBand = null;
      if (Object.keys(patch).length > 0) {
        useAudioStore.setState(patch);
        return;
      }
    }
    if (s.face !== 'spectrum') {
      spectrum.setEqModel(null);
      return;
    }
    const target = eqTargetParams();
    const local = s.eqLocal;
    const params: EqParams | null = target
      ? target.params
      : local && local.node === null
        ? { bands: local.bands, phase: 'minimum', gainDb: 0 }
        : null;
    if (!params) {
      spectrum.setEqModel(null);
      return;
    }
    // 選んだバンドが消えた（消した・取り消した）：外す
    if (s.eqBand !== null && s.eqBand >= params.bands.length) {
      useAudioStore.setState({ eqBand: null });
      return;
    }
    const view = rt.lastView;
    const node = target ? view?.nodes.find((n) => n.id === target.node) : undefined;
    const rate = node?.inRate ?? view?.rate ?? s.source?.rate ?? 48_000;
    const channels = node?.inChannels ?? view?.channels ?? s.source?.channels ?? 2;
    const points = Math.max(64, Math.min(2_048, Math.round(spectrum.inner().w / 2) || 512));
    const key = JSON.stringify([eqJson(params), rate, channels, points]);
    const model = () => ({ bands: params.bands, curve, selected: s.eqBand, hovered: s.eqHover });
    if (key !== curveKey && !curveBusy) {
      curveKey = key;
      const seq = ++curveSeq;
      curveBusy = true;
      eqCurve(eqJson(params), rate, channels, points)
        .then((c) => {
          curveBusy = false;
          if (seq !== curveSeq || live() !== rt) return;
          curve = { freqs: c.freqs, total: c.total, bands: c.bands };
          refreshEq();
        })
        .catch(() => {
          curveBusy = false;
          // 求められない（引数が拒否された）：古い曲線を残さない（点と食い違う）
          if (seq !== curveSeq || live() !== rt) return;
          curve = null;
          refreshEq();
        });
    }
    spectrum.setEqModel(model());
    // 後の出し方：ドラッグ中・ストリーミング求解の間・離した直後（後が古い）は「前 ＋ 曲線」（チャンネルが合えば）か、前の後を
    // 薄く（P9）
    spectrum.setPostPolicy({
      busy: rt.dragging || (view?.solving ?? null) !== null,
      compatible: approxCompatible(params.bands, s.spectrum.channel),
    });
  };
  /**
   * ソロ（M17 段 6）：押してある・Q を押している間、スペクトルの面で選んだバンドの帯域だけを鳴らす（手元の値に付いて行く）。
   * 選びを外した・チルトにした・面を替えたら［ソロで聞く］を切る。
   */
  const syncSolo = () => {
    const s = useAudioStore.getState();
    const wanted = (s.soloOn || s.soloHeld) && s.face === 'spectrum' && s.eqBand !== null;
    // サイドチェーンはソロで聞かない（M18 段 5）
    const found = wanted ? eqTargetParams() : null;
    const target = found?.param === 'bands' ? found : null;
    const band = target && s.eqBand !== null ? target.params.bands[s.eqBand] : undefined;
    const solo = band ? soloBandOf(band) : null;
    player.setSolo(solo);
    if (
      s.soloOn &&
      (s.face !== 'spectrum' || s.eqBand === null || s.sidechainEdit !== null || (band && !solo))
    ) {
      useAudioStore.setState({ soloOn: false });
    }
  };
  const offAudio = useAudioStore.subscribe((s, before) => {
    controller.setOverlay(overlayOf(s));
    if (
      s.soloOn !== before.soloOn ||
      s.soloHeld !== before.soloHeld ||
      s.face !== before.face ||
      s.eqBand !== before.eqBand ||
      s.eqLocal !== before.eqLocal ||
      s.sidechainEdit !== before.sidechainEdit
    ) {
      syncSolo();
    }
    // 外して聞く（M17 段 6）：要求に試聴を載せる（すぐ要求する）
    if (s.bypass !== before.bypass) controller.setAudition(s.bypass);
    // 音量を合わせて聞く（M17 段 6）
    if (
      s.matchOn !== before.matchOn ||
      s.bypass !== before.bypass ||
      (s.matchOn && s.loudness !== before.loudness)
    ) {
      syncMatch(rt);
    }
    if (
      s.face !== before.face ||
      s.eqLocal !== before.eqLocal ||
      s.eqBand !== before.eqBand ||
      s.eqHover !== before.eqHover ||
      s.spectrum !== before.spectrum ||
      s.sidechainEdit !== before.sidechainEdit
    ) {
      refreshEq();
    }
    if (
      s.face !== before.face ||
      s.spectrum !== before.spectrum ||
      s.play.status !== before.play.status ||
      s.sidechainEdit !== before.sidechainEdit
    ) {
      syncSpectrum(true);
    } else if (
      s.face === 'spectrum' &&
      (s.cursor !== before.cursor || s.selection !== before.selection)
    ) {
      syncSpectrum(false);
    }
    // スペクトログラム（M17 段 8。細い波形のストリップを戻したあとで）
    if (
      s.face !== before.face ||
      s.spectrogram !== before.spectrogram ||
      s.spectroPort !== before.spectroPort ||
      s.play.status !== before.play.status ||
      (s.face === 'spectrogram' && s.cursor !== before.cursor)
    ) {
      syncSpectrogram();
    }
    if (
      s.face !== before.face ||
      s.play.status !== before.play.status ||
      s.cursor !== before.cursor ||
      s.sidechainEdit !== before.sidechainEdit
    ) {
      syncDynamics();
    }
  });
  // 選んだ操作・文書が変わったら、フェードのマーカーを出し直し、面の見るノードを決め直す。イコライザをポインタで選んだ・足した
  // ときは、波形からスペクトルへ替える（↑↓ でたどって通っただけでは替えない）
  const offEditor = useEditorStore.subscribe((now, before) => {
    // 手元のバンドの列：送った編集操作の結果が確定したらやめる（ドラッグの間は残す。途中の結果がたまたま同じ値でもやめない：
    // 続く編集操作が古い文書を土台にしないため。編集操作の番号がない（送れなかった）ときだけ文書と同じでやめる）
    const local = useAudioStore.getState().eqLocal;
    if (local && local.node !== null && !rt.dragging) {
      const acked = local.ticket !== null && now.acked >= local.ticket;
      const n = now.doc.nodes[local.node];
      const same =
        local.ticket === null &&
        JSON.stringify(readEqOf(n?.op, n?.params).bands) === JSON.stringify(local.bands);
      if (acked || same) useAudioStore.setState({ eqLocal: null });
    }
    // チケット付き帯域領域ローカルバッファ：ack 済み・削除済みノード分を解放する（M34a）
    const bandLocal = useAudioStore.getState().bandRegionsLocal;
    const bandIds = Object.keys(bandLocal);
    if (bandIds.length > 0) {
      let changed = false;
      const nextLocal: Record<number, { regions: BandEditRegion[]; ticket: number | null }> = {};
      for (const k of bandIds) {
        const nid = Number(k);
        const entry = bandLocal[nid];
        if (!entry) continue;
        const acked = entry.ticket !== null && now.acked >= entry.ticket;
        const missing = now.doc.nodes[nid] === undefined;
        if (acked || missing) {
          changed = true;
        } else {
          nextLocal[nid] = entry;
        }
      }
      if (changed) useAudioStore.setState({ bandRegionsLocal: nextLocal });
    }
    if (now.selected !== before.selected) {
      useAudioStore.setState({ bandChannelAuto: true });
    }
    // サイドチェーンを修正している：ほかのノードを選んだ・ノードが消えた（コンプレッサーでなくなった）らやめる（M18 段 5）
    const chain = useAudioStore.getState().sidechainEdit;
    if (
      chain !== null &&
      ((now.selected !== before.selected && now.selected !== chain) ||
        now.doc.nodes[chain]?.op !== 'audio.compress')
    ) {
      sealEq();
      useAudioStore.setState({ sidechainEdit: null, eqBand: null, eqLocal: null });
    }
    if (now.doc !== before.doc || now.selected !== before.selected) {
      refreshEq();
      syncSolo();
    }
    if (now.selected !== before.selected || now.doc !== before.doc) {
      syncDynamics();
      controller.setOverlay(overlayOf(useAudioStore.getState()));
      const chosenEq =
        now.selected !== before.selected &&
        now.selected !== null &&
        now.selectedBy !== 'key' &&
        now.doc.nodes[now.selected]?.op === 'audio.eq';
      if (chosenEq && useAudioStore.getState().face === 'wave') setAudioFace('spectrum');
      else syncSpectrum(true);
    }
  });
  const unsubscribe = () => {
    offAudio();
    offEditor();
    if (stillTimer !== null) clearTimeout(stillTimer);
  };
  const rt: AudioRuntime = {
    ctx,
    controller,
    spectrum,
    spectrogram,
    feed,
    player,
    patch: {},
    measuredFor: null,
    measuringFor: null,
    measuringAfter: 0,
    match: {
      levels: {},
      auditionNode: null,
      inputAsked: false,
      auditionAsked: null,
      gains: { source: 1, edited: 1 },
    },
    lastSentSeq: 0,
    lastView: null,
    dragging: false,
    autoTrimSeq: 0,
    unsubscribe,
  };
  current = rt;
  checkHook?.attach({
    player,
    controller,
    spectrum,
    spectrogram,
    session: () => ctx.session(),
  });
  return {
    begin() {
      const s = useAudioStore.getState();
      useAudioStore.setState(initialState(s));
    },
    initialViewport: (): EditAudioViewport => ({
      type: 'audio',
      visible: null,
      spans: [],
      interacting: false,
      focus: null,
      work: false,
    }),
    opened(o) {
      controller.setSession(o.session);
      spectrum.setSession(o.session);
      spectrogram.setSession(o.session);
      feed.setSession(o.session);
      const audio = o.source.audio;
      if (audio) {
        feed.setInput({ rate: audio.rate, channels: audio.channels, frames: audio.frames });
        controller.setShape({ rate: audio.rate, channels: audio.channels, frames: audio.frames });
      }
      useAudioStore.setState({ source: audio });
    },
    viewport: () => controller.viewport(),
    sent(req) {
      rt.lastSentSeq = req.seq;
      // バックグラウンドの要求のほか（編集操作・再生・表示の要求）が出たら、波形の面が要求の連鎖をやめる
      controller.noteSent(req.steps.length === 0 && isWorkRequest(req.viewport));
      checkHook?.sent?.(
        req.seq,
        req.steps.map((q) => q.step),
      );
    },
    onRejected() {
      // 切り詰める前の音声を表示する仮の値が拒否されたら、切り詰めをやめる
      const trim = useAudioStore.getState().trim;
      if (trim?.previewed && trim.bounds === null) {
        rt.patch.trim = null;
        rt.patch.tool = 'select';
      }
      // ドラッグの手元の値は捨てる（文書の値を出す）
      rt.patch.local = null;
      rt.patch.bandRegionsLocal = {};
    },
    applyView(view, info) {
      if (view.type !== 'audio') return;
      checkHook?.shown?.(info.seq, view);
      // ストリーミング求解の間の表示（ヘッドより古い。M17 段 3）：波形・PCM・再生は適用するが、手元の値・切り詰めの枠・計測の要求は
      // この表示から決めない（解き終えた表示で決める）
      const stale = view.solving !== null;
      const prev = rt.lastView;
      rt.lastView = view;
      const s = useAudioStore.getState();
      // ラウドネス（計測している間のバックグラウンド処理を、波形の面が再要求を決める前に決める）
      applyLoudness(rt, view, s.loudness, info);
      controller.applyView(view, isWorkRequest(info.viewport));
      spectrum.applyView(view);
      if (useAudioStore.getState().face === 'spectrum') {
        syncTarget();
        controller.setSpec(spectrum.specRequests());
      }
      // スペクトログラム（M17 段 8）：表示対象の形・レベル・ストアのタイルを受け、ラベルと左下の様子を替える
      spectrogram.applyView(view);
      syncSpectrogram();
      const spectroState: SpectroState | null = view.spectro
        ? {
            node: view.spectro.node,
            side: view.spectro.side,
            rate: view.spectro.rate,
            portChannels: view.spectro.portChannels,
            ...spectrogram.status(),
          }
        : null;
      if (JSON.stringify(spectroState) !== JSON.stringify(s.spectroState)) {
        rt.patch.spectroState = spectroState;
      }
      refreshEq();
      feed.setView(view, view.changed);
      // 外せない（ノードが消えた・外すと形が変わる）：外して聞くのをやめて通知する（M17 段 6）
      if (view.audition?.phase.type === 'unavailable' && s.bypass === view.audition.node) {
        rt.patch.bypass = null;
        notify(t.bypassUnavailable);
      }
      const summary = summarizeAudioView(view);
      rt.patch.view = summary;
      // 再生：形が変わったら（切り詰めの始まり・レート・チャンネル数）元を通して位置を写像して始め直し、ほかは変わった部分
      // だけ替える
      if (player.playing && player.source === 'edited' && prev) {
        if (
          prev.rate !== view.rate ||
          prev.frames !== view.frames ||
          prev.channels !== view.channels
        ) {
          restartAfterReshape(rt, prev, view);
        } else {
          // 鳴らす音が試聴の値なら、id が替わったときだけ全体を替える（M17 段 6）
          const change = playbackChange(prev, view);
          if (change) player.refresh(change);
        }
      }
      // 音量を合わせて聞く（M17 段 6）：鳴らす音の PCM と替えを決めたあとで利得を替える（先に替えると、前の音を新しい音の
      // 利得で置いてしまう）
      noteMatchLevels(rt, view);
      // カーソル・選択を新しい長さに収める
      if (s.cursor > view.frames) rt.patch.cursor = view.frames;
      if (s.selection && s.selection.end > view.frames) {
        const end = view.frames;
        rt.patch.selection = s.selection.start < end ? { start: s.selection.start, end } : null;
      }
      // タイムライン座標系（長さ・レート・sourceMap）が変わったら進行中の帯域選択をクリアする
      if (
        s.bandSelection !== null &&
        prev &&
        (prev.frames !== view.frames ||
          prev.rate !== view.rate ||
          JSON.stringify(prev.sourceMap) !== JSON.stringify(view.sourceMap))
      ) {
        rt.patch.bandSelection = null;
      }
      // モノラル出力時はドラフトチャンネルを `'all'` へ強制整列する
      if (view.channels <= 1 && s.bandEditDraft.channel !== 'all') {
        rt.patch.bandEditDraft = { ...s.bandEditDraft, channel: 'all' };
      }
      // 切り詰めの枠：その操作の入力（仮に無効にした結果）を表示し終えたら、その表示のマーカーと長さで枠を置く。外した表示
      // でも写像できなければ、枠を出さずに引数パネルで直すよう通知する（仮の値は結果を受け終えてから捨てる）
      const trim = s.trim;
      if (!stale && trim && trim.bounds === null && (!trim.previewed || info.provisional)) {
        const framed = trimFrameOf(trim, view.nodes, view.frames);
        if (framed) {
          rt.patch.trim = framed;
        } else {
          rt.patch.trim = null;
          rt.patch.tool = 'select';
          const node = trim.node;
          queueMicrotask(() => {
            if (live() === rt && node !== null) trimUnmappable(rt, node);
          });
        }
      }

      // ドラッグの手元の値は、仮でない結果が届いたらやめる（文書の値を出す。古い表示では残す）
      if (!stale && !info.provisional && !rt.dragging) rt.patch.local = null;
    },
    onFailed() {
      // 表示できなかった：前の表示のまま（バックグラウンドの要求の連鎖はやめる）
      controller.viewFailed();
    },
    settle() {
      const patch = rt.patch;
      rt.patch = {};
      if (Object.keys(patch).length > 0) useAudioStore.setState(patch);
      // ループの試聴は、結果で替わったループ点（と、手元の値をやめた文書の値）で鳴らす
      followLoop(rt);
    },
    beforeSteps() {
      if (useAudioStore.getState().trim) cancelTrim();
    },
    busy: () =>
      rt.dragging || useAudioStore.getState().autoTrimBusy || useAudioStore.getState().loopSnapBusy,
    newParams: (desc) => defaultParams(desc, null),
    dispose(closing) {
      checkHook?.detach?.(controller);
      unsubscribe();
      player.dispose();
      feed.dispose();
      controller.dispose();
      spectrum.dispose();
      spectrogram.dispose();
      if (current === rt) current = null;
      if (closing) {
        const s = useAudioStore.getState();
        useAudioStore.setState(initialState(s));
      }
    },
  };
}

/** 音声のアダプタの作り方（`editorKinds.ts` が開く API に渡す）。 */
export const AUDIO_ADAPTER: EditorAdapterFactory = {
  kind: 'audio',
  create: createAudioAdapter,
};

// ===== ラウドネス =====

/** 一時的なエラーのあと、計測するのを再要求するまで（ms）。 */
export const MEASURE_RETRY_MS = 1000;

/**
 * 出すラウドネス：確かな値（Ready・Failed）は替え、計測している間（Measuring）・計測していない（Idle）は最後に分かった値を
 * 残す（`loudnessFresh` を偽にして tertiary で出す。前の値がなければ Measuring を置いて「計測しています…」）。
 */
export function keepLastLoudness(
  known: EditLoudnessStateDto,
  incoming: EditLoudnessStateDto,
): EditLoudnessStateDto {
  if (incoming.type === 'ready' || incoming.type === 'failed') return incoming;
  if (known.type === 'ready') return known;
  return incoming.type === 'measuring' ? incoming : known;
}

/**
 * 表示の結果のラウドネスを適用する。今の出力の確かな値なら出し、計測している間（Measuring）は前の値を残して、計測が
 * 進むよう work: true で要求し続ける（長い音声は edit_view のバックグラウンド処理の区切りでだけ進む）。どちらもなければ、仮でない
 * 結果のときに edit_measure を要求する。計測していたはずの今の出力を表示が計測していない（Idle。Rust が途中の計測を捨てた）なら
 * 再要求する。
 */
function applyLoudness(
  rt: AudioRuntime,
  view: EditAudioView,
  known: EditLoudnessStateDto,
  info: { seq: number; provisional: boolean },
): void {
  const id = view.samplesId;
  const l = view.loudness;
  if ((l.type === 'ready' || l.type === 'failed') && l.samplesId === id) {
    rt.patch.loudness = l;
    rt.patch.loudnessFresh = true;
    rt.measuredFor = id;
    rt.measuringFor = null;
  } else if (l.type === 'measuring' && l.samplesId === id) {
    rt.patch.loudness = keepLastLoudness(known, l);
    rt.patch.loudnessFresh = false;
    rt.measuredFor = id;
    rt.measuringFor = id;
    rt.measuringAfter = Math.max(rt.measuringAfter, info.seq);
  } else if ((known.type === 'ready' || known.type === 'failed') && known.samplesId === id) {
    // 計測した値（edit_measure の応答）が今の出力のもの
    rt.patch.loudnessFresh = true;
    rt.measuringFor = null;
  } else {
    rt.patch.loudnessFresh = false;
    // ストリーミング求解の間の表示はヘッドより古いので、その出力の計測は要求しない（解き終えた表示で要求する）
    if (!info.provisional && view.solving === null) {
      // 計測していると分かったあとに要求した表示が、今の出力を計測していない：途中の計測を捨てたので再要求する
      if (l.type === 'idle' && rt.measuringFor === id && info.seq > rt.measuringAfter) {
        rt.measuringFor = null;
        rt.measuredFor = null;
      }
      if (rt.measuredFor !== id) {
        rt.measuredFor = id;
        void measure(rt, id);
      }
    }
  }
  rt.controller.setExtraWork(rt.measuringFor === id);
}

// ===== 音量を合わせて聞く（M17 段 6） =====

/** ラウドネスの状態の値（今の id のものでなければ undefined：前の値のまま。計測できなければ null）。 */
function loudnessOf(l: EditLoudnessStateDto | undefined, id: string): number | null | undefined {
  if (!l || (l.type !== 'ready' && l.type !== 'failed') || l.samplesId !== id) return undefined;
  if (l.type === 'failed') return null;
  const v = l.loudness.loudness;
  return v !== null && Number.isFinite(v) ? v : null;
}

/** 外した音を鳴らしているか（外して聞く音を配れて、表示の音と違う）。 */
function bypassing(view: EditAudioView | null): boolean {
  return (
    !!view &&
    view.audition?.phase.type === 'ready' &&
    view.auditionId !== view.samplesId &&
    useAudioStore.getState().bypass === view.audition.node
  );
}

/** 表示の結果から、役ごとの最後に分かったラウドネスを保持する（再計測している間は前の値のまま）。 */
function noteMatchLevels(rt: AudioRuntime, view: EditAudioView): void {
  const m = rt.match;
  const out = loudnessOf(view.loudness, view.samplesId);
  if (out !== undefined) m.levels.output = out;
  const input = view.inputLoudness;
  if (input.type === 'ready' || input.type === 'failed') {
    const v = loudnessOf(input, input.samplesId);
    if (v !== undefined) m.levels.input = v;
  }
  const a = view.audition;
  if ((a?.node ?? null) !== m.auditionNode) {
    // 外すノードが替わった・やめた：外した音の値は捨てる
    m.auditionNode = a?.node ?? null;
    m.levels.audition = undefined;
    m.auditionAsked = null;
  }
  if (a?.phase.type === 'ready') {
    const v =
      view.auditionId === view.samplesId
        ? m.levels.output
        : loudnessOf(a.loudness, view.auditionId);
    if (v !== undefined) m.levels.audition = v;
  }
  syncMatch(rt);
}

/**
 * 合わせる量を決めて再生に適用する（押してある間）。比べる音の計測がなければ要求する（元は初めて押したとき、外した音は外して
 * 聞いている間。編集操作の途中・仮の表示では要求しない）。
 */
function syncMatch(rt: AudioRuntime): void {
  const s = useAudioStore.getState();
  const view = rt.lastView;
  const m = rt.match;
  const on = s.matchOn;
  // 今の出力のラウドネス（右パネルと同じ：表示の結果か edit_measure の応答。再計測している間は前の値のまま）
  if (view) {
    const out = loudnessOf(s.loudness, view.samplesId);
    if (out !== undefined) m.levels.output = out;
  }
  if (on && view && !rt.dragging && view.solving === null) {
    const session = rt.ctx.session();
    if (session && !m.inputAsked && view.inputLoudness.type === 'idle') {
      m.inputAsked = true;
      void measureEdit(session, 'input')
        .then((state) => {
          if (live() !== rt) return;
          const v = loudnessOf(state, state.type === 'idle' ? '' : state.samplesId);
          if (v !== undefined) {
            m.levels.input = v;
            syncMatch(rt);
          }
        })
        .catch(() => {
          // 再要求できるようにする（次の表示の結果で）
          m.inputAsked = false;
        });
    }
    const a = view.audition;
    if (
      session &&
      bypassing(view) &&
      a?.loudness.type === 'idle' &&
      m.auditionAsked !== view.auditionId
    ) {
      const id = view.auditionId;
      m.auditionAsked = id;
      void measureEdit(session, 'audition')
        .then((state) => {
          if (live() !== rt) return;
          const v = loudnessOf(state, id);
          if (v !== undefined && m.auditionNode === a.node) {
            m.levels.audition = v;
            syncMatch(rt);
          }
        })
        .catch(() => {
          if (m.auditionAsked === id) m.auditionAsked = null;
        });
    }
  }
  const playingBypass = bypassing(view);
  const levels: MatchLevels = {
    input: m.levels.input ?? null,
    output: m.levels.output ?? null,
    audition: m.levels.audition ?? null,
  };
  const db = on ? matchGains(levels, playingBypass) : { source: 0, edited: 0 };
  const gains = { source: dbToGain(db.source), edited: dbToGain(db.edited) };
  const changed = gains.source !== m.gains.source || gains.edited !== m.gains.edited;
  m.gains = gains;
  if (changed) rt.player.relevel();
  // 比べる音：まだ分からない（計測している・計測を待っている）か、計測できない音があって 2 つそろわないか
  const needed = [m.levels.input, m.levels.output, ...(playingBypass ? [m.levels.audition] : [])];
  const pending = needed.some((v) => v === undefined);
  const measurable = needed.filter((v) => typeof v === 'number').length;
  const info = on
    ? {
        source: db.source,
        edited: db.edited,
        bypassing: playingBypass,
        pending,
        unmeasured: !pending && measurable < 2,
      }
    : null;
  const prev = s.matchInfo;
  if (JSON.stringify(prev) !== JSON.stringify(info)) useAudioStore.setState({ matchInfo: info });
}

/** 音量を合わせて聞く（M17 段 6）：押すたびに切り替える。 */
export function toggleLoudnessMatch(): void {
  useAudioStore.setState({ matchOn: !useAudioStore.getState().matchOn });
}

/** 一時的なエラーか（Busy：一括・保存が予算を使っている。IPC の外のエラー）。保持せずにあとで再要求する。 */
function transientMeasureError(error: unknown): boolean {
  return !isIpcError(error) || error.code === 'Busy';
}

/** 今の出力のラウドネスを計測する（同じ出力のうちに届いたものだけ出す）。 */
async function measure(rt: AudioRuntime, samplesId: string): Promise<void> {
  const session = rt.ctx.session();
  if (!session) return;
  const current = () => live() === rt && useAudioStore.getState().view?.samplesId === samplesId;
  try {
    const state = await measureEdit(session);
    if (!current() || state.type === 'idle' || state.samplesId !== samplesId) return;
    if (state.type === 'measuring') {
      // 長い音声：計測は edit_view { work: true } の区切りでだけ進むので、計測し終えるまで要求し続ける
      rt.measuringFor = samplesId;
      rt.measuringAfter = rt.lastSentSeq;
      rt.controller.setExtraWork(true);
      useAudioStore.setState({
        loudness: keepLastLoudness(useAudioStore.getState().loudness, state),
        loudnessFresh: false,
      });
      return;
    }
    rt.measuringFor = null;
    rt.controller.setExtraWork(false);
    useAudioStore.setState({ loudness: state, loudnessFresh: true });
  } catch (error) {
    if (!current()) return;
    if (transientMeasureError(error)) {
      // 確かな失敗として保持しない：次の仮でない結果か、少し待って再要求する
      rt.measuredFor = null;
      setTimeout(() => {
        if (!current() || rt.measuredFor !== null) return;
        rt.measuredFor = samplesId;
        void measure(rt, samplesId);
      }, MEASURE_RETRY_MS);
      return;
    }
    const message = isIpcError(error) ? error.message : String(error);
    useAudioStore.setState({
      loudness: { type: 'failed', samplesId, message },
      loudnessFresh: true,
    });
  }
}

// ===== 再生 =====

/** ほかの音を止める（プレーヤーは一時停止・試聴と効果音は止める）。 */
function silenceOthers(): void {
  const player = usePlayerStore.getState();
  if (player.active && player.snapshot.playing) playerController().pause();
  stopAudition();
  audioRuntime().sfx.stop();
}

/** 鳴らす（出力の位置で要求する。聞き比べの「元」なら写像する）。 */
function startPlayback(
  rt: AudioRuntime,
  o: { from: number; end?: number | null; loop?: FrameSpan | null; mode: AudioPlayState['mode'] },
): void {
  const s = useAudioStore.getState();
  const req = requestFor(s, s.ab, o);
  if (!req) {
    notify(t.abUnavailable);
    return;
  }
  silenceOthers();
  const out = rt.player.play(req);
  if (out === 'rateUnsupported') {
    notify(t.rateUnsupported(String(req.info.rate)));
    useAudioStore.setState({ play: IDLE_PLAY });
    return;
  }
  useAudioStore.setState({ play: { status: 'playing', mode: o.mode } });
}

/** 出力の区間の終わり（含まない位置）を鳴らす音の位置にする（元なら最後のフレームを写像して 1 足す）。 */
function toPlayEnd(s: AudioEditorState, ab: PlaySource, end: number): number | null {
  if (ab === 'edited') return end;
  const last = toPlayPos(s, ab, Math.max(0, end - 1));
  return last === null ? null : last + 1;
}

/** 出力のループの区間を鳴らす音の区間にする（写像できなければ null）。 */
function toPlayLoop(s: AudioEditorState, ab: PlaySource, loop: FrameSpan): FrameSpan | null {
  const a = toPlayPos(s, ab, loop.start);
  const b = toPlayEnd(s, ab, loop.end);
  return a === null || b === null ? null : { start: a, end: b };
}

/** 鳴らす要求（元なら位置・止める箇所・ループを写像する。写像できなければ null）。 */
function requestFor(
  s: AudioEditorState,
  ab: PlaySource,
  o: { from: number; end?: number | null; loop?: FrameSpan | null },
): PlayRequest | null {
  const info = ab === 'edited' ? outputInfo(s) : sourceInfo(s);
  if (!info) return null;
  const from = toPlayPos(s, ab, o.from);
  if (from === null) return null;
  const end = o.end == null ? null : toPlayEnd(s, ab, o.end);
  let loop: FrameSpan | null = null;
  if (o.loop) {
    loop = toPlayLoop(s, ab, o.loop);
    if (!loop) return null;
  }
  return { from, end, loop, source: ab, info };
}

/**
 * ループの試聴を表示のループ点に合わせる（時刻の欄・I/O・［選択をループにする］・⌘Z・引数パネル・マーカーのドラッグの取り消し・
 * 拒否された編集操作で替わったとき。結果を受け終えるたびと、マーカーのドラッグを終えたときに呼ぶ）。マーカーをドラッグしている間（手元の値が
 * ある間）は手元の値で鳴らすので何もしない。ループ点がなくなった・元へ写像できなければ止める。
 */
function followLoop(rt: AudioRuntime): void {
  const player = rt.player;
  if (!player.playing || !player.looping || rt.dragging) return;
  const s = useAudioStore.getState();
  if (s.local && 'loop' in s.local) return;
  // ストリーミング求解の間の表示（ヘッドより古い）のループ点には合わせない
  if (s.view?.solving != null) return;
  const loop = s.view?.loop ?? null;
  if (!loop || loop.end <= loop.start) {
    stopPlayback();
    return;
  }
  const mapped = toPlayLoop(s, player.source ?? 'edited', loop);
  if (!mapped) {
    stopPlayback();
    notify(t.abUnavailable);
    return;
  }
  player.setLoop(mapped);
}

/** ループの試聴を表示のループ点に合わせる（マーカーのドラッグを終えた・やめたとき。`followLoop`）。 */
export function followLoopAudition(): void {
  const rt = live();
  if (rt) followLoop(rt);
}

/**
 * 形が変わった（レート・長さ・チャンネル数）：元を通して位置を写像し、止めてから始め直す。写像できない・始め直せない（3 kHz
 * 未満など）なら止めて（始め直せなければ通知）、先読みの区間を外す。
 */
function restartAfterReshape(rt: AudioRuntime, prev: EditAudioView, view: EditAudioView): void {
  const pos = rt.player.position();
  const src = pos === null ? null : toSource(pos, prev.sourceMap);
  const next = src === null ? null : fromSource(src, view.sourceMap);
  const s = useAudioStore.getState();
  const halt = () => {
    rt.player.stop();
    rt.controller.setPlaybackSpans([]);
    rt.patch.play = IDLE_PLAY;
  };
  if (next === null || next >= view.frames) {
    halt();
    return;
  }
  const loop = s.play.mode === 'loop' ? (s.local?.loop ?? view.loop) : null;
  const end =
    s.play.mode === 'selection' && s.selection ? Math.min(view.frames, s.selection.end) : null;
  const out = rt.player.play({
    from: next,
    end,
    loop,
    source: 'edited',
    info: { rate: view.rate, channels: view.channels, frames: view.frames },
  });
  if (out !== 'playing') {
    // play が拒否するのはレートが鳴らせないときだけ（3〜384 kHz の外・コンテキストを作れない）
    halt();
    notify(t.rateUnsupported(String(view.rate)));
  }
}

/** 終わりまで鳴った（選択だけなら、カーソルは動かさない）。位置は鳴らしていた音 `source` で写像する。 */
function playEnded(pos: number, source: PlaySource): void {
  live()?.controller.setPlaybackSpans([]);
  const s = useAudioStore.getState();
  const out = toOutputPos(s, source, pos);
  useAudioStore.setState({
    play: IDLE_PLAY,
    ...(s.play.mode === 'cursor' && out !== null ? { cursor: out } : {}),
  });
}

/** 待っているチャンクを取れないので止まった（通知して、先読みの区間を外す）。 */
function playFailed(): void {
  live()?.controller.setPlaybackSpans([]);
  useAudioStore.setState({ play: IDLE_PLAY });
  notify(t.playFailed(t.pcmUnavailable));
}

/** 止める（止めた位置を新しいカーソルにする）。 */
export function stopPlayback(): void {
  const rt = live();
  if (!rt) return;
  const playing = rt.player.playing;
  const source = rt.player.source;
  const pos = rt.player.stop();
  rt.controller.setPlaybackSpans([]);
  const s = useAudioStore.getState();
  const out = pos === null || source === null ? null : toOutputPos(s, source, pos);
  useAudioStore.setState({
    play: IDLE_PLAY,
    ...(playing && out !== null && s.play.mode !== 'loop' ? { cursor: out } : {}),
  });
}

/** Space：鳴らす・止める（選択があれば選択だけ。カーソルが終わりにあれば先頭から）。 */
export function togglePlay(): void {
  if (isAudioEditBusy()) return;
  const rt = openedAudio();
  if (!rt) return;
  if (rt.player.playing) {
    stopPlayback();
    return;
  }
  const s = useAudioStore.getState();
  const frames = s.view?.frames ?? 0;
  if (frames <= 0) return;
  if (s.selection && s.selection.end > s.selection.start) {
    startPlayback(rt, { from: s.selection.start, end: s.selection.end, mode: 'selection' });
    return;
  }
  startPlayback(rt, { from: s.cursor >= frames ? 0 : s.cursor, mode: 'cursor' });
}

/** L：ループを試聴する・止める（ループ点がなければ通知する）。 */
export function toggleLoopAudition(): void {
  if (isAudioEditBusy()) return;
  const rt = openedAudio();
  if (!rt) return;
  if (rt.player.playing && rt.player.looping) {
    stopPlayback();
    return;
  }
  const s = useAudioStore.getState();
  const loop = s.local && 'loop' in s.local ? (s.local.loop ?? null) : (s.view?.loop ?? null);
  if (!loop || loop.end <= loop.start) {
    notify(t.noLoop);
    return;
  }
  const from = s.cursor >= loop.start && s.cursor < loop.end ? s.cursor : loop.start;
  startPlayback(rt, { from, loop, mode: 'loop' });
}

/** 先頭へ（鳴らしていれば先頭から鳴らし直す）。 */
export function playheadToStart(): void {
  if (isAudioEditBusy()) return;
  const rt = live();
  if (!rt) return;
  const s = useAudioStore.getState();
  useAudioStore.setState({ cursor: 0 });
  rt.controller.follow(0);
  if (rt.player.playing && s.play.mode === 'cursor') startPlayback(rt, { from: 0, mode: 'cursor' });
}

/** B：聞き比べの元・編集後を替える（鳴らしていれば、同じ位置で替える）。 */
export function toggleAB(): void {
  if (isAudioEditBusy()) return;
  const rt = openedAudio();
  if (!rt) return;
  const s = useAudioStore.getState();
  if (!s.view?.sourceMap || !s.source) {
    notify(t.abUnavailable);
    return;
  }
  const next: PlaySource = s.ab === 'edited' ? 'source' : 'edited';
  const cur = rt.player.source;
  if (!rt.player.playing || cur === null) {
    useAudioStore.setState({ ab: next });
    return;
  }
  // 鳴らしていれば、替えが成り立ったときだけ表示（ab）を替える。位置は替える時刻に鳴っている位置を写像する
  const info = next === 'edited' ? outputInfo(s) : sourceInfo(s);
  const loopOut = s.play.mode === 'loop' ? (s.local?.loop ?? s.view.loop) : null;
  const endOut = s.play.mode === 'selection' ? (s.selection?.end ?? null) : null;
  const loop = loopOut ? toPlayLoop(s, next, loopOut) : null;
  const end = endOut === null ? null : toPlayEnd(s, next, endOut);
  if (!info || (loopOut && !loop) || (endOut !== null && end === null)) {
    notify(t.abUnavailable);
    return;
  }
  const result = rt.player.switchTo({
    source: next,
    info,
    end,
    loop,
    map: (pos) => {
      const now = useAudioStore.getState();
      const out = toOutputPos(now, cur, pos);
      return out === null ? null : toPlayPos(now, next, out);
    },
  });
  switch (result) {
    case 'playing':
      useAudioStore.setState({ ab: next });
      return;
    case 'unmappable':
      notify(t.abUnavailable);
      return;
    default:
      // 始め直せなかった（止まった）
      rt.controller.setPlaybackSpans([]);
      notify(t.rateUnsupported(String(info.rate)));
      useAudioStore.setState({ play: IDLE_PLAY });
  }
}

// プレーヤーが鳴り始めたら止める（鳴らし始めるときにプレーヤーを一時停止するのと対にする）
usePlayerStore.subscribe((now, before) => {
  const playing = now.active && now.snapshot.playing;
  const was = before.active && before.snapshot.playing;
  if (playing && !was && live()?.player.playing) stopPlayback();
});

// ===== カーソル・選択 =====

/** 出力の長さ。 */
function totalFrames(): number {
  return useAudioStore.getState().view?.frames ?? 0;
}

/** カーソルを置く（全体の中の整数）。 */
export function setCursor(frame: number): void {
  const f = Math.min(totalFrames(), Math.max(0, Math.round(frame)));
  if (useAudioStore.getState().cursor !== f) useAudioStore.setState({ cursor: f });
}

/** カーソルを `seconds` 秒動かす（← →）。 */
export function nudgeCursor(seconds: number): void {
  const s = useAudioStore.getState();
  const rate = s.view?.rate ?? 0;
  if (rate <= 0) return;
  setCursor(s.cursor + seconds * rate);
  live()?.controller.follow(useAudioStore.getState().cursor);
}

/** カーソルを先頭・末尾へ（Home・End）。 */
export function cursorToEdge(end: boolean): void {
  setCursor(end ? totalFrames() : 0);
  live()?.controller.follow(Math.max(0, useAudioStore.getState().cursor - 1));
}

let loopIntentCounter = 0;

/** ループ探索の意図（選択・ループ・ドラッグ）が変わったときに世代を進める（M34b）。 */
export function bumpLoopIntent(): void {
  loopIntentCounter++;
}

/** 現在のループ意図世代。 */
export function loopIntentGen(): number {
  return loopIntentCounter;
}

/** 選択を替える（空・逆なら外す）。 */
export function setSelection(span: FrameSpan | null): void {
  const total = totalFrames();
  const next =
    span && span.end > span.start
      ? { start: Math.max(0, Math.round(span.start)), end: Math.min(total, Math.round(span.end)) }
      : null;
  const now = useAudioStore.getState().selection;
  if (now === next || (now && next && now.start === next.start && now.end === next.end)) return;
  bumpLoopIntent();
  useAudioStore.setState({ selection: next && next.end > next.start ? next : null });
}

/** ⌘A：すべてを選ぶ（開いていなければ false）。 */
export function selectAllAudio(): boolean {
  if (!live() || totalFrames() <= 0) return false;
  setSelection({ start: 0, end: totalFrames() });
  return true;
}

/** 選択を外す（外したら true）。 */
export function clearSelection(): boolean {
  if (!useAudioStore.getState().selection) return false;
  useAudioStore.setState({ selection: null });
  return true;
}

// ===== 表示 =====

export function audioFit(): void {
  live()?.controller.fit();
}

export function audioZoom(dir: number): void {
  live()?.controller.zoomStep(dir);
}

/** ドラッグの途中か（取り消しを止める・波形のレベルを修正しない）。 */
export function setAudioDragging(on: boolean): void {
  const rt = live();
  if (!rt) return;
  if (on) bumpLoopIntent();
  rt.dragging = on;
  rt.controller.setInteracting(on);
  rt.spectrum.setInteracting(on);
}

/** ドラッグの途中の手元の値。 */
export function setAudioLocal(local: AudioLocal | null): void {
  const prev = useAudioStore.getState().local;
  const prevLoop = prev && 'loop' in prev ? prev.loop : undefined;
  const nextLoop = local && 'loop' in local ? local.loop : undefined;
  if (
    prevLoop !== nextLoop &&
    (!prevLoop || !nextLoop || prevLoop.start !== nextLoop.start || prevLoop.end !== nextLoop.end)
  ) {
    bumpLoopIntent();
  }
  useAudioStore.setState({ local });
}

// ===== 切り詰め（状態の片付けだけ。流れは audioTools.ts） =====

/** 切り詰めを終える（仮の値を捨て、ツールを選択に戻す）。`steps` があれば続けて送る。 */
export function endTrim(
  steps: Parameters<EditorAdapterContext['send']>[0] = [],
  selectCreated = false,
): void {
  const trim = useAudioStore.getState().trim;
  if (!trim) return;
  const tool = useAudioStore.getState().tool;
  useAudioStore.setState({ trim: null, tool: tool === 'trim' ? 'select' : tool });
  const all = [...(trim.previewed ? [{ step: { type: 'cancelPreview' as const } }] : []), ...steps];
  if (all.length > 0) live()?.ctx.send(all, { selectCreated });
}

/** 切り詰めをやめる（esc・ほかのツール・ほかの編集操作）。 */
export function cancelTrim(): void {
  endTrim();
}

/** 仮に外した表示でも写像できない：仮の値を捨て、その操作を選んで引数パネルで直すよう通知する。 */
function trimUnmappable(rt: AudioRuntime, node: number): void {
  rt.ctx.send([{ step: { type: 'cancelPreview' } }]);
  useEditorStore.setState({ selected: node, panel: 'ops' });
  notify(t.trimUseParams);
}

/** 結果の外で状態に足す（ツールの流れ）。 */
export function patchAudio(patch: Partial<AudioEditorState>): void {
  const rt = live();
  if (rt) patchState(rt, patch, true);
}

/** 削ったフレーム数を短い日本語の時間表記へ整える（i18n 経由）。 */
function formatTrimmedDuration(frames: number, rate: number): string {
  if (frames <= 0 || rate <= 0) return t.autoTrimLessThan1Ms;
  const exactMs = (frames * 1000) / rate;
  if (exactMs < 1) return t.autoTrimLessThan1Ms;
  const ms = Math.round(exactMs);
  if (ms >= 1000) return t.autoTrimSeconds((ms / 1000).toFixed(2));
  return t.autoTrimMillis(ms);
}

/**
 * 1 クリック無音自動トリム（M27 段 3）：現在の出力へストリームの `audio.silence` v1 を流し、
 * 前後の無音を `Dim::Exact` な `audio.trim` 1 操作として確定する。
 *
 * - `mlBusy`（エディタ全体排他ゲート）を `whenEditorSettled()` の前から完了まで保持し、
 *   走査中の ⌘Z・⌘S・他操作との競合と `applyExternalResult` の先取り ack を防ぐ。
 * - 単調増加トークン `rt.autoTrimSeq` と `live() === rt` でガードし、セッション切替後の
 *   遅延完了が新しいセッションのビジー状態を解除しないようにする。
 */
export async function autoTrimSilence(
  options: EditAudioAutoTrimSilenceRequestDto | null = null,
): Promise<EditAudioAutoTrimSilenceOutcomeDto | null> {
  const rt = openedAudio();
  if (!rt || rt.dragging) return null;
  const audioState = useAudioStore.getState();
  if (audioState.autoTrimBusy) return null;
  const edState = useEditorStore.getState();
  if (
    edState.phase !== 'open' ||
    edState.kind !== 'audio' ||
    edState.status?.saving != null ||
    edState.status?.needsReopen ||
    edState.status?.provisional ||
    edState.mlBusy
  ) {
    return null;
  }
  if (!audioState.view || audioState.view.frames <= 0 || audioState.view.solving !== null) {
    return null;
  }
  // 切り詰め枠が開いていれば排他ゲートを立てる前にキャンセルステップを送っておく
  if (audioState.trim) cancelTrim();
  stopPlayback();
  if (live() !== rt) return null;

  let seq = 0;
  try {
    seq = ++rt.autoTrimSeq;
    useAudioStore.setState({ autoTrimBusy: true });
    rt.ctx.setMlBusy(true);

    await whenEditorSettled();
    if (live() !== rt || rt.autoTrimSeq !== seq) return null;
    const session = rt.ctx.session();
    const afterEd = useEditorStore.getState();
    const afterAudio = useAudioStore.getState();
    if (
      !session ||
      afterEd.phase !== 'open' ||
      afterEd.kind !== 'audio' ||
      afterEd.status?.saving != null ||
      afterEd.status?.needsReopen ||
      afterEd.status?.provisional ||
      !afterAudio.view ||
      afterAudio.view.frames <= 0 ||
      afterAudio.view.solving !== null
    ) {
      return null;
    }
    const vp = rt.controller.viewport();
    const outcome = await autoTrimAudioSilenceEdit(session, vp, options);
    if (live() !== rt || rt.autoTrimSeq !== seq) return null;
    if (outcome.type === 'applied') {
      rt.ctx.applyExternalResult(outcome.result, vp, { selectCreated: true });
      useAudioStore.setState({ selection: null, cursor: 0 });
      notify(t.autoTrimApplied(formatTrimmedDuration(outcome.trimmedFrames, outcome.rate)));
    } else if (outcome.type === 'allSilent') {
      applyEditorStatus(outcome.status, null);
      for (const msg of outcome.notices) notify(msg);
      notify(t.autoTrimAllSilent);
    } else {
      applyEditorStatus(outcome.status, null);
      for (const msg of outcome.notices) notify(msg);
      notify(t.autoTrimNoChange);
    }
    return outcome;
  } catch (error) {
    if (live() !== rt || rt.autoTrimSeq !== seq) return null;
    notify(t.autoTrimFailed(isIpcError(error) ? error.message : String(error)));
    return null;
  } finally {
    if (seq !== 0 && live() === rt && rt.autoTrimSeq === seq) {
      if (useAudioStore.getState().autoTrimBusy) {
        useAudioStore.setState({ autoTrimBusy: false });
      }
      rt.ctx.setMlBusy(false);
    }
  }
}
