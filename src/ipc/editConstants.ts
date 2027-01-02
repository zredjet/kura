/**
 * エディタの操作カタログ定数（`EDIT_OPS` 54 KB・`EQ_LIMITS`）。
 * 初期チャンクへ巻き込まないよう、`src/ipc/edit.ts` のコマンド関数とは別ファイルで保持する。
 */

import type { OpDescriptor } from './generated/edit';
import { EDIT_OPS, EQ_LIMITS } from './generated/editConstants';

export { EDIT_OPS, EQ_LIMITS };

/**
 * 操作のカタログ（`EDIT_OPS` を型の付いた配列として読む。`as const` の定数は読み取り専用の字面の型なので、引数パネルが
 * 汎用に扱えるよう記述の型にする）。
 */
export const EDIT_CATALOG: readonly OpDescriptor[] = EDIT_OPS as unknown as readonly OpDescriptor[];
