import { describe, expect, it, vi } from 'vitest';

vi.mock('./generated/bench', () => ({
  commands: {
    benchReport: vi.fn(),
  },
}));

import { benchReport } from './bench';
import { commands } from './generated/bench';

describe('benchReport (SPEC-IPC-003 非例外契約)', () => {
  it('正常応答・型付きエラー・非同期 reject・同期 throw のいずれでも例外を投げずに完了する', async () => {
    vi.mocked(commands.benchReport).mockResolvedValueOnce({ status: 'ok', data: null });
    await expect(benchReport('scroll', '{"fps":60}')).resolves.toBeUndefined();

    vi.mocked(commands.benchReport).mockResolvedValueOnce({
      status: 'error',
      error: { code: 'Internal', message: 'fail' },
    });
    await expect(benchReport('scroll', '{}')).resolves.toBeUndefined();

    vi.mocked(commands.benchReport).mockRejectedValueOnce(new Error('transport failed'));
    await expect(benchReport('scroll', '{}')).resolves.toBeUndefined();

    vi.mocked(commands.benchReport).mockImplementationOnce(() => {
      throw new Error('sync invoke failure');
    });
    await expect(benchReport('scroll', '{}')).resolves.toBeUndefined();
  });
});
