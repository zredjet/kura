/**
 * スペクトログラムの面の描画側（M17 段 8。React の外。docs/design.md「スペクトログラム」、docs/editing.md §18.4、ADR-240）。
 *
 * - 波形の面（WaveController）の下に敷く canvas に、時間 × 周波数のタイルを描く。時間の窓・レーンの割り付け・描く領域は波形の
 *   面から受け（`setGeometry`）、目盛り・全体図・選択・マーカー・再生位置は波形の面が上に描く。
 * - 要求（`request`）：見るポート（出力か、ノードの前・後）・チャンネルの選び方・面の幅（CSS px）・作り始め位置（再生位置か
 *   カーソル）。レベルは Rust が選び、表示の結果の `spectro` で返る（`level`・`perColumn`・`ready`）。
 * - タイル：`/edit/{s}/spec/{key}/{ch}/{level}/{tile}`。今のレベルの、見えている部分の `ready` に入ったタイルだけを取り（同時に
 *   `MAX_LOADS` 本まで）、色の表（`spectroLut.ts`）で塗って ImageBitmap にし、手元の表（`SpectroBitmapCache`。上限を超えたら
 *   長く使っていないものから `close()`）に持つ。404 はストアから追い出されたので、表示を再要求して次の結果まで待つ。
 * - 描く：レーンごとに、タイルの列（1 列 f·hop サンプル。中心 ± hop/2）をポートの写像（`map`。下流の resample・trim）で出力の
 *   フレームへ写像し、写像の区分ごとに `drawImage` で伸ばす。今のレベルのタイルがない部分は、同じキーのほかのレベル（粗いレベルから、1 段階細かい
 *   レベルまで）で埋める。キーが替わった（編集した）ら、新しいキーの今のレベルが見えている部分でそろうまで、前に描けていたキーの画像を、そのキーの
 *   写像で下に描く（レート・帯域・チャンネルが違えば捨てる）。描き直しは rAF に 1 回。
 * - 下限・色を替えたら、手元のタイルを塗り直す（Rust のタイルは作り直さない）。塗り直すまでは前の色で描く。
 */

import type {
  EditAudioNodeDto,
  EditAudioView,
  EditSpecChannelDto,
  EditSpecSideDto,
  EditSpectroChannelsDto,
  EditSpectroDto,
  EditSpectroRequestDto,
} from '../../../ipc/edit';
import { editSpecUrl } from '../../../ipc/media';
import { FailureMarks } from './pcmChunks';
import {
  DEFAULT_SPECTRO_FLOOR,
  DEFAULT_SPECTRO_STOPS,
  type Rgba,
  type SpectroFloor,
  buildSpectroLut,
  paintSpecTile,
} from './spectroLut';
import {
  SPEC_CHUNK_FRAMES,
  type SpecTile,
  levelCount,
  levelFrames,
  parseEditSpecTile,
} from './specTiles';
import {
  type FetchBytes,
  type WaveScheduler,
  WaveHttpError,
  fetchBytes,
  realScheduler,
} from './waveController';
import { type WaveWindow, frameToX } from './waveMath';

/** 表示の設定（表示だけ。文書に入らない）。 */
export interface SpectroSettings {
  channels: EditSpectroChannelsDto;
  floor: SpectroFloor;
}

export const DEFAULT_SPECTRO_SETTINGS: SpectroSettings = {
  channels: { type: 'split' },
  floor: DEFAULT_SPECTRO_FLOOR,
};

/** 見るポート（null のノードは文書の出力）。 */
export interface SpectroPort {
  node: number | null;
  side: EditSpecSideDto;
}

export const OUTPUT_PORT: SpectroPort = { node: null, side: 'output' };

/** 表示対象が文書にあるか（ノードが消えた・外したら出力に戻す。表示対象のラベルとメニューは有効なノードだけを並べる）。 */
export function usablePort(port: SpectroPort, nodes: readonly EditAudioNodeDto[]): SpectroPort {
  if (port.node === null) return OUTPUT_PORT;
  return nodes.some((n) => n.id === port.node && n.enabled) ? port : OUTPUT_PORT;
}

