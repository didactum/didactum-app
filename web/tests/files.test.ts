import { describe, expect, it } from 'vitest';
import { attachmentProblem, mimeTypeOf } from '../src/lib/files';

describe('study file rule', () => {
  it('accepts what the backend reads and names it by extension, whatever the browser calls it', () => {
    for (const name of ['grades.tsv', 'build.LOG', 'setup.bash', 'lab.ipynb']) {
      expect(attachmentProblem({ name, size: 10, type: '' }), name).toBeNull();
    }
    expect(attachmentProblem({ name: 'song.mp3', size: 10, type: 'audio/mpeg' })).not.toBeNull();
    expect(mimeTypeOf({ name: 'main.ts', type: 'video/mp2t' })).toBe('text/plain');
  });
});
