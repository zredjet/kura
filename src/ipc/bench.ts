/**
 * ベンチマーク記録の IPC ラッパー（`SPEC-IPC-003`・ADR-299）。
 */

import { commands } from './generated/bench';

/** スクロール計測などの結果を Rust 側のログへ送る（計測・通信失敗で画面を止めない非例外契約）。 */
export async function benchReport(name: string, result: string): Promise<void> {
  try {
    await commands.benchReport(name, result);
  } catch {
    // WebView 外での実行や通信例外でも画面処理を止めない（SPEC-IPC-003）
  }
}