/**
 * 応答のチャンネル（`channels`）が、チャンネルの選び方 `sel` への応答か（分けるならポートのチャンネルの番号の並び、1 つならその
 * チャンネルか、選べなければ空）。選び方を替えた直後に届いた古い応答を適用しないため。
 */
export function answersChannels(
  sel: EditSpectroChannelsDto,
  info: Pick<EditSpectroDto, 'channels' | 'portChannels'>,
): boolean {
  if (sel.type === 'split') {
    return (
      info.channels.length === info.portChannels &&
      info.channels.every((c, i) => c.type === 'index' && c.index === i)
    );
  }
  const [only, ...rest] = info.channels;
  if (!only) return true;
  const want = sel.channel;
  return (
    rest.length === 0 &&
    only.type === want.type &&
    (only.type !== 'index' || (want.type === 'index' && only.index === want.index))
  );
}

/** 描く領域と時間の窓（波形の面から。CSS px）。 */
export interface SpectroGeometry {
  inner: { x: number; y: number; w: number; h: number };
  /** チャンネルのレーン（描く領域の中の y と高さ）。 */
  lanes: readonly { y: number; h: number }[];
  window: WaveWindow;
}

/** 描けるもの（ImageBitmap。テストではダミー）。 */
export interface SpectroBitmap {
  width: number;
  height: number;
  close?(): void;
}

/** 1 枚のタイルの描き方（ビットマップの列の範囲 → 面の x の範囲。y はレーン）。 */
export interface SpectroDraw {
  bitmap: SpectroBitmap;
  sx: number;
  sw: number;
  sh: number;
  dx: number;
  dw: number;
  lane: number;
}

/** 1 回の描画の内容。 */
export interface SpectroScene {
  width: number;
  height: number;
  dpr: number;
  inner: SpectroGeometry['inner'];
  lanes: SpectroGeometry['lanes'];
  /** レベルの地（`--spectro-0`）。 */
  background: string;
  draws: SpectroDraw[];
}

export type PaintSpectrogram = (canvas: HTMLCanvasElement, scene: SpectroScene) => void;

/** 作っている様子（左下の「作っています… n%」）。 */
export interface SpectroStatus {
  building: boolean;
  percent: number;
}

export interface SpectrogramOptions {
  fetch?: FetchBytes;
  scheduler?: WaveScheduler;
  now?(): number;
  /** 塗った画素を描けるものにする（既定は `createImageBitmap`）。 */
  makeBitmap?(pixels: Uint8ClampedArray<ArrayBuffer>, w: number, h: number): Promise<SpectroBitmap>;
  paint?: PaintSpectrogram;
  /** 手元に持つ量（バイト。塗った画素 ＋ タイル）。 */
  maxBytes?: number;
  /** タイルがストアから消えていた：表示を再要求する（同じビューポートでも送る）。 */
  onStale?(): void;
  /** 要求（ポート・チャンネル・幅・作り始め位置）が変わった：表示を再要求する。 */
  onRequest?(): void;
  /** 選べなくなったものを戻した（ノードが消えた・チャンネルを選べない）。 */
  onFallback?(what: 'port' | 'channels'): void;
}

/** 同時に取るタイルの数。 */
export const MAX_LOADS = 6;
/** 手元に持つ量の既定（バイト）。 */
export const SPECTRO_CACHE_BYTES = 64 * 1024 * 1024;

/** チャンネルの綴り（手元のキー）。 */
function chanKey(c: EditSpecChannelDto): string {
  return c.type === 'index' ? String(c.index) : c.type;
}

/** 1 チャンクの STFT のフレームの数。 */
function perChunk(info: Pick<EditSpectroDto, 'hop'>): number {
  return SPEC_CHUNK_FRAMES / Math.max(1, info.hop);
}

/** ポートのレベル `level` のタイルの数。 */
export function tileCount(info: Pick<EditSpectroDto, 'hop' | 'frames'>, level: number): number {
  const f = levelFrames(perChunk(info), level);
  if (f === null) return 0;
  return Math.ceil(Math.ceil(info.frames / SPEC_CHUNK_FRAMES) / f);
}

