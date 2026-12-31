/**
 * エディタのキャンバスの制御（React の外。docs/editing.md §12.8・§12.13）。
 *
 * - 1 枚の `<canvas>` に、kura:// の 256 のタイルを解いた画像（ImageBitmap）を `drawImage` で描く。拡大は最近傍、
 *   装置の画素で 1 倍未満の縮小は補間。ドット絵は装置の画素の整数倍に吸着する（`viewMath`）。
 * - ズーム・パンはここで描き直し、Zustand には倍率の表示（と、画像が出そろったか）だけを間引いて送る（`onInfo`）。
 *   止まって 100ms たったら、表示する範囲と倍率を再要求する（`onIdle`。レベルは Rust が決める）。それまでは今のレベルのタイルを
 *   広げて・縮めて見せ、レベルが替わった直後（内容が同じ rev の間だけ）は前のレベルのタイルで足りない部分を埋める。表示の結果で
 *   画像の大きさが変わって変換が変わったとき（切り抜いた・収め直した）も、止まったら再要求する。
 * - タイルは「最後に変わった rev」で指す（`TileTable`）。表示の結果を受けたら、見えていて、要求した範囲の中にある
 *   タイルのうち、その rev の画像を持っていないものだけを取りに行く（キーごとに 1 本。古い rev の画像が新しい画像を上書き
 *   しない）。古い rev の URL が 404 なら（WebKit も保持していない）、そのとき表示している rev で取り直す（変わっていない
 *   ので内容は同じ）。形（大きさ・フレームの矩形）が変わったら、そのレベルの古い画像は出さない。
 * - 仮のストローク（`stroke.ts`）を上に重ね、要求の結果の rev のタイルを解き終えたら外す（古い rev の画像では外さない）。
 * - 市松模様（透明を持てる形式のとき常に）は canvas の下の要素に敷く（画面に固定した模様を画像の矩形で切る）。
 *   消しゴム・置き換えの仮のストロークは canvas を destination-out で抜くので、下の模様が見える。
 * - 描く関数・タイルを読む API・時計は差し込める（テスト）。閉じたら（`dispose`）画像をすべて close する。
 */

import type {
  EditColorSpaceDto,
  EditCompareMappingDto,
  EditFrameDto,
  EditImageCompareViewDto,
  EditImageView,
  EditImageViewport,
} from '../../../ipc/edit';
import { editCompareTileUrl, editTileUrl, type EditTileFormat } from '../../../ipc/media';
import type { Point, SoftBlendMode } from '../../../lib/paint';
import {
  createHealMaskOverlay,
  HealStrokeBuilder,
  type HealStrokeSpec,
  resolveHealMaskRgba,
  type RetouchActionJson,
} from './retouchStream';
import {
  CHUNK,
  GradientOverlay,
  type GradientSpec,
  type OverlayChunk,
  type OverlayMode,
  OverlayTracker,
  type PendingStroke,
  SoftStrokeBuilder,
  type SoftStrokeSpec,
  StrokeBuilder,
  StrokeOverlay,
  type StrokeSpec,
  gradientAction,
  overlayMode,
  softOverlayMode,
  softStrokeAction,
  strokeAction,
} from './stroke';
import { type TileBitmap, TileTable, tileKey } from './tileTable';
import { loadTile, TILE_FORMAT, TileHttpError } from './tiles';
import {
  clampTransform,
  fitArea,
  fitTransform,
  type FrameRect,
  formatCanBeTransparent,
  imagePixel,
  imageScreenRect,
  inRange,
  type Insets,
  intersect,
  nextZoom,
  type Rect,
  roundRect,
  scaleRect,
  type Size,
  safeDpr,
  smoothingFor,
  snapOffset,
  snapZoom,
  type TileRange,
  tileImageRect,
  tileRange,
  tileSize,
  tilesIn,
  toScreen,
  type Transform,
  visibleImageRect,
  ZOOM_MAX,
  ZOOM_MIN,
  zoomAround,
  zoomPercent,
} from './viewMath';

/** 止まってから再要求するまで（ms）。 */
export const IDLE_MS = 100;
/** 要求する範囲を面の外へ広げる量（CSS px。少し動かしてもすぐ見えるように）。 */
export const VIEW_MARGIN = 128;
/** 同時に読むタイルの数。 */
const MAX_LOADS = 6;

/** 描くタイル（装置の画素）。 */
export interface DrawTile {
  image: TileBitmap;
  dx: number;
  dy: number;
  dw: number;
  dh: number;
  smoothing: boolean;
  /** この矩形の中だけに描く（前のレベルのタイルで埋めるとき）。 */
  clip: Rect | null;
}

/** 描く仮のストロークの区画（装置の画素）。 */
export interface DrawChunk {
  chunk: OverlayChunk;
  dx: number;
  dy: number;
  dw: number;
  dh: number;
}

export interface DrawOverlay {
  kind?: 'stroke';
  mode: OverlayMode;
  /** 柔らかいブラシの合成モード（既定 `'normal'`）。 */
  softBlend?: SoftBlendMode;
  /** 縮めて見ているときだけ補間（細い線が消えないように）。 */
  smoothing: boolean;
  chunks: DrawChunk[];
}

/** 描くグラデーションのライブ仮描画（装置の画素）。 */
export interface DrawGradientOverlay {
  kind: 'gradient';
  overlay: GradientOverlay;
  /** キャンバス座標系での可視クリップ矩形。 */
  vis: Rect;
  dx: number;
  dy: number;
  dw: number;
  dh: number;
  smoothing: boolean;
}

export type SceneOverlay = DrawOverlay | DrawGradientOverlay;

/** 1 回の描画の内容。 */
export interface Scene {
  /** canvas の大きさ（装置の画素）。 */
  width: number;
  height: number;
  /** 描く色空間（最初の view が届く前は null。drawScene は null の間 getContext を呼ばない）。 */
  colorSpace: EditColorSpaceDto | null;
  /** 画像の矩形（装置の画素。この中だけに描く）。 */
  clip: Rect | null;
  tiles: DrawTile[];
  overlays: SceneOverlay[];
  /** 市松模様を敷く矩形（CSS px。面に切ったもの。敷かなければ null）。 */
  checker: Rect | null;
}

/** 描く先（canvas と市松模様の要素）。 */
export interface Surfaces {
  canvas: HTMLCanvasElement;
  checker: HTMLElement | null;
}

export type DrawScene = (surfaces: Surfaces, scene: Scene) => void;
export type LoadTile = (
  url: string,
  format: EditTileFormat,
  w: number,
  h: number,
  colorSpace: EditColorSpaceDto,
) => Promise<TileBitmap>;

/** 時計（描く時刻と、止まってからの待ち）。 */
export interface Scheduler {
  frame(cb: () => void): number;
  cancelFrame(id: number): void;
  later(cb: () => void, ms: number): number;
  cancelLater(id: number): void;
}

const realScheduler: Scheduler = {
  frame: (cb) => requestAnimationFrame(cb),
  cancelFrame: (id) => cancelAnimationFrame(id),
  later: (cb, ms) => window.setTimeout(cb, ms),
  cancelLater: (id) => window.clearTimeout(id),
};

