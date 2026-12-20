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

const MAX_DROP_DEPTH = 16;
const MAX_DROP_FILES = 250;
const IGNORED_ENTRY_NAMES = new Set(['__MACOSX', 'Thumbs.db']);

const shouldSkipEntry = (name: string) =>
  !name || name.startsWith('.') || name.startsWith('~$') || IGNORED_ENTRY_NAMES.has(name);

interface DropEntry {
  isFile: boolean;
  isDirectory: boolean;
  name: string;
  file?: (success: (file: File) => void, error?: (err: unknown) => void) => void;
  createReader?: () => {
    readEntries: (success: (entries: DropEntry[]) => void, error?: (err: unknown) => void) => void;
  };
}

function readAllDirectoryEntries(entry: DropEntry): Promise<DropEntry[]> {
  const reader = entry.createReader?.();
  if (!reader) return Promise.resolve([]);
  return new Promise((resolve) => {
    const all: DropEntry[] = [];
    const nextBatch = () => {
      reader.readEntries(
        (batch) => {
          if (!batch.length) {
            all.sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' }));
            resolve(all);
            return;
          }
          all.push(...batch);
          nextBatch();
        },
        () => resolve(all),
      );
    };
    nextBatch();
  });
}

function readEntryFile(entry: DropEntry): Promise<File | null> {
  if (!entry.file) return Promise.resolve(null);
  return new Promise((resolve) => entry.file!(resolve, () => resolve(null)));
}

async function traverseDirectory(entry: DropEntry, depth: number, out: File[]): Promise<void> {
  if (depth > MAX_DROP_DEPTH || out.length >= MAX_DROP_FILES) return;
  const children = await readAllDirectoryEntries(entry);
  for (const child of children) {
    if (out.length >= MAX_DROP_FILES) break;
    if (shouldSkipEntry(child.name)) continue;
    if (child.isDirectory) {
      await traverseDirectory(child, depth + 1, out);
    } else if (child.isFile) {
      const file = await readEntryFile(child);
      if (file && attachmentProblem(file) === null) out.push(file);
    }
  }
}

export interface CollectedDrop {
  files: File[];
  emptyDirs: string[];
}

/** Collects dropped top-level files and recursively traverses dropped directories via `webkitGetAsEntry`. */
export async function collectDroppedFiles(dataTransfer: DataTransfer | null | undefined): Promise<CollectedDrop> {
  if (!dataTransfer) return { files: [], emptyDirs: [] };
  const items = dataTransfer.items ? Array.from(dataTransfer.items) : [];
  if (items.length === 0) {
    return { files: Array.from(dataTransfer.files ?? []), emptyDirs: [] };
  }

  // Capture entries synchronously before the drop event completes and clears DataTransfer.
  const roots = items.map((item) => {
    const webkitItem = item as DataTransferItem & { webkitGetAsEntry?: () => DropEntry | null };
    const entry = typeof webkitItem.webkitGetAsEntry === 'function' ? webkitItem.webkitGetAsEntry() : null;
    const fallback = !entry && item.kind === 'file' ? (item.getAsFile?.() ?? null) : null;
    return { entry, fallback };
  });

  const files: File[] = [];
  const emptyDirs: string[] = [];
  let sawEntry = false;

  for (const { entry, fallback } of roots) {
    if (entry?.isDirectory) {
      sawEntry = true;
      const before = files.length;
      await traverseDirectory(entry, 0, files);
      if (files.length === before) emptyDirs.push(entry.name);
    } else if (entry?.isFile) {
      sawEntry = true;
      const file = await readEntryFile(entry);
      if (file) files.push(file);
    } else if (fallback) {
      files.push(fallback);
    }
  }

  if (!sawEntry && files.length === 0 && dataTransfer.files?.length) {
    return { files: Array.from(dataTransfer.files), emptyDirs: [] };
  }
  return { files, emptyDirs };
}
