// @vitest-environment jsdom
// Pure formatting helpers of the AirDrop toast: what a received file reads as.
import { beforeEach, describe, expect, it } from 'vitest';
import { setLocale } from '../src/i18n';
import { arrivalMeta, sizeLabel } from '../src/components/AirDropToast';
import type { AirDropArrival } from '../src/types';

const arrival = (overrides: Partial<AirDropArrival> = {}): AirDropArrival => ({
  id: 'a1',
  path: '/tmp/Downloads/leaf.heic',
  filename: 'leaf.heic',
  sizeBytes: 2048,
  kind: 'image',
  ...overrides,
});

const metaOf = (overrides: Partial<AirDropArrival> = {}, includeAirdrop = false): string =>
  arrivalMeta(arrival(overrides), includeAirdrop);

beforeEach(() => setLocale('en'));

describe('sizeLabel', () => {
  it('reads files under 1 KB as 1 KB', () => {
    expect(sizeLabel(0)).toBe('1 KB');
    expect(sizeLabel(512)).toBe('1 KB');
  });

  it('reads kilobytes rounded up and megabytes with one decimal', () => {
    expect(sizeLabel(2048)).toBe('2 KB');
    expect(sizeLabel(1.5 * 1024 * 1024)).toBe('1.5 MB');
  });
});

describe('arrivalMeta', () => {
  it('an untitled file shows its size beside the kind', () => {
    expect(metaOf()).toBe('Photo · 2 KB');
    expect(metaOf({ title: '   ' })).toBe('Photo · 2 KB');
  });

  it('a titled file with a distinct filename shows the filename', () => {
    expect(metaOf({ filename: 'lec04_final.pdf', kind: 'pdf', title: 'Thermodynamics Lecture 4' })).toBe('PDF · lec04_final.pdf');
  });

  it('a titled file matching its filename case-insensitively omits the duplicate', () => {
    expect(metaOf({ filename: 'lec04_final.pdf', kind: 'pdf', title: 'LEC04_FINAL.PDF' })).toBe('PDF');
  });

  it('appends AirDrop only when asked and the file arrived by AirDrop', () => {
    expect(metaOf({ viaAirdrop: true }, true)).toBe('Photo · 2 KB · AirDrop');
    expect(metaOf({ viaAirdrop: false }, true)).toBe('Photo · 2 KB');
    expect(metaOf({ viaAirdrop: true })).toBe('Photo · 2 KB');
  });
});