/** Zustand へ送る表示の情報。 */
export interface ControllerInfo {
  zoom: number;
  level: number | null;
  /** 見えているタイルの画像が一度出そろったか（開いた直後の仮の画像を外す）。 */
  ready: boolean;
  /** 画像の画面の矩形（CSS px。仮の画像を置く）。 */
  imageRect: Rect | null;
}

export interface ControllerOptions {
  draw?: DrawScene;
  load?: LoadTile;
  scheduler?: Scheduler;
  format?: EditTileFormat;
  budget?: number;
  onInfo?: (info: ControllerInfo) => void;
  /** 止まってから 100ms：表示の範囲を再要求する。 */
  onIdle?: (viewport: EditImageViewport) => void;
}

/** 画像の形。 */
export interface ImageModel {
  w: number;
  h: number;
  pixelArt: boolean;
}

/** 比較タイルの内部 rev（`(key, level)` ごとに不変のため定数 1 を使う）。 */
const COMPARE_REV = 1;

/** 表示の結果のフレームの矩形。 */
export function frameOf(view: Pick<EditImageView, 'frames'>, frame: number): EditFrameDto | null {
  return (
    view.frames.find((f) => f.index === frame) ??
    (view.frames.length === 1 ? (view.frames[0] ?? null) : null)
  );
}

/** 比較表示のフレーム番号を範囲内へ収める。 */
function clampCompareFrame(view: EditImageCompareViewDto, frame: number): number {
  if (view.frames.length <= 1) return view.frames[0]?.index ?? 0;
  return Math.max(0, Math.min(view.frames.length - 1, frame));
}

/** 有効な正の軸平行アフィン対応か検証して返す。 */
function validMapping(
  m: EditCompareMappingDto | null,
): { scaleX: number; scaleY: number; offsetX: number; offsetY: number } | null {
  if (!m) return null;
  const { scaleX, scaleY, offsetX, offsetY } = m;
  if (
    scaleX === null ||
    scaleY === null ||
    offsetX === null ||
    offsetY === null ||
    !Number.isFinite(scaleX) ||
    !Number.isFinite(scaleY) ||
    !Number.isFinite(offsetX) ||
    !Number.isFinite(offsetY) ||
    scaleX <= 0 ||
    scaleY <= 0
  ) {
    return null;
  }
  return { scaleX, scaleY, offsetX, offsetY };
}

/** 出力ビューポート矩形を比較対象の等倍座標へ逆写像する（`image_tools.rs::inverse_compare_rect` と同式）。 */
function inverseCompareRect(
  r: Rect,
  m: { scaleX: number; scaleY: number; offsetX: number; offsetY: number },
): Rect {
  const x0 = Math.floor((r.x - m.offsetX) / m.scaleX);
  const y0 = Math.floor((r.y - m.offsetY) / m.scaleY);
  const x1 = Math.ceil((r.x + r.w - m.offsetX) / m.scaleX);
  const y1 = Math.ceil((r.y + r.h - m.offsetY) / m.scaleY);
  return { x: x0, y: y0, w: Math.max(1, x1 - x0), h: Math.max(1, y1 - y0) };
}

/** 同じ変換か。 */
function sameTransform(a: Transform, b: Transform): boolean {
  return a.zoom === b.zoom && a.ox === b.ox && a.oy === b.oy;
}

/** 同じ形か（画像の大きさとフレームの矩形）。 */
function sameShape(a: EditImageView, b: EditImageView): boolean {
  return (
    a.fullWidth === b.fullWidth &&
    a.fullHeight === b.fullHeight &&
    a.frames.length === b.frames.length &&
    a.frames.every((f, i) => {
      const g = b.frames[i];
      return (
        g !== undefined &&
        f.index === g.index &&
        f.x === g.x &&
        f.y === g.y &&
        f.w === g.w &&
        f.h === g.h
      );
    })
  );
}

/** ブラシを描き終えた結果（送る動作と、その仮のストローク）。 */
export interface FinishedStroke {
  action: ReturnType<typeof strokeAction>;
  pending: PendingStroke;
}

/** 柔らかいブラシ／柔らかい消しゴムを描き終えた結果。 */
export interface FinishedSoftStroke {
  action: ReturnType<typeof softStrokeAction>;
  pending: PendingStroke;
}

/** グラデーションを確定した結果。 */
export interface FinishedGradient {
  action: ReturnType<typeof gradientAction>;
  pending: PendingStroke;
}

/** 修復ブラシ（スポット修復／修復ブラシ）を確定した結果（M23 段 6）。 */
export interface FinishedHealStroke {
  action: RetouchActionJson;
  pending: PendingStroke;
}

export class CanvasController {
  private surfaces: Surfaces | null = null;
  private stage: Size = { w: 0, h: 0 };
  private dpr = 1;
  private insets: Insets = { top: 0, right: 0, bottom: 0, left: 0 };
  private image: ImageModel | null = null;
  private alpha = false;
  private view: EditImageView | null = null;
  private shown: { level: number; frame: number; range: TileRange | null } | null = null;
  /** 前のレベルのタイルで埋めるレベルと、そのレベルを表示していたときの内容の rev（rev が進んだら使わない）。 */
  private fallback: { level: number; rev: number } | null = null;
  private t: Transform = { zoom: 1, ox: 0, oy: 0 };
  private rawZoom = 1;
  private fitMode = true;
  private session: string | null = null;
  private builder: StrokeBuilder | null = null;
  private softBuilder: SoftStrokeBuilder | null = null;
  private healBuilder: HealStrokeBuilder | null = null;
  private activeGradient: GradientOverlay | null = null;
  private lastEnd: { frame: number; point: Point } | null = null;
  private lastFixedEnd: { frame: number; point: Point } | null = null;
  private loads = 0;
  /** 色空間が切り替わるたびに進める世代番号（進行中の旧色空間 ImageBitmap の混入を防ぐ）。 */
  private colorSpaceEpoch = 0;
  /** 比較表示専用の状態（通常の `tiles`・`view`・`colorSpaceEpoch` とは完全に独立。M19 段 7 C1/C2/M2）。 */
  private compareView: EditImageCompareViewDto | null = null;
  private compareShown: {
    key: string;
    level: number;
    frame: number;
    range: TileRange | null;
  } | null = null;
  private compareEpoch = 0;
  private compareLoads = 0;
  /** 比較表示が一度描画可能になったか（パン／範囲更新時に通常画像へフリッカー戻ししない。M4）。 */
  private compareReady = false;
  private frameId: number | null = null;
  private idleId: number | null = null;
  private disposed = false;
  private ready = false;
  private infoKey = '';
  /** 変換・画像の大きさが変わったら呼ぶもの（切り抜きの枠を重ねる）。 */
  private readonly listeners = new Set<() => void>();
  private readonly draw: DrawScene;
  private readonly load: LoadTile;
  private readonly scheduler: Scheduler;
  private readonly format: EditTileFormat;
  readonly tiles: TileTable<TileBitmap>;
  readonly compareTiles: TileTable<TileBitmap>;
  readonly overlays = new OverlayTracker();
  /** 表示しているフレーム。 */
  frame = 0;
  /** 編集中のノード（Rust のキャッシュに固定する）。 */
  focus: number | null = null;

