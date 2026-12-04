import tseslint from 'typescript-eslint';

export default tseslint.config(
  { files: ['scripts/ci-*.mts', 'scripts/crash-*.mts', 'scripts/context-real*.mts', 'scripts/native-adapter-*.mts', 'scripts/perf-revert-proof.mts'], extends: [tseslint.configs.recommended],
    rules: { '@typescript-eslint/no-non-null-assertion': 'off' } },
  { files: ['scripts/context-proof-*.mts', 'scripts/context-feature-revert.mts', 'scripts/context-windows-job.mts', 'scripts/context-revert-helpers.mts'],
    extends: [tseslint.configs.recommended], rules: { '@typescript-eslint/no-non-null-assertion': 'off' } },
);