/**
 * レベル `level` のタイル `t` が覆うポートのサンプルの区間（列 c は STFT のフレーム [first + c·f, first + (c+1)·f) で、フレーム j は
 * 中心 j·hop ± hop/2）と列の数。
 */
export function tileSamples(
  info: Pick<EditSpectroDto, 'hop' | 'frames'>,
  level: number,
  t: number,
): { start: number; columnSamples: number; columns: number } | null {
  const per = perChunk(info);
  const f = levelFrames(per, level);
  if (f === null || t < 0) return null;
  const totalFrames = Math.ceil(info.frames / Math.max(1, info.hop));
  const first = t * f * per;
  if (first >= totalFrames) return null;
  const frames = Math.min(per * f, totalFrames - first);
  return {
    start: first * info.hop - info.hop / 2,
    columnSamples: f * info.hop,
    columns: Math.ceil(frames / f),
  };
}

/** 出力のフレームの区間をポートのサンプルの区間の列に写像する（写像の区分ごと）。 */
export function outToPort(
  info: Pick<EditSpectroDto, 'map'>,
  start: number,
  end: number,
): [number, number][] {
  const out: [number, number][] = [];
  for (const p of info.map) {
    const a = Math.max(start, p.outStart);
    const b = Math.min(end, p.outEnd);
    if (a >= b) continue;
    const k = p.inRate / Math.max(1, p.outRate);
    out.push([p.inStart + (a - p.outStart) * k, p.inStart + (b - p.outStart) * k]);
  }
  return out;
}

/**
 * 時間の窓に掛かるレベル `level` のタイルの番号（重ねずに昇順）。タイル t はサンプル [t·S − hop/2, (t+1)·S − hop/2)（S は f_l チャンク）。
 */
export function visibleTiles(info: EditSpectroDto, level: number, w: WaveWindow): number[] {
  const f = levelFrames(perChunk(info), level);
  const count = tileCount(info, level);
  if (f === null || count === 0) return [];
  const span = f * SPEC_CHUNK_FRAMES;
  const half = info.hop / 2;
  const set = new Set<number>();
  for (const [a, b] of outToPort(info, w.start, w.start + w.span)) {
    if (!(b > a)) continue;
    const t0 = Math.max(0, Math.floor((a + half) / span));
    const t1 = Math.min(count, Math.floor((b - 1 + half) / span) + 1);
    for (let t = t0; t < t1; t++) set.add(t);
  }
  return [...set].sort((x, y) => x - y);
}

/**
 * タイル 1 枚の描き方（写像の区分ごと）：タイルのサンプルの区間を区分のポートの区間で切り、ビットマップの列の範囲 `sx`・`sw` と、
 * 出力のフレームを x（描く領域の中の CSS px）にした `dx`・`dw`。
 */
export function placeTile(
  info: EditSpectroDto,
  level: number,
  t: number,
  w: WaveWindow,
  width: number,
): { sx: number; sw: number; dx: number; dw: number }[] {
  const ts = tileSamples(info, level, t);
  if (!ts) return [];
  const end = ts.start + ts.columns * ts.columnSamples;
  const out: { sx: number; sw: number; dx: number; dw: number }[] = [];
  for (const p of info.map) {
    const k = p.inRate / Math.max(1, p.outRate);
    const inEnd = p.inStart + (p.outEnd - p.outStart) * k;
    const a = Math.max(ts.start, p.inStart, 0);
    const b = Math.min(end, inEnd, info.frames);
    if (a >= b) continue;
    const oa = p.outStart + (a - p.inStart) / k;
    const ob = p.outStart + (b - p.inStart) / k;
    const xa = frameToX(oa, w, width);
    const xb = frameToX(ob, w, width);
    if (xb < 0 || xa > width) continue;
    out.push({
      sx: (a - ts.start) / ts.columnSamples,
      sw: (b - a) / ts.columnSamples,
      dx: xa,
      dw: xb - xa,
    });
  }
  return out;
}