  constructor(private readonly options: ControllerOptions = {}) {
    this.draw = options.draw ?? (() => undefined);
    this.load = options.load ?? loadTile;
    this.scheduler = options.scheduler ?? realScheduler;
    this.format = options.format ?? TILE_FORMAT;
    this.tiles = new TileTable(options.budget);
    this.compareTiles = new TileTable(options.budget);
  }

  // ===== 面・画像 =====

  /**
   * 描く先をつなぐ（既に表示中のタイルがあるマウント／再接続時の 1 フレーム空白を防ぐため同期描画する。
   * なお色空間切替時は `applyView` が旧色空間タイルを `tiles.clear()` で破棄するため、新色空間タイルの到着後に描画される）。
   */
  attach(surfaces: Surfaces): void {
    this.surfaces = surfaces;
    this.sizeCanvas();
    if (this.view && this.stage.w > 0 && this.stage.h > 0) {
      this.render();
    } else {
      this.invalidate();
    }
  }

  /** 描く先を外す（同じ canvas のときだけ）。 */
  detach(canvas: HTMLCanvasElement): void {
    if (this.surfaces?.canvas === canvas) this.surfaces = null;
  }

  /** 面の大きさ（CSS px）と装置の画素の比。 */
  resize(w: number, h: number, dpr: number): void {
    const d = safeDpr(dpr);
    if (w === this.stage.w && h === this.stage.h && d === this.dpr) return;
    this.stage = { w: Math.max(0, w), h: Math.max(0, h) };
    this.dpr = d;
    this.sizeCanvas();
    this.layoutChanged();
  }

  /** 「全体を表示」であける量。 */
  setInsets(insets: Insets): void {
    const same =
      insets.top === this.insets.top &&
      insets.right === this.insets.right &&
      insets.bottom === this.insets.bottom &&
      insets.left === this.insets.left;
    if (same) return;
    this.insets = insets;
    if (this.fitMode) this.layoutChanged();
  }

  setSession(session: string | null): void {
    this.session = session;
  }

  /**
   * 画像の形（大きさが変わったら、全体を表示しているときは収め直す）。表示のあとに大きさ・変換が変わったら、止まって
   * から今の範囲・倍率で再要求する（レベルは新しい大きさと倍率で選び直す。前の要求の範囲は新しい画像の外かもしれない）。
   */
  setImage(model: ImageModel): void {
    const prev = this.image;
    const before = this.t;
    this.image = model;
    if (!prev || this.fitMode) {
      this.applyFit();
    } else {
      this.t = this.settle(this.t);
    }
    const resized = prev !== null && (prev.w !== model.w || prev.h !== model.h);
    if (this.view && (resized || !sameTransform(before, this.t))) {
      this.transformed();
      return;
    }
    this.emitInfo();
    this.invalidate();
  }

  /** 表示しているフレームを替える（すぐ再要求する）。 */
  setFrame(frame: number): void {
    if (frame === this.frame) return;
    this.frame = frame;
    this.invalidate();
    this.options.onIdle?.(this.viewport());
  }

  // ===== ズーム・パン =====

  /** 全体を表示（⌘0）。 */
  fit(): void {
    this.fitMode = true;
    this.applyFit();
    this.transformed();
  }

  /** 100%（⌘1。画像の 1 画素を 1pt）。 */
  actualSize(): void {
    this.setZoom(1);
  }

  /** ⌘+（dir > 0）・⌘−（dir < 0）。 */
  zoomStep(dir: number): void {
    this.setZoom(nextZoom(this.t.zoom, dir, this.dpr, this.image?.pixelArt ?? false));
  }

  /** 枠の中央を動かさずに倍率を替える。 */
  setZoom(zoom: number): void {
    const area = fitArea(this.stage, this.insets);
    const z = snapZoom(zoom, this.dpr, this.image?.pixelArt ?? false);
    this.fitMode = false;
    this.t = zoomAround(this.t, z, area.x + area.w / 2, area.y + area.h / 2);
    this.rawZoom = z;
    this.transformed();
  }

