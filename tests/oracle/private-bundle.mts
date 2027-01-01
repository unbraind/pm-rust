import { createRequire } from 'node:module';
import { join } from 'node:path';

import type { formatBuiltInOutput } from './node_modules/@unbrained/pm-cli/dist/core/output/output.js';
import type { cloneEmptyReplayDocument, replayHash } from './node_modules/@unbrained/pm-cli/dist/core/history/replay.js';

const require = createRequire(import.meta.url);

/** Use the pinned oracle's private helpers for exact replay and wire comparisons. */
export function oraclePrivateBundle(packageRoot: string) {
  // 2026.12.31 keeps these helpers in one runtime chunk, outside the public SDK.
  const { Bb, Cb, Oe } = require(join(packageRoot, 'dist/cli-bundle/chunks/chunk-SZ5J2QNF.js')) as {
    Bb: typeof cloneEmptyReplayDocument;
    Cb: typeof replayHash;
    Oe: typeof formatBuiltInOutput;
  };
  return { cloneEmptyReplayDocument: Bb, replayHash: Cb, formatBuiltInOutput: Oe };
}
