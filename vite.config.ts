import react from '@vitejs/plugin-react';
import { configDefaults, defineConfig } from 'vitest/config';

const BASE_TEST_EXCLUDE = [...configDefaults.exclude, '.claude/**'];

// DOM・ブラウザ API（document / window / KeyboardEvent / requestAnimationFrame）に依存する TS テストは
// `*.dom.test.ts` の命名規約で `jsdom` プロジェクトへ自動配分する（`SPEC-DEV-004`・ADR-298）。
// 注意: `.test.ts` に `// @vitest-environment jsdom` を書かないこと（`node` 側の `setupFiles: []` が使われる）。
// DOM が要るテストは `*.dom.test.ts` または `*.test.tsx` にして `setupFiles` を読み込む。

// Tauri 向けの設定（https://v2.tauri.app/start/frontend/vite/）
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    // 1420（Tauri の既定）は他のプロジェクトとぶつかりやすいので変えている
    port: 1430,
    strictPort: true,
    watch: { ignored: ['**/src-tauri/**', '**/crates/**', '**/target/**', '**/.claude/**'] },
  },
  envPrefix: ['VITE_', 'TAURI_ENV_'],
  build: {
    // macOS 26 の WKWebView（Safari 26 相当）
    target: 'safari18',
  },
  test: {
    // CSS を実際に処理する（`?raw` 読込の styles.test.ts / ImageMlSubjectStage4.test.tsx や toHaveStyle のため）。
    // 両プロジェクトで css 設定をそろえ、Vitest 5 の sharedViteServer を有効に保つ。
    css: true,
    // 別の作業の worktree（.claude/worktrees）のテストは取得しない
    exclude: BASE_TEST_EXCLUDE,
    projects: [
      {
        extends: true,
        test: {
          name: 'node',
          environment: 'node',
          setupFiles: [],
          include: ['src/**/*.test.ts', 'scripts/**/*.test.mjs'],
          exclude: [...BASE_TEST_EXCLUDE, 'src/**/*.dom.test.ts'],
        },
      },
      {
        extends: true,
        test: {
          name: 'jsdom',
          environment: 'jsdom',
          setupFiles: ['./src/test/setup.ts'],
          include: ['src/**/*.test.tsx', 'src/**/*.dom.test.ts'],
          exclude: BASE_TEST_EXCLUDE,
        },
      },
    ],
  },
});
