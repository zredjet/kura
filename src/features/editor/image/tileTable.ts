/**
 * エディタのタイルの表（React の外。docs/editing.md §12.13）。
 *
 * - **rev の表**：各タイルを「最後に変わった rev」で指す。結果の `changed` が `all` なら、そのレベルのタイルはすべてその rev、
 *   `tiles` なら挙がったタイルだけをその rev にする（変わらないタイルは同じ URL のまま。undo は前の rev を返すので、
 *   前に取ったものがそのまま該当する）。
 * - **解いた画像**（ImageBitmap）を LRU で持つ。バイトの上限（既定 64 MiB）を超えたら、見えていないものから古い順に
 *   `close` して捨てる。閉じたらすべて `close` する。
 * - 読み込みの状態（読み込み中・失敗した rev）も持つ（同じものを二重に取りに行かない・404 を繰り返さない）。
 *   読み込みはキーごとに 1 本だけ（別の rev を読んでいる間は、終わるのを待ってから今の rev を読む。届く順が入れ替わらない）。
 * - 届いた画像がそのタイルの今の rev でなく、今の rev の画像をもう持っていれば捨てる（undo で rev が戻ったあとに、前に要求した
 *   別の rev が届いたとき）。今の rev の画像がなければ、前の画像より新しいので出す（今の rev が届くまで）。
 */

/** 解いたタイル（ImageBitmap など。`close` で手放す）。 */
export interface TileBitmap {
  readonly width: number;
  readonly height: number;
  close(): void;
}

/** フロントが持つタイルのバイトの上限。 */
export const TILE_BUDGET = 64 * 1024 * 1024;

/** タイルのキー（レベル・フレーム・位置）。 */
export function tileKey(level: number, frame: number, tx: number, ty: number): string {
  return `${level}/${frame}/${tx}/${ty}`;
}

interface Entry<B extends TileBitmap> {
  bitmap: B | null;
  bitmapRev: number | null;
  bytes: number;
  loadingRev: number | null;
  failedRev: number | null;
  used: number;
}

export class TileTable<B extends TileBitmap = TileBitmap> {
  /** レベルごとの「すべて」の rev（`changed: all`）。 */
  private readonly base = new Map<number, number>();
  /** そのあとに変わったタイルの rev。 */
  private readonly changed = new Map<string, number>();
  private readonly entries = new Map<string, Entry<B>>();
  private clock = 0;
  private total = 0;

  constructor(readonly budget = TILE_BUDGET) {}

  /** 持っている画像のバイト数。 */
  get bytes(): number {
    return this.total;
  }

  /** 持っている画像の数。 */
  get count(): number {
    let n = 0;
    for (const e of this.entries.values()) if (e.bitmap) n++;
    return n;
  }

  /** レベル `level` のタイルがすべて rev `rev` で変わった（最初の表示・レベルや形が変わった）。 */
  markAll(level: number, rev: number): void {
    const prefix = `${level}/`;
    for (const key of [...this.changed.keys()]) {
      if (key.startsWith(prefix)) this.changed.delete(key);
    }
    this.base.set(level, rev);
  }

  /** 挙がったタイルが rev `rev` で変わった。 */
  markTiles(
    level: number,
    frame: number,
    tiles: readonly (readonly [number, number])[],
    rev: number,
  ): void {
    for (const [tx, ty] of tiles) this.changed.set(tileKey(level, frame, tx, ty), rev);
  }

  /** タイルが最後に変わった rev（まだ知らなければ null）。 */
  rev(level: number, frame: number, tx: number, ty: number): number | null {
    return this.changed.get(tileKey(level, frame, tx, ty)) ?? this.base.get(level) ?? null;
  }

  /** キー `key` のタイルが最後に変わった rev（まだ知らなければ null）。 */
  revOf(key: string): number | null {
    const level = Number(key.slice(0, key.indexOf('/')));
    return this.changed.get(key) ?? this.base.get(level) ?? null;
  }

  /** 持っている画像（古い rev のものも返す。使った順を進める）。 */
  get(key: string): { bitmap: B; rev: number } | null {
    const e = this.entries.get(key);
    if (!e?.bitmap || e.bitmapRev === null) return null;
    e.used = ++this.clock;
    return { bitmap: e.bitmap, rev: e.bitmapRev };
  }

  /** rev `rev` の画像を持っているか。 */
  holds(key: string, rev: number): boolean {
    const e = this.entries.get(key);
    return e?.bitmap != null && e.bitmapRev === rev;
  }

