import { createRequire, registerHooks } from 'node:module';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

import type { formatBuiltInOutput } from './node_modules/@unbrained/pm-cli/dist/core/output/output.js';
import type { cloneEmptyReplayDocument, replayHash } from './node_modules/@unbrained/pm-cli/dist/core/history/replay.js';
import type { claimNextFromRecommendations } from './node_modules/@unbrained/pm-cli/dist/sdk/lifecycle/claim.js';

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

/** Expose the private candidate walk without changing its code or inputs. */
export async function oracleRankedClaim(packageRoot: string): Promise<typeof claimNextFromRecommendations> {
  const chunk = pathToFileURL(join(packageRoot, 'dist/cli-bundle/chunks/chunk-K23HOJJV.js')).href;
  const hooks = registerHooks({
    load(url, context, next) {
      const loaded = next(url, context);
      if (url !== chunk) return loaded;
      const source = typeof loaded.source === 'string' ? loaded.source : new TextDecoder().decode(loaded.source ?? undefined);
      return { ...loaded, source: source + '\nexport { zx as claimNextFromRecommendations };\n' };
    },
  });
  try {
    const module = await import(chunk) as { claimNextFromRecommendations: typeof claimNextFromRecommendations };
    return module.claimNextFromRecommendations;
  } finally { hooks.deregister(); }
}
