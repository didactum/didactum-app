import preact from '@preact/preset-vite';
import { defineConfig } from 'vite';

declare const process: { env: Record<string, string | undefined> };

// `DIDACTUM_BIND` points `npm run dev` at a running headless server.
const backend = `http://${process.env.DIDACTUM_BIND ?? '127.0.0.1:18430'}`;

export default defineConfig({
  plugins: [preact()],
  build: { sourcemap: false, target: 'es2022' },
  server: {
    proxy: { '/api': { target: backend } },
  },
});