  /** rev `rev` で読めなかったか（次の表示の結果まで取り直さない）。 */
  failedAt(key: string, rev: number): boolean {
    return this.entries.get(key)?.failedRev === rev;
  }

  /**
   * rev `rev` の画像を取りに行くべきか（もう持っている・その rev で失敗した・どれかの rev を読み込み中なら偽。読み込み中なら
   * 終わってから今の rev を読む）。
   */
  needsLoad(key: string, rev: number): boolean {
    const e = this.entries.get(key);
    return !e || (e.bitmapRev !== rev && e.loadingRev === null && e.failedRev !== rev);
  }

  /** 読み込み中か。 */
  isLoading(key: string): boolean {
    return (this.entries.get(key)?.loadingRev ?? null) !== null;
  }

  /** 読み込みを始めた。 */
  startLoad(key: string, rev: number): void {
    const e = this.entry(key);
    e.loadingRev = rev;
  }

  /**
   * 読めた（前の画像は閉じる）。今の rev でなく、今の rev の画像をもう持っていれば、届いた画像を閉じて捨てる。持ったら true。
   */
  finishLoad(key: string, rev: number, bitmap: B): boolean {
    const e = this.entry(key);
    if (e.loadingRev === rev) e.loadingRev = null;
    const now = this.revOf(key);
    if (now !== null && rev !== now && e.bitmap && e.bitmapRev === now) {
      if (e.bitmap !== bitmap) bitmap.close();
      return false;
    }
    if (e.bitmap && e.bitmap !== bitmap) {
      e.bitmap.close();
      this.total -= e.bytes;
    }
    e.bitmap = bitmap;
    e.bitmapRev = rev;
    e.bytes = bitmap.width * bitmap.height * 4;
    this.total += e.bytes;
    e.used = ++this.clock;
    if (e.failedRev === rev) e.failedRev = null;
    return true;
  }

  /** 読み込みをやめた（失敗のフラグは付けない）。 */
  cancelLoad(key: string, rev: number): void {
    const e = this.entries.get(key);
    if (e?.loadingRev === rev) e.loadingRev = null;
  }

  /** 読めなかった（その rev では取り直さない。次の表示の結果で `clearFailures`）。 */
  failLoad(key: string, rev: number): void {
    const e = this.entry(key);
    if (e.loadingRev === rev) e.loadingRev = null;
    e.failedRev = rev;
  }

  /** 失敗のフラグを消す（新しい表示が来たら取り直してよい）。 */
  clearFailures(): void {
    for (const e of this.entries.values()) e.failedRev = null;
  }

  /**
   * レベル `level` の画像のうち rev `rev` でないものを捨てる（レベルを替えて戻ってきたとき、ずっと前の内容を出さずに前のレベルの
   * タイルで埋めるため）。読み込み中のフラグは残す。
   */
  dropStale(level: number, rev: number): void {
    const prefix = `${level}/`;
    for (const [key, e] of this.entries) {
      if (!key.startsWith(prefix) || !e.bitmap || e.bitmapRev === rev) continue;
      e.bitmap.close();
      this.total -= e.bytes;
      e.bitmap = null;
      e.bitmapRev = null;
      e.bytes = 0;
    }
  }

  /** 上限を超えていれば、`keep`（見えているタイル）でないものから古い順に捨てる。捨てたキーを返す。 */
  evict(keep: ReadonlySet<string>): string[] {
    const dropped: string[] = [];
    if (this.total <= this.budget) return dropped;
    const candidates = [...this.entries.entries()]
      .filter(([key, e]) => e.bitmap && !keep.has(key))
      .sort((a, b) => a[1].used - b[1].used);
    for (const [key, e] of candidates) {
      if (this.total <= this.budget) break;
      e.bitmap?.close();
      this.total -= e.bytes;
      dropped.push(key);
      if (e.loadingRev === null) {
        this.entries.delete(key);
      } else {
        e.bitmap = null;
        e.bitmapRev = null;
        e.bytes = 0;
      }
    }
    return dropped;
  }

  /** すべて捨てる（画像は close）。 */
  clear(): void {
    for (const e of this.entries.values()) e.bitmap?.close();
    this.entries.clear();
    this.changed.clear();
    this.base.clear();
    this.total = 0;
  }

  private entry(key: string): Entry<B> {
    let e = this.entries.get(key);
    if (!e) {
      e = { bitmap: null, bitmapRev: null, bytes: 0, loadingRev: null, failedRev: null, used: 0 };
      this.entries.set(key, e);
    }
    return e;
  }
}
