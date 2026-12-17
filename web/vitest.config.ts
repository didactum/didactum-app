import { defineConfig } from 'vitest/config';

export default defineConfig({
  // The Cast sender test reads the page template from scripts/.
  server: { fs: { allow: ['..'] } },
  esbuild: { jsx: 'automatic', jsxImportSource: 'preact' },
  test: {
    include: ['tests/**/*.test.{ts,tsx}'],
    environment: 'node',
    restoreMocks: true,
  },
});
