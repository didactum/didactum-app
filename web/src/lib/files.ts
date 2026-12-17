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

export async function readFileText(file: Blob): Promise<string> {
  if (typeof file.text === 'function') return file.text();
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result : '');
    reader.onerror = () => reject(reader.error ?? new Error('failed to read file'));
    reader.readAsText(file);
  });
}

export async function toBase64(file: Blob): Promise<string> {
  const buf =
    typeof file.arrayBuffer === 'function'
      ? await file.arrayBuffer()
      : await new Promise<ArrayBuffer>((resolve, reject) => {
          const reader = new FileReader();
          reader.onload = () => resolve(reader.result as ArrayBuffer);
          reader.onerror = () => reject(reader.error ?? new Error('failed to read file'));
          reader.readAsArrayBuffer(file);
        });
  const bytes = new Uint8Array(buf);
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary);
}

function triggerDownload(filename: string, blob: Blob): void {
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = filename;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

export function downloadText(filename: string, text: string, mime = 'text/html'): void {
  triggerDownload(filename, new Blob([text], { type: `${mime};charset=utf-8` }));
}

export function downloadBase64(filename: string, dataBase64: string, mime: string): void {
  const binary = atob(dataBase64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  triggerDownload(filename, new Blob([bytes], { type: mime }));
}

function parseDelimitedRows(text: string, delimiter: string): string[][] | null {
  const rows: string[][] = [];
  let row: string[] = [];
  let field = '';
  let inQuotes = false;
  let started = false;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i]!;
    if (inQuotes) {
      if (ch === '"') {
        if (text[i + 1] === '"') {
          field += '"';
          i += 1;
        } else {
          inQuotes = false;
        }
      } else {
        field += ch;
      }
      continue;
    }
    if (!started && ch === '"') {
      inQuotes = true;
      started = true;
    } else if (ch === delimiter) {
      row.push(field);
      field = '';
      started = false;
    } else if (ch === '\r' || ch === '\n') {
      if (ch === '\r' && text[i + 1] === '\n') i += 1;
      row.push(field);
      if (row.some((c) => c.trim() !== '')) rows.push(row);
      row = [];
      field = '';
      started = false;
    } else {
      field += ch;
      started = true;
    }
  }
  if (inQuotes) return null;
  if (started || row.length > 0) {
    row.push(field);
    if (row.some((c) => c.trim() !== '')) rows.push(row);
  }
  return rows;
}

/** Detects `.apkg` packages and valid 2/3-column CSV/TSV flashcard decks on drop without needing AI. */
export function detectDeckCandidate(
  file: { name: string; size: number },
  text?: string,
): { format: 'apkg' | 'tsv' | 'csv'; cardCount?: number } | null {
  const ext = extensionOf(file.name);
  if (file.size <= 0 || file.size > ATTACHMENT_BYTES) return null;
  if (ext === 'apkg') return { format: 'apkg' };
  if ((ext !== 'tsv' && ext !== 'csv') || text === undefined) return null;

  const clean = text.replace(/^\uFEFF/, '');
  const lines = clean.split(/\r?\n/);
  let sep = ext === 'tsv' ? '\t' : ',';
  let bodyStart = 0;
  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i]!.trim();
    if (!trimmed) {
      bodyStart = i + 1;
      continue;
    }
    if (trimmed.startsWith('#')) {
      bodyStart = i + 1;
      const m = /^#separator:\s*(\S+)/i.exec(trimmed);
      if (m) {
        const val = m[1]!.toLowerCase();
        if (val === 'tab' || val === '\\t') sep = '\t';
        else if (val === 'comma' || val === ',') sep = ',';
        else if (val === 'semicolon' || val === ';') sep = ';';
      }
      continue;
    }
    break;
  }

  const rows = parseDelimitedRows(lines.slice(bodyStart).join('\n'), sep);
  if (!rows || rows.length === 0) return null;

  let start = 0;
  const first = rows[0]!;
  if (
    first.length >= 2 &&
    first.length <= 4 &&
    /^(front|term|question|word|prompt)$/i.test(first[0]!.trim()) &&
    /^(back|definition|answer|meaning|translation)$/i.test(first[1]!.trim())
  ) {
    start = 1;
  }

  let cardCount = 0;
  for (let i = start; i < rows.length; i += 1) {
    const row = rows[i]!;
    if (row.length < 2 || row.length > 3) return null;
    if (row[0]!.trim() && row[1]!.trim()) cardCount += 1;
  }
  return cardCount > 0 ? { format: ext, cardCount } : null;
}