/** ストアにあるタイルの区間に、タイル `t` が入るか。 */
function isReady(ready: readonly { start: number; end: number }[], t: number): boolean {
  return ready.some((r) => r.start <= t && t < r.end);
}

/** 前のキーの画像を下に描けるか（レート・帯域・チャンネルが同じ）。 */
function compatible(a: EditSpectroDto, b: EditSpectroDto): boolean {
  return (
    a.rate === b.rate &&
    a.bands === b.bands &&
    a.hop === b.hop &&
    JSON.stringify(a.channels) === JSON.stringify(b.channels)
  );
}

interface Entry {
  tile: SpecTile;
  bitmap: SpectroBitmap;
  /** 塗った色の表のバージョン。 */
  lut: number;
  bytes: number;
}

/** 手元のタイルと塗った画像の表（長く使っていないものから `close()` して捨てる）。 */
export class SpectroBitmapCache {
  private readonly entries = new Map<string, Entry>();
  private used = 0;

  constructor(private readonly maxBytes = SPECTRO_CACHE_BYTES) {}

  static key(key: string, channel: EditSpecChannelDto, level: number, t: number): string {
    return `${key}/${chanKey(channel)}/${level}/${t}`;
  }

  get bytes(): number {
    return this.used;
  }

  get size(): number {
    return this.entries.size;
  }

  /** 引く（使ったものを後ろへ）。 */
  get(k: string): Entry | undefined {
    const e = this.entries.get(k);
    if (!e) return undefined;
    this.entries.delete(k);
    this.entries.set(k, e);
    return e;
  }

  /** 使った順を変えずに見る。 */
  peek(k: string): Entry | undefined {
    return this.entries.get(k);
  }

  put(k: string, tile: SpecTile, bitmap: SpectroBitmap, lut: number): void {
    const old = this.entries.get(k);
    if (old) {
      this.entries.delete(k);
      this.used -= old.bytes;
      if (old.bitmap !== bitmap) old.bitmap.close?.();
    }
    const bytes = tile.data.byteLength + bitmap.width * bitmap.height * 4;
    this.entries.set(k, { tile, bitmap, lut, bytes });
    this.used += bytes;
    for (const [oldKey, e] of this.entries) {
      if (this.used <= this.maxBytes || oldKey === k) break;
      this.entries.delete(oldKey);
      this.used -= e.bytes;
      e.bitmap.close?.();
    }
  }

  clear(): void {
    for (const e of this.entries.values()) e.bitmap.close?.();
    this.entries.clear();
    this.used = 0;
  }
}

/** 本物の描けるもの（ImageBitmap）。 */
function realBitmap(
  pixels: Uint8ClampedArray<ArrayBuffer>,
  w: number,
  h: number,
): Promise<SpectroBitmap> {
  return createImageBitmap(new ImageData(pixels, w, h));
}

/** 本物の描き方（canvas の 2D）。 */
export const paintSpectrogram: PaintSpectrogram = (canvas, scene) => {
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, canvas.width, canvas.height);
  ctx.setTransform(scene.dpr, 0, 0, scene.dpr, 0, 0);
  const { inner } = scene;
  ctx.imageSmoothingEnabled = true;
  scene.lanes.forEach((lane, i) => {
    const y = inner.y + lane.y;
    ctx.save();
    ctx.beginPath();
    ctx.rect(inner.x, y, inner.w, lane.h);
    ctx.clip();
    ctx.fillStyle = scene.background;
    ctx.fillRect(inner.x, y, inner.w, lane.h);
    for (const d of scene.draws) {
      if (d.lane !== i || !(d.dw > 0) || !(d.sw > 0)) continue;
      ctx.drawImage(
        d.bitmap as CanvasImageSource,
        d.sx,
        0,
        d.sw,
        d.sh,
        inner.x + d.dx,
        y,
        d.dw,
        lane.h,
      );
    }
    ctx.restore();
  });
};

