/**
 * 圧縮量のレベルの要求と取得（M18 段 5。React の外。`WaveController` が持つ）。
 *
 * - 要求：ノード（選んだコンプレッサー・リミッター、スペクトルの面のダイナミック EQ）と、作り始め位置（再生位置か、止まって
 *   いればカーソル。出力のフレーム）。作り始め位置はビン 256 のタイル 1 枚（ノードの側の 262,144 フレーム。Rust が作る
 *   メーターのタイルの境）ごとにしか替えない（再生の間に要求を替え続けない）。
 * - 表示の結果の `dynamics` を受けたら、選んだレベルのストアにあるタイルのうち見えている区間のものと、作り始め位置の近くの
 *   ビン 256 のタイル（メーター）を取る。ストアから追い出されていた（404）なら、表示を再要求する（`onStale`）。
 * - 尺（12・24・48 dB）はキーごとに全体の最も深い量で決め、作っている間は深くなるだけ。キーが替わっても、新しいキーの全体の量が
 *   届く（`complete`）までは前の尺から深くなるだけ。
 * - 同じノードでキーが替わったら（引数の編集操作・上流の編集操作）、前のキーの状態を前の層に残し、新しいキーの列がない部分は前のキーの手元の
 *   タイルで埋める（操作中は新しいキーで作らないので、画面は前のキーの画像のまま。design.md「ダイナミクス」）。
 */

import type { EditDynamicsDto, EditDynamicsRequestDto, EditSeriesSlotDto } from '../../../ipc/edit';
import { editDynUrl } from '../../../ipc/media';
import {
  DYN_BINS,
  DYN_TILE_BINS,
  type DynSample,
  dynSampleAt,
  DynTileCache,
  dynTileRange,
  type GrScale,
  grScale,
  outSpanToNode,
  outToNode,
  parseEditDynTile,
} from './dynTiles';

/** 同時に取るタイルの数。 */
const MAX_LOADS = 4;
/** 作り始め位置を替える刻み（ビン 256 のタイル 1 枚のフレーム）。 */
export const ANCHOR_STEP = (DYN_BINS[0] ?? 256) * DYN_TILE_BINS;

export interface DynFeedOptions {
  /** 取る API（2xx でなければ投げる。404 は `status` を持つ）。 */
  fetch(url: string): Promise<ArrayBuffer>;
  /** タイルが届いた・状態が替わった（描き直す）。 */
  onChange?(): void;
  /** ストアから追い出されていた（表示を再要求する）。 */
  onStale?(): void;
}

/** 見ている区間（出力の小数のフレーム）。 */
interface Span {
  start: number;
  span: number;
}

export class DynamicsFeed {
  readonly cache = new DynTileCache();
  private session: string | null = null;
  private node: number | null = null;
  private anchor: number | null = null;
  private info: EditDynamicsDto | null = null;
  /** 前のキーの状態（同じノードでキーが替わったとき。新しいキーの列がない部分を埋める）。 */
  private prev: EditDynamicsDto | null = null;
  private scaleState: { key: string; value: GrScale } | null = null;
  private readonly loading = new Set<string>();
  private readonly failed = new Set<string>();
  private loads = 0;
  private lastWindow: Span | null = null;
  private disposed = false;

  constructor(private readonly options: DynFeedOptions) {}

  setSession(session: string | null): void {
    if (this.session === session) return;
    this.session = session;
    this.info = null;
    this.prev = null;
    this.scaleState = null;
    this.cache.clear();
    this.failed.clear();
  }

  /** 要求するノード（替わったら true）。 */
  setNode(node: number | null): boolean {
    if (this.node === node) return false;
    this.node = node;
    this.info = null;
    this.prev = null;
    this.scaleState = null;
    this.options.onChange?.();
    return true;
  }

  /** 作り始め位置（出力のフレーム。刻みをまたいだときだけ替えて true）。 */
  setAnchor(frame: number | null): boolean {
    const f = frame === null || !Number.isFinite(frame) ? null : Math.max(0, Math.floor(frame));
    const old = this.anchor;
    if (f === null || old === null) {
      if (f === old) return false;
      this.anchor = f;
      return true;
    }
    const step = (x: number) => Math.floor(this.nodeFrame(x) / ANCHOR_STEP);
    if (step(f) === step(old)) return false;
    this.anchor = f;
    return true;
  }

  /** 出力のフレームをノードの側にコピーする（状態がない・コピーの外ならそのまま）。 */
  private nodeFrame(frame: number): number {
    const map = this.info?.map;
    return (map ? outToNode(map, frame) : null) ?? frame;
  }

  /** 表示の要求（`width` は面の幅の CSS px）。ノードがなければ null。 */
  request(width: number): EditDynamicsRequestDto | null {
    if (this.node === null) return null;
    return {
      node: this.node,
      width: Math.max(1, Math.round(Number.isFinite(width) ? width : 1)),
      anchor: this.anchor,
    };
  }

  /** 要求しているノード。 */
  get target(): number | null {
    return this.node;
  }

