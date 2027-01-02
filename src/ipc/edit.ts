/**
 * 画像・音声エディタの IPC ファサード（M12・ADR-304）。
 *
 * 型定義・セッション操作・解析/ML/選択ツールを `src/ipc/edit/{types,session,tools}.ts` へ責務分割し、
 * 既存 import 経路の 100% 互換を維持する薄い再エクスポート窓口を提供する。
 */

export * from './edit/session';
export * from './edit/tools';
export * from './edit/types';