export class SpectrogramController {
  private canvas: HTMLCanvasElement | null = null;
  private size = { w: 0, h: 0 };
  private dpr = 1;
  private geometry: SpectroGeometry = {
    inner: { x: 0, y: 0, w: 0, h: 0 },
    lanes: [],
    window: { start: 0, span: 0 },
  };
  private session: string | null = null;
  private port: SpectroPort = OUTPUT_PORT;
  private settings: SpectroSettings = DEFAULT_SPECTRO_SETTINGS;
  private anchor: number | null = null;
  /** 今の状態と、下に描く前のキーの状態。 */
  private info: EditSpectroDto | null = null;
  private prev: EditSpectroDto | null = null;
  /** 今のキーで 1 枚でも描けたか（キーが替わったとき、前の画像として残すか）。 */
  private drewCurrent = false;
  private stops: readonly Rgba[] = DEFAULT_SPECTRO_STOPS;
  background = 'black';
  private lut: Uint32Array;
  private lutVersion = 0;
  private readonly cache: SpectroBitmapCache;
  private readonly loading = new Set<string>();
  private readonly painting = new Set<string>();
  /** 404 のあと、次の表示の結果まで取らないタイル。 */
  private readonly waitingView = new Set<string>();
  private readonly failed: FailureMarks;
  private readonly fetch: FetchBytes;
  private readonly scheduler: WaveScheduler;
  private readonly makeBitmap: NonNullable<SpectrogramOptions['makeBitmap']>;
  private frameId: number | null = null;
  private disposed = false;
  /** 自己点検（`VITE_KURA_CHECK`）：描く時間・タイル 1 枚を塗る時間（ms）・取ったタイル。 */
  renderProbe: ((ms: number, draws: number) => void) | null = null;
  paintProbe: ((ms: number) => void) | null = null;
  fetchProbe: ((url: string) => void) | null = null;

  constructor(private readonly options: SpectrogramOptions = {}) {
    this.fetch = options.fetch ?? fetchBytes;
    this.scheduler = options.scheduler ?? realScheduler;
    this.makeBitmap = options.makeBitmap ?? realBitmap;
    this.cache = new SpectroBitmapCache(options.maxBytes);
    this.failed = new FailureMarks(options.now ?? (() => performance.now()));
    this.lut = buildSpectroLut(this.stops, this.settings.floor);
  }

  // ===== つなぐ =====

  attach(canvas: HTMLCanvasElement): void {
    this.canvas = canvas;
    this.invalidate();
  }

  detach(): void {
    this.canvas = null;
  }

  resize(w: number, h: number, dpr: number): void {
    this.size = { w, h };
    this.dpr = dpr > 0 ? dpr : 1;
    this.invalidate();
  }

  dispose(): void {
    this.disposed = true;
    if (this.frameId !== null) this.scheduler.cancelFrame(this.frameId);
    this.frameId = null;
    this.cache.clear();
  }

  // ===== 入力 =====

  setSession(session: string | null): void {
    if (this.session === session) return;
    this.session = session;
    this.cache.clear();
    this.loading.clear();
    this.waitingView.clear();
    this.failed.clear();
    this.info = null;
    this.prev = null;
    this.port = OUTPUT_PORT;
    this.invalidate();
  }

  /** 見るポート（変われば再要求する。前の画像は残さない）。 */
  setPort(port: SpectroPort): void {
    if (this.port.node === port.node && this.port.side === port.side) return;
    this.port = port;
    this.info = null;
    this.prev = null;
    this.options.onRequest?.();
    this.invalidate();
  }

  get currentPort(): SpectroPort {
    return this.port;
  }

  setSettings(settings: SpectroSettings): void {
    const prev = this.settings;
    this.settings = settings;
    if (JSON.stringify(prev.channels) !== JSON.stringify(settings.channels)) {
      this.info = null;
      this.prev = null;
      this.options.onRequest?.();
    }
    if (prev.floor !== settings.floor) this.relut();
    this.invalidate();
  }

  get currentSettings(): SpectroSettings {
    return this.settings;
  }

