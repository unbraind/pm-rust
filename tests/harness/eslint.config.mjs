import tseslint from 'typescript-eslint';

export default tseslint.config(
  { files: ['scripts/ci-*.mts', 'scripts/crash-*.mts', 'scripts/context-real*.mts', 'scripts/native-adapter-*.mts', 'scripts/perf-revert-proof.mts'], extends: [tseslint.configs.recommended],
    rules: { '@typescript-eslint/no-non-null-assertion': 'off' } },
);
