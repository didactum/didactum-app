import { describe, expect, it } from 'vitest';
import { ACCEPT, attachmentProblem, collectDroppedFiles, mimeTypeOf } from '../src/lib/files';

const fileEntry = (file: File) => ({
  isFile: true,
  isDirectory: false,
  name: file.name,
  file: (ok: (f: File) => void) => ok(file),
});

const dirEntry = (name: string, batches: unknown[][]) => {
  let idx = 0;
  return {
    isFile: false,
    isDirectory: true,
    name,
    createReader: () => ({
      readEntries: (ok: (entries: unknown[]) => void) => ok(batches[idx++] ?? []),
    }),
  };
};

describe('study file rule', () => {
  it('accepts what the backend reads and names it by extension, whatever the browser calls it', () => {
    for (const name of ['grades.tsv', 'build.LOG', 'setup.bash', 'lab.ipynb', 'lecture.pptx']) {
      expect(attachmentProblem({ name, size: 10, type: '' }), name).toBeNull();
    }
    expect(ACCEPT.split(',')).toContain('.pptx');
    expect(attachmentProblem({ name: 'song.mp3', size: 10, type: 'audio/mpeg' })).not.toBeNull();
    expect(mimeTypeOf({ name: 'main.ts', type: 'video/mp2t' })).toBe('text/plain');
    expect(mimeTypeOf({ name: 'slides.pptx', type: '' })).toBe(
      'application/vnd.openxmlformats-officedocument.presentationml.presentation',
    );
  });

  it('traverses dropped folders recursively, handles batched readers, and filters unsupported entries', async () => {
    const deck1 = new File(['pk'], 'Lecture 1.pptx');
    const deck2 = new File(['pk'], 'Lecture 2.pptx');
    const deck10 = new File(['pk'], 'Lecture 10.pptx');
    const notes = new File(['# Notes'], 'week1.md');
    const hidden = new File(['ds'], '.DS_Store');
    const lock = new File(['lock'], '~$Lecture 1.pptx');
    const video = new File(['mp4'], 'recording.mp4', { type: 'video/mp4' });
    const empty = new File([], 'blank.txt');

    const rootDir = dirEntry('Course', [
      [
        fileEntry(hidden),
        fileEntry(lock),
        fileEntry(deck10),
        dirEntry('Week 1', [[fileEntry(deck2), fileEntry(video)], [fileEntry(notes), fileEntry(empty)]]),
      ],
      [fileEntry(deck1)],
    ]);

    const dropData = {
      files: [],
      items: [{ kind: 'file', webkitGetAsEntry: () => rootDir, getAsFile: () => null }],
    } as unknown as DataTransfer;

    const collected = await collectDroppedFiles(dropData);
    expect(collected.emptyDirs).toEqual([]);
    expect(collected.files.map((f) => f.name)).toEqual([
      'Lecture 1.pptx',
      'Lecture 10.pptx',
      'Lecture 2.pptx',
      'week1.md',
    ]);

    const emptyDir = dirEntry('EmptyFolder', [[fileEntry(hidden), fileEntry(video)]]);
    const emptyDrop = {
      files: [],
      items: [{ kind: 'file', webkitGetAsEntry: () => emptyDir, getAsFile: () => null }],
    } as unknown as DataTransfer;
    const emptyCollected = await collectDroppedFiles(emptyDrop);
    expect(emptyCollected.files).toEqual([]);
    expect(emptyCollected.emptyDirs).toEqual(['EmptyFolder']);
  });
});
