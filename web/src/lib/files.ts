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
