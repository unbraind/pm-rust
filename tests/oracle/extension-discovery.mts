/** Observe the locked published extension loader without executing fixture packages. */
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const [packageRoot, pmRoot] = process.argv.slice(2);
const { discoverExtensions } = await import(
  pathToFileURL(join(packageRoot, 'dist/core/extensions/loader.js')).href
);
const settings = JSON.parse(await readFile(join(pmRoot, 'settings.json'), 'utf8'));
const result = await discoverExtensions({ pmRoot, settings, ignoreGlobalExtensions: true });
console.log(JSON.stringify({
  enabled: result.configured_enabled,
  disabled: result.configured_disabled,
  overrides: result.effective.flatMap((extension) => extension.contributions?.service_overrides ?? []),
}));