  /** 色のレベル（`--spectro-0`〜`4` を読んだもの）とレーンの地。 */
  setColors(stops: readonly Rgba[], background: string): void {
    // 面を開き直しただけ（同じ色）なら塗り直さない
    if (background === this.background && JSON.stringify(stops) === JSON.stringify(this.stops)) {
      return;
    }
    this.stops = stops;
    this.background = background;
    this.relut();
    this.invalidate();
  }

  /** 時間の窓と割り付け（波形の面が変わるたび）。幅が変われば再要求する。 */
  setGeometry(g: SpectroGeometry): void {
    const widthChanged = Math.round(g.inner.w) !== Math.round(this.geometry.inner.w);
    this.geometry = g;
    if (widthChanged) this.options.onRequest?.();
    this.pump();
    this.invalidate();
  }

  /**
   * 作り始め位置（再生位置か、止まっていればカーソル。出力のフレーム）。チャンクの先頭に丸める（Rust はチャンクでしか使わない。
   * 再生中に位置が進むたびに要求が替わり、表示の要求が出続けないように）。
   */
  setAnchor(frame: number | null): void {
    this.anchor =
      frame === null
        ? null
        : Math.floor(Math.max(0, frame) / SPEC_CHUNK_FRAMES) * SPEC_CHUNK_FRAMES;
  }

  /** 表示の要求の `spectro`。 */
  request(): EditSpectroRequestDto {
    return {
      node: this.port.node,
      side: this.port.node === null ? 'output' : this.port.side,
      channels: this.settings.channels,
      width: Math.max(1, Math.round(this.geometry.inner.w)),
      anchor: this.anchor,
    };
  }

  /** 今の状態（レベルの数を決める。なければ null）。 */
  get state(): EditSpectroDto | null {
    return this.info;
  }

  /** 作っている様子。 */
  status(): SpectroStatus {
    const info = this.info;
    if (!info || !info.pending || info.wanted <= 0) return { building: false, percent: 100 };
    return {
      building: true,
      percent: Math.min(99, Math.floor((100 * info.built) / info.wanted)),
    };
  }

  // ===== 表示の結果 =====

  applyView(view: EditAudioView): void {
    if (this.disposed) return;
    // ノードが消えた・外された：出力に戻す（表示対象のラベルとメニューは有効なノードだけを並べる）
    if (this.port.node !== null && usablePort(this.port, view.nodes).node === null) {
      this.port = OUTPUT_PORT;
      this.info = null;
      this.prev = null;
      this.options.onFallback?.('port');
      this.options.onRequest?.();
      this.invalidate();
      return;
    }
    const next = view.spectro;
    if (
      !next ||
      next.node !== this.port.node ||
      (next.node !== null && next.side !== this.port.side)
    ) {
      // 要求したポートと違う（替えた直後の古い応答）：前の状態のまま
      this.waitingView.clear();
      return;
    }
    if (!answersChannels(this.settings.channels, next)) {
      // 要求したチャンネルの選び方と違う（替えた直後の古い応答）：前の状態のまま
      this.waitingView.clear();
      return;
    }
    if (next.channels.length === 0 && this.settings.channels.type === 'one') {
      // 選べないチャンネル（ステレオでなくなった・番号がない）：分けるに戻す
      this.settings = { ...this.settings, channels: { type: 'split' } };
      this.info = null;
      this.prev = null;
      this.options.onFallback?.('channels');
      this.options.onRequest?.();
      this.invalidate();
      return;
    }
    const cur = this.info;
    if (cur && cur.key !== next.key) {
      // キーが替わった：描けていたキーを前の画像として残す（描けていなければ、さらに前のものを残す）
      if (this.drewCurrent) this.prev = cur;
      this.drewCurrent = false;
    }
    if (this.prev && !compatible(this.prev, next)) this.prev = null;
    this.info = next;
    this.waitingView.clear();
    this.pump();
    this.invalidate();
  }

  // ===== タイル =====

