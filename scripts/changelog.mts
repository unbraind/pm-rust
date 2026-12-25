/** Run the pinned changelog recipe without requiring just on npm workflow runners. */
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { delimiter, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const justfile = readFileSync(new URL('../justfile', import.meta.url), 'utf8');

/** Read a required literal from the justfile shared with release automation. */
function constant(name: string): string {
  const value = justfile.match(new RegExp(`^${name} := "([^"\\r\\n]+)"$`, 'm'))?.[1];
  if (!value) throw new Error(`Missing changelog constant: ${name}`);
  return value;
}

/** Read the package version without accepting a dependency version as the release. */
function crateVersion(): string {
  const value = readFileSync(new URL('../Cargo.toml', import.meta.url), 'utf8')
    .split(/^\[package\]\s*$/m)[1]?.split(/^\[/m)[0]?.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
  if (!value) throw new Error('Missing package version in Cargo.toml');
  return value;
}

/** The committed manifest and lockfile. An update can change only a nested package, and `npm ci` refuses a mismatch of the two. */
function committedTools(): string {
  return ['package.json', 'package-lock.json'].map(file => readFileSync(join(tools, file), 'utf8')).join('\n');
}

/** Install the locked tools unless they are current. Standard output stays free for release notes. */
function installTools(): void {
  const committed = committedTools();
  if (existsSync(generator) && existsSync(installedFrom) && readFileSync(installedFrom, 'utf8') === committed) return;
  // `npm run` hands a user's allow-scripts setting on as if it were an option, and `npm ci` refuses that option.
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => name.toLowerCase() !== 'npm_config_allow_scripts'));
  // Windows needs a shell for npm.cmd and joins the arguments unquoted, so the folder is the working directory, not an argument.
  const result = spawnSync(windows ? 'npm.cmd' : 'npm', ['ci', '--ignore-scripts', '--no-audit', '--no-fund'],
    { cwd: tools, env, stdio: ['ignore', 2, 2], shell: windows });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`npm ci failed in ${tools}`);
  writeFileSync(installedFrom, committed);
}

const windows = process.platform === 'win32';
const tools = join(root, 'tools', 'changelog');
const modules = join(tools, 'node_modules');
// `npm ci` empties node_modules first, so an interrupted installation leaves no copy behind.
const installedFrom = join(modules, '.installed-from');
const generator = join(modules, 'pm-changelog', 'dist', 'cli.js');
const [mode, ...extra] = process.argv.slice(2);
const flags = mode === 'full' ? [
  '--mode', 'replace', '--output', 'CHANGELOG.md', '--all-release-tags',
  '--release-version', crateVersion(),
  '--date', constant('CHANGELOG_DATE'), ...extra,
] : process.argv.slice(2);
if (flags.some(flag => ['--all-release-tags', '--since-previous-tag', '--until-release-tag'].includes(flag))
    && spawnSync('git', ['rev-parse', '--show-toplevel'], { cwd: root, stdio: 'ignore' }).status !== 0) {
  console.error('Changelog generation from release tags needs a git repository and an available Git executable; .agents/pm cannot resolve one. Tracker reads and writes still work without git.');
  process.exit(1);
}
installTools();
const result = spawnSync(process.execPath, [
  generator, '--pm-root', '.agents/pm',
  '--pm-arg=--output-budget', '--pm-arg=unbounded',
  '--pm-arg=--output-limit', '--pm-arg=unbounded',
  '--item-url-base', constant('ITEM_URL_BASE'), '--respect-item-release',
  '--conventional', '--include-links', '--item-ref-style', 'toon', '--include-metadata',
  ...flags,
], { cwd: root, stdio: 'inherit', env: { ...process.env, PATH: join(modules, '.bin') + delimiter + (process.env.PATH ?? '') } });
if (result.error) throw result.error;
process.exitCode = result.status ?? 1;
