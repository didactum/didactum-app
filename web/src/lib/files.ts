// Study material the tutor can read, from the file registry in crates/protocol.

import { t } from '../i18n';
import { FILES } from './files.generated';

export const ATTACHMENT_BYTES = 64 * 1024 * 1024;

const TYPES = new Map<string, { mime: string; kind: string }>(Object.entries(FILES.types));
const TEXT_MIMES: readonly string[] = FILES.textMimeAliases;

const extensionOf = (name: string) => name.slice(name.lastIndexOf('.') + 1).toLowerCase();
const typeOf = (name: string) => (name.includes('.') ? TYPES.get(extensionOf(name)) : undefined);

/** The `accept` list for a file picker: everything studyable, or only the named kinds and extensions. */
export const acceptList = (...only: string[]): string =>
  [...TYPES]
    .filter(([ext, { kind }]) => only.length === 0 || only.includes(ext) || only.includes(kind))
    .map(([ext]) => `.${ext}`)
    .join(',');

export const ACCEPT = acceptList();

/** Why this file cannot be attached, or null. */
export function attachmentProblem(file: { name: string; size: number; type: string }): string | null {
  if (!typeOf(file.name) &&
    !/^(image|text)\//.test(file.type) &&
    !TEXT_MIMES.includes(file.type) &&
    !Object.values(FILES.types).some(({ mime }) => mime === file.type)) {
    return t('file.unsupported', { file: file.name });
  }
  if (file.size > ATTACHMENT_BYTES) return t('file.tooLarge', { file: file.name });
  if (file.size === 0) return t('file.empty', { file: file.name });
  return null;
}

export const mimeTypeOf = (file: { name: string; type: string }): string =>
  typeOf(file.name)?.mime || file.type || 'text/plain';

export async function toBase64(file: Blob): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary);
}

export function downloadText(filename: string, text: string, mime = 'text/html'): void {
  const url = URL.createObjectURL(new Blob([text], { type: `${mime};charset=utf-8` }));
  const link = document.createElement('a');
  link.href = url;
  link.download = filename;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}