  /** 見えている部分の今のレベルのタイルを取る（窓の中央に近い順）。塗り直しの要るものは塗り直す。 */
  private pump(): void {
    const session = this.session;
    const info = this.info;
    if (!session || !info || this.disposed) return;
    const tiles = visibleTiles(info, info.level, this.geometry.window);
    const mid = this.geometry.window.start + this.geometry.window.span / 2;
    const center = outToPort(info, mid, mid + 1)[0]?.[0] ?? 0;
    const f = levelFrames(perChunk(info), info.level) ?? 1;
    const at = Math.floor(center / (f * SPEC_CHUNK_FRAMES));
    tiles.sort((a, b) => Math.abs(a - at) - Math.abs(b - at) || a - b);
    for (const t of tiles) {
      if (!isReady(info.ready, t)) continue;
      for (const ch of info.channels) {
        const k = SpectroBitmapCache.key(info.key, ch, info.level, t);
        const have = this.cache.peek(k);
        if (have) {
          if (have.lut !== this.lutVersion) this.repaint(k, have.tile);
          continue;
        }
        if (this.loading.has(k) || this.failed.blocked(k) || this.waitingView.has(k)) continue;
        if (this.loading.size >= MAX_LOADS) return;
        this.load(session, info, ch, t, k);
      }
    }
  }

  private load(
    session: string,
    info: EditSpectroDto,
    ch: EditSpecChannelDto,
    t: number,
    k: string,
  ): void {
    this.loading.add(k);
    const url = editSpecUrl(session, info.key, ch, info.level, t);
    this.fetchProbe?.(url);
    this.fetch(url)
      .then(async (buf) => {
        if (this.disposed || this.session !== session) {
          this.loading.delete(k);
          return;
        }
        const tile = parseEditSpecTile(buf);
        if (
          !tile ||
          tile.level !== info.level ||
          tile.chunk !== t ||
          tile.bands !== info.bands ||
          tile.rate !== info.rate
        ) {
          this.loading.delete(k);
          this.failed.fail(k);
          this.retryLater(k);
          return;
        }
        const lut = this.lutVersion;
        const bitmap = await this.paint(tile);
        this.loading.delete(k);
        if (this.disposed || this.session !== session) {
          bitmap.close?.();
          return;
        }
        this.failed.ok(k);
        this.cache.put(k, tile, bitmap, lut);
        this.invalidate();
        this.pump();
      })
      .catch((err: unknown) => {
        this.loading.delete(k);
        if (this.disposed) return;
        const status =
          err instanceof WaveHttpError ? err.status : (err as { status?: unknown }).status;
        if (status === 404) {
          // ストアから追い出された：表示を再要求し、その結果の ready で取り直す（フラグは付けない）
          this.waitingView.add(k);
          this.options.onStale?.();
        } else {
          this.failed.fail(k);
          this.retryLater(k);
        }
      });
  }

  /** タイルを今の色の表で塗る。 */
  private paint(tile: SpecTile): Promise<SpectroBitmap> {
    const probe = this.paintProbe;
    const t0 = probe ? performance.now() : 0;
    const pixels = paintSpecTile(tile, this.lut);
    if (probe) probe(performance.now() - t0);
    return this.makeBitmap(pixels, tile.frames, tile.bands);
  }

  /** 前の色の表で塗ったタイルを塗り直す（塗り直すまでは前の画像）。 */
  private repaint(k: string, tile: SpecTile): void {
    if (this.painting.has(k)) return;
    this.painting.add(k);
    const lut = this.lutVersion;
    void this.paint(tile)
      .then((bitmap) => {
        this.painting.delete(k);
        if (this.disposed || !this.cache.peek(k)) {
          bitmap.close?.();
          return;
        }
        this.cache.put(k, tile, bitmap, lut);
        this.invalidate();
      })
      .catch(() => {
        this.painting.delete(k);
      });
  }

  /** 色の表を作り直す（バージョンを上げ、見えているものから塗り直す）。 */
  private relut(): void {
    this.lut = buildSpectroLut(this.stops, this.settings.floor);
    this.lutVersion++;
    this.pump();
  }

  private retryLater(k: string): void {
    const wait = this.failed.waitOf(k);
    if (wait === null || this.disposed) return;
    this.scheduler.later(() => {
      if (!this.disposed) this.pump();
    }, wait + 1);
  }

