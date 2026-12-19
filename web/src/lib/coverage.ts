import { useEffect, useState } from 'preact/hooks';
import { call } from '../api';
import type { SyllabusCoverage } from '../types';

/** Names compare the way the backend files them: case, punctuation and "&"/"and" ignored. */
export const coverageKey = (name: string) =>
  name
    .toLowerCase()
    .replace(/['’]/g, '')
    .split(/[^\p{L}\p{N}]+/u)
    .filter((w) => w && w !== 'and')
    .join(' ');

/** The active syllabus's coverage, re-read whenever the library revision moves. A failed read leaves none. */
export function useSyllabusCoverage(revision: number): SyllabusCoverage | null {
  const [coverage, setCoverage] = useState<SyllabusCoverage | null>(null);
  useEffect(() => {
    let stale = false;
    call<SyllabusCoverage | null>('get_syllabus_coverage').then(
      (next) => !stale && setCoverage(next && Array.isArray(next.subjects) ? next : null),
      () => !stale && setCoverage(null),
    );
    return () => {
      stale = true;
    };
  }, [revision]);
  return coverage;
}
