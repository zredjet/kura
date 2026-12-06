/**
 * 圧縮量の段の頼みと取得（M18 段 5。React の外。`WaveController` が持つ）。
 *
 * - 頼み：ノード（選んだコンプレッサー・リミッター、スペクトルの面のダイナミック EQ）と、作り始める所（再生位置か、止まって
 *   いればカーソル。出力のフレーム）。作り始める所はビン 256 のタイル 1 枚（262,144 フレーム）ごとにしか替えない（再生の
 *   間に頼みを替え続けない）。
 * - 表示の結果の `dynamics` を受けたら、選んだ段の置き場にあるタイルのうち見えている区間のものと、作り始める所の近くの
 *   ビン 256 のタイル（メーター）を取る。置き場から追い出されていた（404）なら、表示を頼み直す（`onStale`）。
 * - 尺（12・24・48 dB）は鍵ごとに全体の最も深い量で決め、作っている間は深くなるだけ。鍵が替わっても、新しい鍵の全体の量が
 *   届くまでは前の尺のまま。
 */

import type { EditDynamicsDto, EditDynamicsRequestDto } from '../../../ipc/edit';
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
/** 作り始める所を替える刻み（ビン 256 のタイル 1 枚のフレーム）。 */
export const ANCHOR_STEP = (DYN_BINS[0] ?? 256) * DYN_TILE_BINS;

export interface DynFeedOptions {
  /** 取る口（2xx でなければ投げる。404 は `status` を持つ）。 */
  fetch(url: string): Promise<ArrayBuffer>;
  /** タイルが届いた・状態が替わった（描き直す）。 */
  onChange?(): void;
  /** 置き場から追い出されていた（表示を頼み直す）。 */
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
    this.scaleState = null;
    this.cache.clear();
    this.failed.clear();
  }

  /** 頼むノード（替わったら true）。 */
  setNode(node: number | null): boolean {
    if (this.node === node) return false;
    this.node = node;
    this.info = null;
    this.scaleState = null;
    this.options.onChange?.();
    return true;
  }

  /** 作り始める所（出力のフレーム。刻みをまたいだときだけ替えて true）。 */
  setAnchor(frame: number | null): boolean {
    const f = frame === null || !Number.isFinite(frame) ? null : Math.max(0, Math.floor(frame));
    const old = this.anchor;
    if (f === null || old === null) {
      if (f === old) return false;
      this.anchor = f;
      return true;
    }
    if (Math.floor(f / ANCHOR_STEP) === Math.floor(old / ANCHOR_STEP)) return false;
    this.anchor = f;
    return true;
  }

  /** 表示の頼み（`width` は面の幅の CSS px）。ノードがなければ null。 */
  request(width: number): EditDynamicsRequestDto | null {
    if (this.node === null) return null;
    return {
      node: this.node,
      width: Math.max(1, Math.round(Number.isFinite(width) ? width : 1)),
      anchor: this.anchor,
    };
  }

  /** 頼んでいるノード。 */
  get target(): number | null {
    return this.node;
  }

  /** 今の状態（頼んだノードのものだけ）。 */
  get state(): EditDynamicsDto | null {
    return this.info;
  }

  /** 尺（12・24・48 dB）。 */
  get scale(): GrScale {
    return this.scaleState?.value ?? 12;
  }

  /**
   * 表示の結果の `dynamics` を受ける（`solving` は流し解きの間か。その間は握る計画にノードがなく null が来るので、前の状態を
   * 残して同じノードの絵を出し続ける）。
   */
  apply(info: EditDynamicsDto | null, solving = false): void {
    if (this.disposed) return;
    const next = info && info.node === this.node ? info : null;
    if (info === null && solving && this.info?.node === this.node) {
      this.pump();
      return;
    }
    this.info = next;
    this.failed.clear();
    if (next) {
      const s = next.extent === null ? null : grScale(next.extent.low);
      const st = this.scaleState;
      if (st === null) {
        if (s !== null) this.scaleState = { key: next.key, value: s };
      } else if (st.key !== next.key) {
        if (s !== null) this.scaleState = { key: next.key, value: s };
      } else if (s !== null && s > st.value) {
        this.scaleState = { key: next.key, value: s };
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
        // 置き場から追い出されていた：表示を頼み直す（作り直して ready に入れる）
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
    const info = this.info;
    if (!info) return null;
    const at = outToNode(info.map, frame);
    if (at === null) return null;
    return dynSampleAt(this.cache, info.key, info.frames, Math.floor(at));
  }

  dispose(): void {
    this.disposed = true;
    this.loading.clear();
  }
}
