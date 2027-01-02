/**
 * 検索クエリ言語の定数ファサード（`SPEC-IPC-002`・ADR-299）。
 *
 * `src/ipc/search.ts` は複数のテストで丸ごとモックされるため、純粋な定数表（`QUERY_FIELD_NAMES`・
 * `QUERY_SYMBOLS`）を独立モジュールへ切り出して `bindings.ts` からの直接 import をなくす。
 */

import { QUERY_FIELD_NAMES, QUERY_SYMBOLS } from './generated/constants';

export { QUERY_FIELD_NAMES, QUERY_SYMBOLS };
