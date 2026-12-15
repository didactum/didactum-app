/** The prompt the Steward left on a lesson, if any. Store values are the JSON text a writer saved. */
export function stewardHint(store: Record<string, unknown> | undefined): string | undefined {
  const raw = store?.steward_hint;
  if (typeof raw !== 'string') return undefined;
  try {
    const prompt = (JSON.parse(raw) as { prompt?: unknown }).prompt;
    return typeof prompt === 'string' && prompt.trim() ? prompt : undefined;
  } catch {
    return undefined;
  }
}