  // ===== 描く =====

  /**
   * 今すぐ描く（波形の面が描いた同じ描く時刻に。上の波形の canvas と 1 つずれないように）。待っている描き直しはやめる。
   */
  drawNow(): void {
    if (this.frameId !== null) {
      this.scheduler.cancelFrame(this.frameId);
      this.frameId = null;
    }
    this.draw();
  }

  invalidate(): void {
    if (this.frameId !== null || this.disposed) return;
    this.frameId = this.scheduler.frame(() => {
      this.frameId = null;
      this.draw();
    });
  }

  /** 1 つの状態（今か前のキー）の、レベル `level` のタイルの描き方を足す（あるものだけ）。描けた数を返す。 */
  private place(info: EditSpectroDto, level: number, draws: SpectroDraw[], lanes: number): number {
    const g = this.geometry;
    let n = 0;
    for (const t of visibleTiles(info, level, g.window)) {
      info.channels.forEach((ch, lane) => {
        if (lane >= lanes) return;
        const k = SpectroBitmapCache.key(info.key, ch, level, t);
        const e = this.cache.get(k);
        if (!e) return;
        // 下限・色を替える前に塗ったもの（埋めに使うほかのレベル・前のキーの画像も）：塗り直すまでは前の色で描く
        if (e.lut !== this.lutVersion) this.repaint(k, e.tile);
        for (const p of placeTile(info, level, t, g.window, g.inner.w)) {
          draws.push({ bitmap: e.bitmap, sh: e.tile.bands, lane, ...p });
        }
        n++;
      });
    }
    return n;
  }

  /** 今のレベルが見えている部分でそろっているか（どのレーンのチャンネルも）。 */
  private complete(info: EditSpectroDto): boolean {
    for (const t of visibleTiles(info, info.level, this.geometry.window)) {
      for (const ch of info.channels) {
        if (!this.cache.peek(SpectroBitmapCache.key(info.key, ch, info.level, t))) return false;
      }
    }
    return true;
  }

  scene(): SpectroScene {
    const g = this.geometry;
    const draws: SpectroDraw[] = [];
    const info = this.info;
    const lanes = g.lanes.length;
    if (info && info.channels.length > 0) {
      const done = this.complete(info);
      if (done) this.prev = null;
      const prev = this.prev;
      if (prev) {
        for (const l of this.fallbackLevels(prev, prev.level)) this.place(prev, l, draws, lanes);
        this.place(prev, prev.level, draws, lanes);
      }
      let drew = 0;
      for (const l of this.fallbackLevels(info, info.level))
        drew += this.place(info, l, draws, lanes);
      drew += this.place(info, info.level, draws, lanes);
      if (drew > 0) this.drewCurrent = true;
    }
    return {
      width: Math.round(this.size.w * this.dpr),
      height: Math.round(this.size.h * this.dpr),
      dpr: this.dpr,
      inner: g.inner,
      lanes: g.lanes,
      background: this.background,
      draws,
    };
  }

  /** レベル `level` のタイルがない部分を埋めるレベル（粗いレベルから、最後に 1 段階細かいレベル。今のレベルは含めない）。 */
  private fallbackLevels(info: EditSpectroDto, level: number): number[] {
    const count = levelCount(perChunk(info));
    const out: number[] = [];
    for (let l = count - 1; l > level; l--) out.push(l);
    if (level > 0) out.push(level - 1);
    return out;
  }

  private draw(): void {
    const canvas = this.canvas;
    if (!canvas || this.disposed) return;
    const w = Math.round(this.size.w * this.dpr);
    const h = Math.round(this.size.h * this.dpr);
    if (canvas.width !== w) canvas.width = w;
    if (canvas.height !== h) canvas.height = h;
    const probe = this.renderProbe;
    const t0 = probe ? performance.now() : 0;
    const scene = this.scene();
    (this.options.paint ?? paintSpectrogram)(canvas, scene);
    if (probe) probe(performance.now() - t0, scene.draws.length);
  }
}
