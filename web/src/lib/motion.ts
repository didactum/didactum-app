/** False when the system asks for reduced motion, or cannot say. */
export const motionAllowed = (): boolean =>
  typeof window.matchMedia === 'function' && !window.matchMedia('(prefers-reduced-motion: reduce)').matches;
