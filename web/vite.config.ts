import preact from '@preact/preset-vite';
import { defineConfig, type Plugin } from 'vite';
import { BRAND, PRODUCT } from './src/brand.generated';

declare const process: { env: Record<string, string | undefined> };

/** The page's own name, icon and hot-update scheme, which the scripts are too late to set. */
const brandPage: Plugin = {
  name: 'brand-page',
  transformIndexHtml: (html) =>
    html
      .replace(/<title>[^<]*/, `<title>${BRAND.DISPLAY}`)
      .replace(/data-hot="[^"]*"/, `data-hot="${BRAND.HOT_SCHEME}"`)
      .replace(/href="\/icon\.svg"/, (own) => (PRODUCT.modes.includes('study') ? own : `href="${BRAND.MARK_URI}"`)),
};

// `<PREFIX>_BIND` points `npm run dev` at a running headless server.
const backend = `http://${process.env[`${BRAND.ENV_PREFIX}_BIND`] ?? '127.0.0.1:18430'}`;

export default defineConfig({
  plugins: [preact(), brandPage],
  build: { sourcemap: false, target: 'es2022' },
  server: {
    proxy: { '/api': { target: backend } },
  },
});
