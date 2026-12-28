import { useLayoutEffect, useRef } from 'preact/hooks';
// The study kit's formatter, plus the commands only replies need.
import { typeset } from '../math';

const LIMIT = 200;
const cache = new Map<string, DocumentFragment>();

/** A finished formula is typeset once, however often it is drawn. Least recently used goes first. */
function cached(source: string): Node {
  let fragment = cache.get(source);
  if (fragment) cache.delete(source);
  else fragment = typeset(source);
  cache.set(source, fragment);
  if (cache.size > LIMIT) cache.delete(cache.keys().next().value!);
  return fragment.cloneNode(true);
}

export function Formula({ source, partial = false }: { source: string; partial?: boolean }) {
  const ref = useRef<HTMLElement>(null);
  useLayoutEffect(() => ref.current!.replaceChildren(partial ? typeset(source) : cached(source)), [source, partial]);
  return <bdi ref={ref} class="dkx-math" dir="ltr" role="math" aria-label={source} />;
}
