function canonicalizeValue(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonicalizeValue);
  if (value && typeof value === 'object') {
    const record = value as Record<string, unknown>;
    const out: Record<string, unknown> = {};
    for (const key of Object.keys(record).sort()) {
      const entry = record[key];
      if (entry !== undefined) out[key] = canonicalizeValue(entry);
    }
    return out;
  }
  return value;
}

export interface StageDeltaIdentity {
  stageId: string;
  seq: number;
  seqKey: string;
  opsSig: string;
}

/**
 * Shared canonical identity and key-sorted signature for a streamed or saved `StageDelta`.
 * Used by both `runtime/src/stage.ts` and `web/src/lib/livingSheetAdapter.ts` so re-sent
 * live deltas whose JSON keys were serialized in a different order (for example Rust struct
 * order in `stage_html` vs `serde_json::Value` alphabetical order on the live stream)
 * deduplicate cleanly instead of resetting the board.
 */
export function stageDeltaIdentity(
  stageId: string,
  seq: number | undefined,
  frame: string,
  ops: unknown[],
): StageDeltaIdentity | null {
  if (typeof seq !== 'number' || !Number.isFinite(seq) || seq <= 0) return null;
  return {
    stageId,
    seq,
    seqKey: `${stageId}:${seq}`,
    opsSig: `${frame}\0${JSON.stringify(canonicalizeValue(ops))}`,
  };
}
