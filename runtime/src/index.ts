import { BRAND } from './brand.generated.js';
import { applyDocumentLocale } from './i18n.js';
import { BrowserRuntime } from './sdk.js';
import type { IframeBootstrap } from './types.js';

try {
  const boot = (window as any)[BRAND.RUNTIME_BOOT_GLOBAL] as Partial<IframeBootstrap> | undefined;
  applyDocumentLocale(boot);
  Object.defineProperty(window, BRAND.RUNTIME_GLOBAL, {
    value: new BrowserRuntime(boot),
    enumerable: true,
  });
} catch (err) {
  // The page itself must keep working without the SDK.
  console.error(err);
}
