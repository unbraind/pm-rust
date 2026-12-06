import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { CRASH_ORACLE_VERSION } from './crash-harness.mts';

/** All oracle consumers must certify the same exact published version. */
test('crash harness and differential oracle pins never diverge', () => {
  for (const directory of ['oracle', 'bench-oracle']) {
    const manifest = JSON.parse(readFileSync(new URL(`../tests/${directory}/package.json`, import.meta.url), 'utf8')) as { dependencies: Record<string, string> };
    assert.equal(CRASH_ORACLE_VERSION, manifest.dependencies['@unbrained/pm-cli'], directory);
  }
});