  /** ピンチ・⌃ホイール：画面の点を動かさずに `factor` 倍する（ドット絵は吸着した倍率で見せる）。 */
  zoomAt(factor: number, sx: number, sy: number): void {
    if (!Number.isFinite(factor) || factor <= 0) return;
    this.rawZoom = Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, this.rawZoom * factor));
    const z = snapZoom(this.rawZoom, this.dpr, this.image?.pixelArt ?? false);
    this.fitMode = false;
    if (z !== this.t.zoom) this.t = zoomAround(this.t, z, sx, sy);
    this.transformed();
  }

  /** ピンチを始めたときの倍率から `scale` 倍にする（Safari の GestureEvent）。 */
  zoomGesture(startZoom: number, scale: number, sx: number, sy: number): void {
    if (!Number.isFinite(scale) || scale <= 0) return;
    this.rawZoom = this.t.zoom;
    this.zoomAt((startZoom * scale) / this.t.zoom, sx, sy);
  }

  /** 動かす（CSS px）。 */
  panBy(dx: number, dy: number): void {
    this.fitMode = false;
    this.t = { zoom: this.t.zoom, ox: this.t.ox + dx, oy: this.t.oy + dy };
    this.transformed();
  }

  /** 今の倍率。 */
  get zoom(): number {
    return this.t.zoom;
  }

  /** 今の変換（テスト・座標の表示）。 */
  get transform(): Transform {
    return this.t;
  }

  /** キャンバスの面の大きさ（CSS px。オーバーレイの端クランプに使う）。 */
  get stageSize(): Size {
    return this.stage;
  }

  /** 変換・画像の大きさ・面の大きさが変わったら呼ぶものを足す（戻り値で外す。毎フレーム呼ぶことがある）。 */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** 画像の形（なければ null）。 */
  get imageModel(): ImageModel | null {
    return this.image;
  }

  /** 全体を表示しているか。 */
  get fitting(): boolean {
    return this.fitMode;
  }

  /** 画面の点の下の画素（整数。キャンバスの座標）。 */
  imagePoint(sx: number, sy: number): Point {
    return imagePixel(this.t, sx, sy);
  }

  /**
   * 比較表示中（WB グレー点スポイトのノード入力表示を含む）の画面座標 `(sx, sy)` を
   * 比較対象の等倍画素座標へ変換する。比較表示中でない・画像範囲外のときは null。
   */
  compareImagePoint(sx: number, sy: number): Point | null {
    const cv = this.compareView;
    if (!cv) return null;
    const layout = this.compareLayout(cv);
    const p = layout.screenToPixel(sx, sy);
    if (p[0] < 0 || p[1] < 0 || p[0] >= cv.fullWidth || p[1] >= cv.fullHeight) return null;
    return p;
  }

  /** 比較表示中か。 */
  get comparing(): boolean {
    return this.compareView !== null;
  }

  /**
   * 比較表示の結果を受ける（メインの `view`・`tiles`・`fallback`・`colorSpaceEpoch` には一切触れない。C1/C2/M2）。
   */
  setCompareView(view: EditImageCompareViewDto, requested: EditImageViewport): void {
    if (this.disposed) return;
    const prev = this.compareView;
    const changed =
      !prev ||
      prev.key !== view.key ||
      prev.level !== view.level ||
      prev.colorSpace !== view.colorSpace;
    const targetChanged = !prev || prev.key !== view.key || prev.colorSpace !== view.colorSpace;
    if (changed) {
      this.compareEpoch++;
      this.compareTiles.clear();
      this.compareTiles.markAll(view.level, COMPARE_REV);
    }
    if (targetChanged) {
      this.compareReady = false;
    }
    this.compareTiles.clearFailures();
    this.compareView = view;
    const cmpFrame = clampCompareFrame(view, requested.frame);
    const fr = frameOf(view, cmpFrame);
    const m = validMapping(view.mapping);
    const area: Rect =
      m && requested.rect
        ? inverseCompareRect(requested.rect, m)
        : { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
    this.compareShown = {
      key: view.key,
      level: view.level,
      frame: cmpFrame,
      range: fr ? tileRange(area, view.level, fr, view.tile) : null,
    };
    this.pumpCompare();
    this.invalidate();
  }

  /**
   * 比較表示を解除し、無傷のメイン `TileTable` から 0 ms で即座に通常表示へ戻す（C2）。
   */
  clearCompare(): void {
    if (!this.compareView && this.compareTiles.count === 0) return;
    this.compareEpoch++;
    this.compareReady = false;
    this.compareView = null;
    this.compareShown = null;
    this.compareTiles.clear();
    this.invalidate();
  }

  /** 描ける範囲（フレームの列はそのフレームの矩形、ほかは画像全体。キャンバスの座標）。 */
  frameBounds(): Rect | null {
    const img = this.image;
    if (!img) return null;
    const v = this.view;
    if (v && v.frames.length > 1) {
      const f = frameOf(v, this.frame);
      return f ? { x: f.x, y: f.y, w: f.w, h: f.h } : null;
    }
    return { x: 0, y: 0, w: img.w, h: img.h };
  }

  /** 点が描ける範囲の中か。 */
  contains(p: Point): boolean {
    const b = this.frameBounds();
    return b !== null && p[0] >= b.x && p[1] >= b.y && p[0] < b.x + b.w && p[1] < b.y + b.h;
  }

  /** Rust へ送る表示の要求（見えている範囲を少し広げたもの。画像全体が入るなら null）。 */
  viewport(): EditImageViewport {
    const img = this.image;
    const rect = img ? visibleImageRect(this.t, this.stage, img, VIEW_MARGIN) : null;
    const whole =
      !img || !rect || (rect.x === 0 && rect.y === 0 && rect.w === img.w && rect.h === img.h);
    return {
      type: 'image',
      frame: this.frame,
      rect: whole || !rect ? null : { x: rect.x, y: rect.y, w: rect.w, h: rect.h },
      scale: this.t.zoom * this.dpr,
      interacting: false,
      focus: this.focus,
    };
  }

  // ===== 表示の結果 =====

  /**
   * 表示の結果を受ける（`requested` はその要求のビューポート）。rev の表を進め、見えているタイルを取りに行き、
   * その要求までの仮のストロークに、解き終えるのを待つタイルを渡す。
   */
  applyView(view: EditImageView, seq: number, requested: EditImageViewport): void {
    if (this.disposed) return;
    const prev = this.view;
    const colorSpaceChanged = prev !== null && prev.colorSpace !== view.colorSpace;
    const levelChanged = prev !== null && prev.level !== view.level;
    if (colorSpaceChanged) {
      // 旧色空間で解いた ImageBitmap を破棄し、進行中の読み込みも世代差で捨てる（markAll より先に clear する）
      this.colorSpaceEpoch++;
      this.tiles.clear();
      this.fallback = null;
    } else if (prev && levelChanged) {
      // 前のレベルのタイルで埋めるのは、そのレベルを表示していたときと内容が同じ rev の間だけ
      this.fallback = { level: prev.level, rev: prev.rev };
    }
    if (colorSpaceChanged || view.changed.type === 'all') {
      this.tiles.markAll(view.level, view.rev);
      // レベルを替えた・形が変わったとき、そのレベルに前から残っている古い画像は出さない（形が変わると位置が合わない）
      if (levelChanged || (prev && !sameShape(prev, view))) {
        this.tiles.dropStale(view.level, view.rev);
      }
    } else {
      for (const f of view.changed.frames)
        this.tiles.markTiles(view.level, f.frame, f.tiles, view.rev);
    }
    this.tiles.clearFailures();
    this.view = view;
    this.alpha = formatCanBeTransparent(view.format);
    const fr = frameOf(view, requested.frame);
    const area = requested.rect ?? { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
    this.shown = {
      level: view.level,
      frame: requested.frame,
      range: fr ? tileRange(area, view.level, fr, view.tile) : null,
    };
    const img = this.image;
    if (!img || img.w !== view.fullWidth || img.h !== view.fullHeight) {
      this.setImage({ w: view.fullWidth, h: view.fullHeight, pixelArt: img?.pixelArt ?? false });
    }
    const wait = this.pump();
    this.overlays.shown(seq, wait);
    this.emitInfo();
    this.invalidate();
  }

  /** 要求 `seq` の `index` 番目の編集操作が拒否された。 */
  onRejected(seq: number, index: number): void {
    if (this.overlays.rejected(seq, index)) this.invalidate();
  }

  /** 要求 `seq` が失敗した・描けなかった。 */
  onFailed(seq: number): void {
    if (this.overlays.failed(seq)) this.invalidate();
  }

  // ===== ブラシ・柔らかいブラシ・グラデーション =====

  /** 描いている途中か（ハードブラシ・柔らかいブラシ・修復ブラシ赤マスク仮描画）。 */
  get drawing(): boolean {
    return this.builder !== null || this.softBuilder !== null || this.healBuilder !== null;
  }

  /** 柔らかいブラシ／柔らかい消しゴムを描いている途中か。 */
  get drawingSoft(): boolean {
    return this.softBuilder !== null;
  }

  /** 修復ブラシの赤マスク仮描画中か（M23 段 6）。 */
  get drawingHeal(): boolean {
    return this.healBuilder !== null;
  }

  /** グラデーションをドラッグ中か。 */
  get draggingGradient(): boolean {
    return this.activeGradient !== null;
  }

  /** Pulled String 手ぶれ補正の現在の安定化済みペン先（`1/256 px`）。 */
  get softAnchor(): Point | null {
    return this.softBuilder?.anchorPoint ?? this.healBuilder?.anchorPoint ?? null;
  }

  /** ブラシを描き始める。 */
  beginStroke(spec: StrokeSpec, at: Point): void {
    this.cancelStroke();
    this.cancelGradient();
    const mode = overlayMode(spec);
    const rgba: readonly [number, number, number, number] =
      mode === 'eraseGuide' ? [255, 255, 255, 112] : (spec.color?.rgba ?? [0, 0, 0, 0]);
    const overlay = new StrokeOverlay(spec.frame, spec.bounds, mode, rgba);
    this.builder = new StrokeBuilder(spec, (x, y) => {
      overlay.plot(x, y);
    });
    this.overlays.begin(overlay);
    this.builder.add(at);
    this.invalidate();
  }

  /** 点を足す。 */
  extendStroke(points: readonly Point[]): void {
    const b = this.builder;
    if (!b) return;
    let n = 0;
    for (const p of points) n += b.add(p);
    if (n > 0) this.invalidate();
  }

  /** 描き終える（送る動作と仮のストローク。描いていなければ null）。 */
  endStroke(): FinishedStroke | null {
    const b = this.builder;
    if (!b) return null;
    this.builder = null;
    b.finish();
    const pending = this.overlays.commit();
    this.invalidate();
    const last = b.points[b.points.length - 1];
    if (!pending || !last) return null;
    this.lastEnd = { frame: b.spec.frame, point: last };
    return { action: strokeAction(b.spec, b.points), pending };
  }

  /** 柔らかいブラシ／柔らかい消しゴムを描き始める（`atFixed` は `1/256 px`）。 */
  beginSoftStroke(spec: SoftStrokeSpec, atFixed: Point, shiftFrom: Point | null = null): void {
    this.cancelStroke();
    this.cancelGradient();
    const mode = softOverlayMode(spec);
    const rgba: readonly [number, number, number, number] =
      mode === 'eraseGuide' ? [255, 255, 255, 112] : (spec.color?.rgba ?? [0, 0, 0, 255]);
    const softBlend: SoftBlendMode = spec.tool === 'brush' ? spec.blend : 'normal';
    const overlay = new StrokeOverlay(spec.frame, spec.bounds, mode, rgba, softBlend);
    const builder = new SoftStrokeBuilder(spec, overlay);
    this.softBuilder = builder;
    this.overlays.begin(overlay);
    if (shiftFrom) {
      builder.start(shiftFrom);
      builder.addDirect(atFixed);
    } else {
      builder.start(atFixed);
    }
    this.invalidate();
  }

  /** 柔らかいブラシに `1/256 px` 固定小数点座標を足す。 */
  extendSoftStroke(fixedPoints: readonly Point[]): void {
    const b = this.softBuilder;
    if (!b) return;
    let dabs = 0;
    for (const p of fixedPoints) dabs += b.add(p);
    if (dabs > 0) this.invalidate();
  }

  /** 柔らかいブラシ／柔らかい消しゴムを描き終える。 */
  endSoftStroke(): FinishedSoftStroke | null {
    const b = this.softBuilder;
    if (!b) return null;
    this.softBuilder = null;
    const pts = b.finish();
    const pending = this.overlays.commit();
    this.invalidate();
    const last = pts[pts.length - 1];
    if (!pending || !last) return null;
    this.lastFixedEnd = { frame: b.spec.frame, point: [last[0], last[1]] };
    return { action: softStrokeAction(b.spec, pts), pending };
  }

  /** 修復ブラシの半透明赤マスク仮描画を始める（`atFixed` は `1/256 px`。M23 段 6）。 */
  beginHealStroke(spec: HealStrokeSpec, atFixed: Point): void {
    this.cancelStroke();
    this.cancelGradient();
    const maskRgba = resolveHealMaskRgba(this.surfaces?.canvas);
    const overlay = createHealMaskOverlay(spec, maskRgba);
    const builder = new HealStrokeBuilder(spec, overlay, maskRgba);
    this.healBuilder = builder;
    this.overlays.begin(overlay);
    builder.start(atFixed);
    this.invalidate();
  }

  /** 修復ブラシの仮描画に `1/256 px` 座標列を足す。 */
  extendHealStroke(fixedPoints: readonly Point[]): void {
    const b = this.healBuilder;
    if (!b) return;
    let dabs = 0;
    for (const p of fixedPoints) dabs += b.add(p);
    if (dabs > 0) this.invalidate();
  }

  /** 修復ブラシを確定し、非ストリーミング単一 `PaintAction::Retouch` と `PendingStroke` を返す。 */
  endHealStroke(): FinishedHealStroke | null {
    const b = this.healBuilder;
    if (!b) return null;
    this.healBuilder = null;
    const pending = this.overlays.commit();
    this.invalidate();
    if (!pending || b.points.length === 0) return null;
    return { action: b.finish(), pending };
  }

  /** 描いているブラシ（ハード／柔らかい／修復マスク）をやめる（送らない）。やめたら true。 */
  cancelStroke(): boolean {
    if (!this.builder && !this.softBuilder && !this.healBuilder) return false;
    this.builder = null;
    this.softBuilder = null;
    this.healBuilder = null;
    this.overlays.cancel();
    this.invalidate();
    return true;
  }

  /** グラデーションのドラッグ仮描画を始める。 */
  beginGradient(spec: GradientSpec): void {
    this.cancelStroke();
    this.cancelGradient();
    const overlay = new GradientOverlay(spec);
    this.activeGradient = overlay;
    this.overlays.begin(overlay);
    this.invalidate();
  }

  /** グラデーションの終点（`1/256 px`）を更新して 60fps ライブ再描画する。 */
  updateGradientEnd(endFixed: Point): void {
    const g = this.activeGradient;
    if (!g) return;
    if (g.updateEnd(endFixed)) this.invalidate();
  }

  /** グラデーションのドラッグを確定する（始点＝終点の 0 長さドラッグは取り消し）。 */
  endGradient(): FinishedGradient | null {
    const g = this.activeGradient;
    if (!g) return null;
    this.activeGradient = null;
    if (g.spec.start[0] === g.spec.end[0] && g.spec.start[1] === g.spec.end[1]) {
      this.overlays.cancel();
      this.invalidate();
      return null;
    }
    const pending = this.overlays.commit();
    this.invalidate();
    if (!pending) return null;
    return { action: gradientAction(g.spec), pending };
  }

  /** 進行中のグラデーション仮描画を取り消す（送らない）。やめたら true。 */
  cancelGradient(): boolean {
    if (!this.activeGradient) return false;
    this.activeGradient = null;
    this.overlays.cancel();
    this.invalidate();
    return true;
  }

  /** `ctx.push(...)` が false を返した未送信の仮オーバーレイを即座に破棄する（`seq: null` 永久残留防止）。 */
  dropPendingOverlay(pending: PendingStroke): void {
    if (this.overlays.dropPending(pending)) this.invalidate();
  }

  /** 進行中・送信待ち仮オーバーレイの件数（テスト・監視用）。 */
  get overlayCount(): number {
    return this.overlays.overlays().length;
  }

  /** ⇧クリックの直線の始まり（そのフレームで最後に描いたブラシの終わり）。 */
  lineStart(frame: number): Point | null {
    return this.lastEnd?.frame === frame ? this.lastEnd.point : null;
  }

  /** 柔らかいブラシの ⇧クリック直線の始まり（`1/256 px`）。 */
  fixedLineStart(frame: number): Point | null {
    return this.lastFixedEnd?.frame === frame ? this.lastFixedEnd.point : null;
  }

  /** 仮のストロークを送った。 */
  strokeSent(p: PendingStroke, seq: number, index: number): void {
    this.overlays.sent(p, seq, index);
  }

  /**
   * 自己点検（タイルの形式を測る。`src/dev/tileCheck.ts`）に渡す、今の表示の有効なタイル（要求した範囲の中。見えて
   * いるものを先に、`limit` 枚まで）。表示がまだなければ null。
   */
  probeTiles(limit = 24): {
    rev: number;
    level: number;
    frame: number;
    colorSpace: EditColorSpaceDto;
    tiles: { tx: number; ty: number; w: number; h: number }[];
  } | null {
    const v = this.view;
    const s = this.shown;
    if (!v || !s || s.level !== v.level || !s.range) return null;
    const fr = frameOf(v, s.frame);
    if (!fr) return null;
    const img = this.image;
    const vis = img ? visibleImageRect(this.t, this.stage, img, 0) : null;
    const visible = vis ? tileRange(vis, v.level, fr, v.tile) : null;
    const all = tilesIn(s.range);
    const ordered = [
      ...all.filter(([tx, ty]) => inRange(visible, tx, ty)),
      ...all.filter(([tx, ty]) => !inRange(visible, tx, ty)),
    ];
    return {
      rev: v.rev,
      level: v.level,
      frame: s.frame,
      colorSpace: v.colorSpace,
      tiles: ordered
        .slice(0, limit)
        .map(([tx, ty]) => ({ tx, ty, ...tileSize(fr, tx, ty, v.tile) })),
    };
  }

  // ===== 片付け =====

  /** 閉じる（画像をすべて close。以後は何もしない）。 */
  dispose(): void {
    this.listeners.clear();
    this.disposed = true;
    if (this.frameId !== null) this.scheduler.cancelFrame(this.frameId);
    if (this.idleId !== null) this.scheduler.cancelLater(this.idleId);
    this.frameId = null;
    this.idleId = null;
    this.tiles.clear();
    this.compareTiles.clear();
    this.compareReady = false;
    this.compareView = null;
    this.compareShown = null;
    this.overlays.clear();
    this.builder = null;
    this.softBuilder = null;
    this.healBuilder = null;
    this.activeGradient = null;
    this.lastEnd = null;
    this.lastFixedEnd = null;
    this.surfaces = null;
  }

  /** 次の描画を要求する（同じフレームの中では 1 回）。 */
  invalidate(): void {
    if (this.disposed || this.frameId !== null) return;
    this.frameId = this.scheduler.frame(() => {
      this.frameId = null;
      this.render();
    });
  }

  /** 今すぐ描く内容（テスト用）。 */
  scene(): Scene {
    return this.build();
  }

  // ===== 内容 =====

  private sizeCanvas(): void {
    const canvas = this.surfaces?.canvas;
    if (!canvas) return;
    const w = Math.max(1, Math.round(this.stage.w * this.dpr));
    const h = Math.max(1, Math.round(this.stage.h * this.dpr));
    if (canvas.width !== w) canvas.width = w;
    if (canvas.height !== h) canvas.height = h;
  }

  private layoutChanged(): void {
    if (this.fitMode) {
      this.applyFit();
    } else {
      this.t = this.settle(this.t);
    }
    this.transformed();
  }

  private applyFit(): void {
    const img = this.image;
    if (!img || this.stage.w <= 0 || this.stage.h <= 0) return;
    this.t = fitTransform(img.w, img.h, fitArea(this.stage, this.insets), this.dpr, img.pixelArt);
    this.rawZoom = this.t.zoom;
  }

  /** 位置を抑え、装置の画素にそろえる。 */
  private settle(t: Transform): Transform {
    const img = this.image;
    if (!img || this.stage.w <= 0) return t;
    return snapOffset(clampTransform(t, this.stage, img), this.dpr);
  }

  /** 変換が変わった：抑えて描き直し、止まったら再要求する。 */
  private transformed(): void {
    this.t = this.settle(this.t);
    this.emitInfo();
    this.invalidate();
    this.pump();
    if (this.compareView) this.pumpCompare();
    if (this.idleId !== null) this.scheduler.cancelLater(this.idleId);
    this.idleId = this.scheduler.later(() => {
      this.idleId = null;
      if (!this.disposed) this.options.onIdle?.(this.viewport());
    }, IDLE_MS);
  }

  /** 比較表示の画面配置（`mapping` があれば軸ごと `scaleX`/`scaleY` で 1px もずらさず、なければフィット領域へ収める）。 */
  private compareLayout(cv: EditImageCompareViewDto): {
    imageRect: Rect;
    toScreenRect: (r: Rect) => Rect;
    screenToPixel: (sx: number, sy: number) => Point;
    visibleRect: () => Rect | null;
    smoothing: boolean;
  } {
    const m = validMapping(cv.mapping);
    if (m) {
      const t = this.t;
      const toScreenRect = (r: Rect): Rect => ({
        x: t.ox + (r.x * m.scaleX + m.offsetX) * t.zoom,
        y: t.oy + (r.y * m.scaleY + m.offsetY) * t.zoom,
        w: r.w * m.scaleX * t.zoom,
        h: r.h * m.scaleY * t.zoom,
      });
      const imageRect = toScreenRect({ x: 0, y: 0, w: cv.fullWidth, h: cv.fullHeight });
      const screenToPixel = (sx: number, sy: number): Point => [
        Math.floor(((sx - t.ox) / t.zoom - m.offsetX) / m.scaleX),
        Math.floor(((sy - t.oy) / t.zoom - m.offsetY) / m.scaleY),
      ];
      const visibleRect = (): Rect | null => {
        if (!(t.zoom > 0)) return null;
        const x0 = Math.max(0, Math.floor((-t.ox / t.zoom - m.offsetX) / m.scaleX));
        const y0 = Math.max(0, Math.floor((-t.oy / t.zoom - m.offsetY) / m.scaleY));
        const x1 = Math.min(
          cv.fullWidth,
          Math.ceil(((this.stage.w - t.ox) / t.zoom - m.offsetX) / m.scaleX),
        );
        const y1 = Math.min(
          cv.fullHeight,
          Math.ceil(((this.stage.h - t.oy) / t.zoom - m.offsetY) / m.scaleY),
        );
        return x1 > x0 && y1 > y0 ? { x: x0, y: y0, w: x1 - x0, h: y1 - y0 } : null;
      };
      const smoothing =
        Math.min(m.scaleX, m.scaleY) * t.zoom * safeDpr(this.dpr) * 2 ** cv.level < 1 - 1e-9;
      return { imageRect, toScreenRect, screenToPixel, visibleRect, smoothing };
    }
    const cmpT: Transform =
      this.stage.w > 0 && this.stage.h > 0
        ? fitTransform(
            cv.fullWidth,
            cv.fullHeight,
            fitArea(this.stage, this.insets),
            this.dpr,
            this.image?.pixelArt ?? false,
          )
        : { zoom: 1, ox: 0, oy: 0 };
    const cmpSize = { w: cv.fullWidth, h: cv.fullHeight };
    return {
      imageRect: imageScreenRect(cmpT, cmpSize),
      toScreenRect: (r) => toScreen(cmpT, r),
      screenToPixel: (sx, sy) => imagePixel(cmpT, sx, sy),
      visibleRect: () => visibleImageRect(cmpT, this.stage, cmpSize, 0),
      smoothing: smoothingFor(cmpT.zoom, this.dpr, cv.level),
    };
  }

  /** 比較表示で見えているタイルを取りに行く（`compareTiles` 専用。メイン `tiles` とは独立）。 */
  private pumpCompare(): void {
    const cv = this.compareView;
    const cs = this.compareShown;
    if (!cv || !cs || !this.session || cs.key !== cv.key || cs.level !== cv.level) return;
    const fr = frameOf(cv, cs.frame);
    const layout = this.compareLayout(cv);
    const vis = layout.visibleRect();
    if (!fr || !vis) return;
    const keep = new Set<string>();
    for (const [tx, ty] of tilesIn(tileRange(vis, cv.level, fr, cv.tile))) {
      const key = tileKey(cv.level, cs.frame, tx, ty);
      keep.add(key);
      if (!inRange(cs.range, tx, ty)) continue;
      if (
        this.compareTiles.holds(key, COMPARE_REV) ||
        this.compareTiles.failedAt(key, COMPARE_REV)
      ) {
        continue;
      }
      if (this.compareLoads < MAX_LOADS && this.compareTiles.needsLoad(key, COMPARE_REV)) {
        this.startCompareLoad(cv, cs.frame, fr, tx, ty);
      }
    }
    this.compareTiles.evict(keep);
  }

  private startCompareLoad(
    cv: EditImageCompareViewDto,
    frame: number,
    fr: FrameRect,
    tx: number,
    ty: number,
  ): void {
    const session = this.session;
    if (!session) return;
    const epoch = this.compareEpoch;
    const key = tileKey(cv.level, frame, tx, ty);
    const size = tileSize(fr, tx, ty, cv.tile);
    this.compareTiles.startLoad(key, COMPARE_REV);
    this.compareLoads++;
    let req: Promise<TileBitmap>;
    try {
      req = this.load(
        editCompareTileUrl(session, cv.key, cv.level, frame, tx, ty, this.format),
        this.format,
        size.w,
        size.h,
        cv.colorSpace,
      );
    } catch (error) {
      req = Promise.reject(error);
    }
    req.then(
      (bitmap) => {
        this.compareLoads--;
        if (this.disposed || session !== this.session || epoch !== this.compareEpoch) {
          bitmap.close();
          if (!this.disposed) this.pumpCompare();
          return;
        }
        this.compareTiles.finishLoad(key, COMPARE_REV, bitmap);
        this.invalidate();
        this.pumpCompare();
      },
      (error: unknown) => {
        this.compareLoads--;
        if (this.disposed) return;
        if (session !== this.session || epoch !== this.compareEpoch) {
          this.pumpCompare();
          return;
        }
        if (!(error instanceof TileHttpError)) console.warn('比較タイルを解けませんでした', error);
        this.compareTiles.failLoad(key, COMPARE_REV);
        this.invalidate();
        this.pumpCompare();
      },
    );
  }

  /**
   * 見えていて要求した範囲の中にあり、最後に変わった rev の画像を持っていないタイルを取りに行く（同時に `MAX_LOADS` まで。
   * キーごとに 1 本で、別の rev を読んでいる間は待つ）。まだその rev の画像を解き終えていないタイルのキーと rev を返す
   * （その rev で読めなかったものは待たない）。
   */
  private pump(): Map<string, number> {
    const need = new Map<string, number>();
    const v = this.view;
    const s = this.shown;
    const img = this.image;
    if (!v || !s || !img || !this.session || s.frame !== this.frame || s.level !== v.level) {
      return need;
    }
    const fr = frameOf(v, this.frame);
    const vis = visibleImageRect(this.t, this.stage, img, 0);
    if (!fr || !vis) return need;
    const keep = new Set<string>();
    for (const [tx, ty] of tilesIn(tileRange(vis, v.level, fr, v.tile))) {
      const key = tileKey(v.level, this.frame, tx, ty);
      keep.add(key);
      if (!inRange(s.range, tx, ty)) continue;
      const rev = this.tiles.rev(v.level, this.frame, tx, ty);
      if (rev === null || this.tiles.holds(key, rev) || this.tiles.failedAt(key, rev)) continue;
      need.set(key, rev);
      if (this.loads < MAX_LOADS && this.tiles.needsLoad(key, rev)) {
        this.startLoad(v, fr, tx, ty, rev);
      }
    }
    this.tiles.evict(keep);
    return need;
  }

  private startLoad(v: EditImageView, fr: FrameRect, tx: number, ty: number, rev: number): void {
    const session = this.session;
    if (!session) return;
    const level = v.level;
    const frame = this.frame;
    const colorSpace = v.colorSpace;
    const epoch = this.colorSpaceEpoch;
    const key = tileKey(level, frame, tx, ty);
    const size = tileSize(fr, tx, ty, v.tile);
    const shownRev = v.rev;
    const fetchAt = (r: number) =>
      this.load(
        editTileUrl(session, r, level, frame, tx, ty, this.format),
        this.format,
        size.w,
        size.h,
        colorSpace,
      );
    this.tiles.startLoad(key, rev);
    this.loads++;
    // URL を組めない（あり得ない番号）ときも、読めなかったものとして扱う
    let first: Promise<TileBitmap>;
    try {
      first = fetchAt(rev);
    } catch (error) {
      first = Promise.reject(error);
    }
    first
      .catch((error: unknown) => {
        // 古い rev は Rust がもう配らない（今と直前の表示だけ。WebKit も保持していなかった）。タイルがその rev のまま
        // 変わっていなければ、いま表示している rev で同じ内容を取る（読んでいる間に表示が進んでいれば、進んだ先の rev）
        if (
          error instanceof TileHttpError &&
          error.status === 404 &&
          !this.disposed &&
          epoch === this.colorSpaceEpoch
        ) {
          const now = this.view;
          const retry = session === this.session && now?.level === level ? now.rev : shownRev;
          if (retry !== rev && this.tiles.revOf(key) === rev) return fetchAt(retry);
        }
        throw error;
      })
      .then(
        (bitmap) => {
          this.loads--;
          if (this.disposed) {
            bitmap.close();
            return;
          }
          // 色空間切替・セッション変更済みの旧世代応答は新世代の loadingRev を壊さないよう cancelLoad せず破棄し、
          // MAX_LOADS 枠が空いた直後に新世代タイルの読み込みを進める
          if (session !== this.session || epoch !== this.colorSpaceEpoch) {
            bitmap.close();
            this.pump();
            return;
          }
          this.tiles.finishLoad(key, rev, bitmap);
          this.arrived(key, rev);
        },
        (error: unknown) => {
          this.loads--;
          if (this.disposed) return;
          if (session !== this.session || epoch !== this.colorSpaceEpoch) {
            this.pump();
            return;
          }
          if (!(error instanceof TileHttpError)) console.warn('タイルを解けませんでした', error);
          this.tiles.failLoad(key, rev);
          this.arrived(key, rev);
        },
      );
  }

  /** タイル `key` の rev `rev` の読み込みが終わった（その rev を待つ仮のストロークを外し、続きを読む）。 */
  private arrived(key: string, rev: number): void {
    this.overlays.tileReady(key, rev);
    this.invalidate();
    this.pump();
  }

  private render(): void {
    const surfaces = this.surfaces;
    if (!surfaces || this.disposed) return;
    this.draw(surfaces, this.build());
  }

  private build(): Scene {
    const d = this.dpr;
    const scene: Scene = {
      width: Math.max(1, Math.round(this.stage.w * d)),
      height: Math.max(1, Math.round(this.stage.h * d)),
      colorSpace: this.view?.colorSpace ?? null,
      clip: null,
      tiles: [],
      overlays: [],
      checker: null,
    };
    const img = this.image;
    if (!img) return scene;
    // 比較表示中：表示範囲の比較タイルが揃ったら比較画像だけを描く（揃うまでは通常表示を維持して黒点滅を防ぐ）
    if (this.compareView && this.compareShown && this.buildCompareScene(scene)) {
      return scene;
    }
    const t = this.t;
    const imgRect = imageScreenRect(t, img);
    scene.clip = roundRect(scaleRect(imgRect, d));
    const v = this.view;
    if (v) {
      scene.checker = this.alpha
        ? intersect(imgRect, { x: 0, y: 0, w: this.stage.w, h: this.stage.h })
        : null;
      this.buildTiles(scene, v, img);
    }
    const visImg = visibleImageRect(t, this.stage, img, 0);
    for (const o of this.overlays.overlays()) {
      if (o.frame !== this.frame) continue;
      if (o.kind === 'gradient') {
        if (!visImg) continue;
        const vis = intersect(visImg, o.bounds);
        if (!vis) continue;
        const r = roundRect(scaleRect(toScreen(t, vis), d));
        if (r.w <= 0 || r.h <= 0) continue;
        scene.overlays.push({
          kind: 'gradient',
          overlay: o,
          vis,
          dx: r.x,
          dy: r.y,
          dw: r.w,
          dh: r.h,
          smoothing: smoothingFor(t.zoom, d, 0),
        });
        continue;
      }
      const chunks: DrawChunk[] = [];
      for (const chunk of o.chunks.values()) {
        const r = roundRect(
          scaleRect(
            toScreen(t, { x: chunk.cx * CHUNK, y: chunk.cy * CHUNK, w: CHUNK, h: CHUNK }),
            d,
          ),
        );
        chunks.push({ chunk, dx: r.x, dy: r.y, dw: r.w, dh: r.h });
      }
      scene.overlays.push({
        kind: 'stroke',
        mode: o.mode,
        softBlend: o.softBlend,
        smoothing: smoothingFor(t.zoom, d, 0),
        chunks,
      });
    }
    return scene;
  }

  private buildCompareScene(scene: Scene): boolean {
    const cv = this.compareView;
    const cs = this.compareShown;
    if (!cv || !cs) return false;
    const d = this.dpr;
    const fr = frameOf(cv, cs.frame);
    if (!fr) return false;
    const layout = this.compareLayout(cv);
    const vis = layout.visibleRect();
    const cmpTiles: DrawTile[] = [];
    let pending = 0;
    if (vis) {
      const range = tileRange(vis, cv.level, fr, cv.tile);
      for (const [tx, ty] of tilesIn(range)) {
        const key = tileKey(cv.level, cs.frame, tx, ty);
        const got = this.compareTiles.get(key);
        if (got) {
          const dest = roundRect(
            scaleRect(layout.toScreenRect(tileImageRect(cv.level, fr, tx, ty, cv.tile)), d),
          );
          cmpTiles.push({
            image: got.bitmap,
            dx: dest.x,
            dy: dest.y,
            dw: dest.w,
            dh: dest.h,
            smoothing: layout.smoothing,
            clip: null,
          });
        } else if (inRange(cs.range, tx, ty) && !this.compareTiles.failedAt(key, COMPARE_REV)) {
          pending++;
        }
      }
    }
    if (pending === 0 && (cmpTiles.length > 0 || !vis)) {
      this.compareReady = true;
    }
    if (!this.compareReady && pending > 0 && this.view) return false;
    scene.colorSpace = this.view?.colorSpace ?? cv.colorSpace;
    scene.clip = roundRect(scaleRect(layout.imageRect, d));
    scene.checker = formatCanBeTransparent(cv.format)
      ? intersect(layout.imageRect, { x: 0, y: 0, w: this.stage.w, h: this.stage.h })
      : null;
    scene.tiles = cmpTiles;
    scene.overlays = [];
    return true;
  }

  private buildTiles(scene: Scene, v: EditImageView, img: ImageModel): void {
    const t = this.t;
    const d = this.dpr;
    const fr = frameOf(v, this.frame);
    const vis = visibleImageRect(t, this.stage, img, 0);
    if (!fr || !vis) return;
    const range = tileRange(vis, v.level, fr, v.tile);
    const smoothing = smoothingFor(t.zoom, d, v.level);
    let missing = 0;
    for (const [tx, ty] of tilesIn(range)) {
      const dest = roundRect(scaleRect(toScreen(t, tileImageRect(v.level, fr, tx, ty, v.tile)), d));
      const got = this.tiles.get(tileKey(v.level, this.frame, tx, ty));
      if (got) {
        scene.tiles.push({
          image: got.bitmap,
          dx: dest.x,
          dy: dest.y,
          dw: dest.w,
          dh: dest.h,
          smoothing,
          clip: null,
        });
        continue;
      }
      missing++;
      this.fillFromFallback(scene, v, tx, ty, fr, dest);
    }
    if (!this.ready && range && missing === 0) {
      this.ready = true;
      this.emitInfo();
    }
  }

  /**
   * レベルが替わった直後：足りないタイルの箇所を、前のレベルのタイルで埋める（1 枚の画像のときだけ）。前のレベルを表示していた
   * ときから内容が変わった（rev が違う）なら使わない。そのレベルのタイルの今の rev の画像だけを使う。
   */
  private fillFromFallback(
    scene: Scene,
    v: EditImageView,
    tx: number,
    ty: number,
    fr: FrameRect,
    dest: Rect,
  ): void {
    const fb = this.fallback;
    if (!fb || fb.level === v.level || fb.rev !== v.rev || v.frames.length !== 1) return;
    const fl = fb.level;
    const s = 2 ** fl;
    const ffr: FrameRect = {
      x: 0,
      y: 0,
      w: Math.ceil(v.fullWidth / s),
      h: Math.ceil(v.fullHeight / s),
    };
    const full = tileImageRect(v.level, fr, tx, ty, v.tile);
    const smoothing = smoothingFor(this.t.zoom, this.dpr, fl);
    for (const [fx, fy] of tilesIn(tileRange(full, fl, ffr, v.tile))) {
      const got = this.tiles.get(tileKey(fl, this.frame, fx, fy));
      if (!got || got.rev !== this.tiles.rev(fl, this.frame, fx, fy)) continue;
      const r = roundRect(
        scaleRect(toScreen(this.t, tileImageRect(fl, ffr, fx, fy, v.tile)), this.dpr),
      );
      scene.tiles.push({
        image: got.bitmap,
        dx: r.x,
        dy: r.y,
        dw: r.w,
        dh: r.h,
        smoothing,
        clip: dest,
      });
    }
  }

  private emitInfo(): void {
    for (const listener of this.listeners) listener();
    const img = this.image;
    const rect = img ? imageScreenRect(this.t, img) : null;
    const level = this.view?.level ?? null;
    const key = [
      zoomPercent(this.t.zoom),
      level,
      this.ready,
      // 仮の画像を置く矩形は、画像が出そろうまでだけ追う
      !this.ready && rect ? [rect.x, rect.y, rect.w, rect.h].map(Math.round).join(',') : '',
    ].join('|');
    if (key === this.infoKey) return;
    this.infoKey = key;
    this.options.onInfo?.({ zoom: this.t.zoom, level, ready: this.ready, imageRect: rect });
  }
}
