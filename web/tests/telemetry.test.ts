import { describe, expect, it } from 'vitest';
import { explainerTelemetryArgs, faultKind } from '../src/lib/telemetry';

describe('explainer diagnostics carry numbers and enums, never the fault text', () => {
  it('classifies a fault and drops its message', () => {
    const fault = "TypeError: Cannot read properties of undefined (reading 'my secret essay')";
    expect(faultKind(fault)).toBe('type_error');
    expect(faultKind('something odd happened')).toBe('other');

    const args = explainerTelemetryArgs('quiz', { renderMs: 183.6, fault }, 'en-US');
    expect(args).toEqual({ explainerKind: 'quiz', renderMs: 184, kitFaultKind: 'type_error', locale: 'en-US' });
    expect(JSON.stringify(args)).not.toContain('essay');
    expect(explainerTelemetryArgs('lesson', {}, 'not a locale; drop table')).toEqual({ explainerKind: 'lesson' });
  });
});