  /** 今の状態（要求したノードのものだけ）。 */
  get state(): EditDynamicsDto | null {
    return this.info;
  }

  /** 前のキーの状態（新しいキーの列がない部分を埋める。なければ null）。 */
  get previous(): EditDynamicsDto | null {
    return this.info && this.prev && this.prev.key !== this.info.key ? this.prev : null;
  }

  /** 尺（12・24・48 dB）。 */
  get scale(): GrScale {
    return this.scaleState?.value ?? 12;
  }

  /**
   * 表示の結果の `dynamics` を受ける（`solving` はストリーミング求解の間か。その間は保持用の計画にノードがなく null が来るので、前の状態を
   * 残して同じノードの画像を出し続ける）。
   */
  apply(info: EditDynamicsDto | null, solving = false): void {
    if (this.disposed) return;
    const next = info && info.node === this.node ? info : null;
    if (info === null && solving && this.info?.node === this.node) {
      this.pump();
      return;
    }
    const cur = this.info;
    if (!next) {
      this.prev = null;
    } else if (cur && cur.key !== next.key) {
      // 前のキーの画像を残す（作ったものがなければ、その前の層のまま。新しいキーが前の層のキーなら入れ替える）
      const drawn = cur.ready.length > 0 || cur.fine.length > 0;
      if (drawn) this.prev = cur;
      else if (this.prev?.key === next.key) this.prev = null;
    }
    this.info = next;
    this.failed.clear();
    if (next) {
      const s = next.extent === null ? null : grScale(next.extent.low);
      const st = this.scaleState;
      if (st === null) {
        if (s !== null) this.scaleState = { key: next.key, value: s };
      } else if (st.key !== next.key && next.complete) {
        // 新しいキーの全体の量が届いた
        if (s !== null) this.scaleState = { key: next.key, value: s };
      } else if (s !== null && s > st.value) {
        // 深くなるだけ（キーが替わって全体がまだなら、キーは前のまま：届いたときに決め直す）
        this.scaleState = { key: st.key, value: s };
      }
    }
    this.options.onChange?.();
    this.pump();
  }

  /** 足りないタイルを取りに行く（`window` は見ている区間。省けば前の区間）。 */
  pump(window?: Span): void {
    if (window) this.lastWindow = window;
    const info = this.info;
    const session = this.session;
    if (this.disposed || !info || !session) return;
    const wants: [number, number][] = [];
    for (const r of info.fine)
      for (let t = r.start; t < r.end; t++) wants.push([DYN_BINS[0] ?? 256, t]);
    const w = this.lastWindow;
    if (w) {
      for (const [a, b] of outSpanToNode(info.map, w.start, w.start + w.span)) {
        const [t0, t1] = dynTileRange(a, b, info.bin, info.frames);
        for (const r of info.ready) {
          for (let t = Math.max(t0, r.start); t < Math.min(t1, r.end); t++)
            wants.push([info.bin, t]);
        }
      }
    }
    for (const [bin, tile] of wants) {
      if (this.loads >= MAX_LOADS) break;
      this.load(session, info.key, bin, tile);
    }
  }

  private load(session: string, key: string, bin: number, tile: number): void {
    const id = DynTileCache.id(key, bin, tile);
    if (this.cache.peek(key, bin, tile) || this.loading.has(id) || this.failed.has(id)) return;
    let url: string;
    try {
      url = editDynUrl(session, key, bin, tile);
    } catch {
      return;
    }
    this.loading.add(id);
    this.loads++;
    this.options
      .fetch(url)
      .then((buf) => {
        if (this.disposed) return;
        const parsed = parseEditDynTile(buf);
        if (!parsed || parsed.bin !== bin || parsed.tile !== tile) {
          this.failed.add(id);
          return;
        }
        this.cache.put(key, parsed);
        this.options.onChange?.();
      })
      .catch((e: unknown) => {
        if (this.disposed) return;
        this.failed.add(id);
        // ストアから追い出されていた：表示を再要求する（作り直して ready に入れる）
        if ((e as { status?: number } | null)?.status === 404 && this.info?.key === key) {
          this.options.onStale?.();
        }
      })
      .finally(() => {
        this.loading.delete(id);
        this.loads--;
        if (!this.disposed) this.pump();
      });
  }

  /** 出力のフレーム `frame` の列（メーター・伝達の曲線の点・今の利得。なければ null）。 */
  sampleAt(frame: number): DynSample | null {
    return this.readAt(frame)?.sample ?? null;
  }

  /**
   * 出力のフレーム `frame` の列と、その系列の並び（今のキーになければ前のキーの手元のタイルから。並びは読んだキーのもの）。
   */
  readAt(frame: number): { sample: DynSample; layout: EditSeriesSlotDto[] } | null {
    for (const info of [this.info, this.previous]) {
      if (!info) continue;
      const at = outToNode(info.map, frame);
      if (at === null) continue;
      const sample = dynSampleAt(this.cache, info.key, info.frames, Math.floor(at));
      if (sample) return { sample, layout: info.layout };
    }
    return null;
  }

  dispose(): void {
    this.disposed = true;
    this.loading.clear();
  }
}
