// Study material the tutor can read (mirrors the classification in crates/tutor/src/media.rs).

export const ATTACHMENT_BYTES = 64 * 1024 * 1024;

const EXTENSIONS = [
  'pdf', 'docx', 'png', 'jpg', 'jpeg', 'heic', 'heif', 'webp', 'gif', 'tif', 'tiff', 'bmp',
  'md', 'markdown', 'txt', 'csv', 'json', 'jsonl', 'html', 'css', 'xml', 'yaml', 'yml', 'toml', 'tex',
  'py', 'js', 'ts', 'tsx', 'jsx', 'rs', 'go', 'java', 'kt', 'swift', 'c', 'h', 'cpp', 'hpp', 'cs',
  'rb', 'php', 'sh', 'sql', 'r', 'jl', 'm', 'lua', 'scala', 'hs', 'ml', 'ipynb',
];

export const ACCEPT = EXTENSIONS.map((e) => `.${e}`).join(',');

const extensionOf = (name: string) => name.slice(name.lastIndexOf('.') + 1).toLowerCase();

const MIME_BY_EXTENSION: Record<string, string> = {
  pdf: 'application/pdf',
  docx: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  heic: 'image/heic',
  heif: 'image/heif',
  md: 'text/markdown',
  markdown: 'text/markdown',
};

/** Why this file cannot be attached, or null. */
export function attachmentProblem(file: { name: string; size: number; type: string }): string | null {
  if (!EXTENSIONS.includes(extensionOf(file.name)) && !/^(image|text)\//.test(file.type)) {
    return `${file.name}: only PDFs, Word documents, images, Markdown, code and text files can be read.`;
  }
  if (file.size > ATTACHMENT_BYTES) return `${file.name} is larger than 64 MB.`;
  if (file.size === 0) return `${file.name} is empty.`;
  return null;
}

export const mimeTypeOf = (file: { name: string; type: string }): string =>
  file.type || MIME_BY_EXTENSION[extensionOf(file.name)] || 'text/plain';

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
