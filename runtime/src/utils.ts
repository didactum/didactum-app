import { PROTOCOL } from './protocol.generated.js';

export function generateId(prefix: string): string {
  try {
    return `${prefix}_${crypto.randomUUID().replace(/-/g, '').slice(0, 16)}`;
  } catch {
    return `${prefix}_${Math.random().toString(36).slice(2, 10)}${Date.now().toString(36)}`;
  }
}

export const byteLength = (text: string): number => new TextEncoder().encode(text).length;

/** Same bounds the Rust side applies to untrusted JSON. */
function checkJsonBounds(value: unknown): void {
  let keys = 0;
  const walk = (v: unknown, depth: number): void => {
    if (depth > PROTOCOL.limits.jsonDepth) throw new Error('Value is nested too deeply');
    if (v === null || typeof v !== 'object') return;
    if (!Array.isArray(v)) {
      keys += Object.keys(v).length;
      if (keys > PROTOCOL.limits.jsonKeys) throw new Error('Value has too many keys');
    }
    for (const child of Object.values(v)) walk(child, depth + 1);
  };
  walk(value, 0);
}

/** JSON text of a value after checking its size and shape. */
export function toBoundedJson(value: unknown, maxBytes: number): string {
  const json = JSON.stringify(value);
  if (json === undefined) throw new Error('Value cannot be sent as JSON');
  const size = byteLength(json);
  if (size > maxBytes) throw new Error(`Value is ${size} bytes (limit ${maxBytes})`);
  checkJsonBounds(JSON.parse(json));
  return json;
}

const STORE_KEY_RE = /^[A-Za-z0-9_-]{1,64}$/;
const FORBIDDEN_STORE_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

export function validateStoreKey(key: string): void {
  if (typeof key !== 'string' || !STORE_KEY_RE.test(key) || FORBIDDEN_STORE_KEYS.has(key)) {
    throw new Error(`Invalid store key: "${key}"`);
  }
}

export function getByPath(obj: any, path: string): any {
  let curr = obj;
  for (const part of path.split('.')) {
    if (curr === null || typeof curr !== 'object') return undefined;
    curr = curr[part];
  }
  return curr;
}
