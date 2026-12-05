import { describe, expect, it } from 'vitest';
import {
  explainerTelemetryArgs,
  faultKind,
  frontendErrorArgs,
  installErrorReporting,
  type FrontendErrorArgs,
} from '../src/lib/telemetry';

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

describe('frontend errors never carry quoted learner text', () => {
  it('keeps the error kind and first frame, drops quoted input', () => {
    const err = new SyntaxError('Unexpected token \'m\', "my essay about grandma" is not valid JSON');
    err.stack = 'SyntaxError: x\n    at parse (tauri://localhost/assets/index.js?v=3:10:4)\n    at run (index.js:2:1)';
    expect(frontendErrorArgs(err)).toEqual({
      category: 'frontend_error',
      summary: 'SyntaxError: Unexpected token "…", "…" is not valid JSON',
      stackFrame: 'at parse (tauri://localhost/assets/index.js:10:4)',
    });
    expect(frontendErrorArgs('   ')).toBeNull();
  });

  it('reports window errors and rejections once each, and detaches cleanly', () => {
    const target = new EventTarget();
    const sent: FrontendErrorArgs[] = [];
    const detach = installErrorReporting(target, (args) => sent.push(args));
    const fire = (type: string, fields: Record<string, unknown>) =>
      target.dispatchEvent(Object.assign(new Event(type), fields));

    fire('error', { error: new TypeError('x is undefined') });
    fire('error', { error: new TypeError('x is undefined') });
    fire('unhandledrejection', { reason: new RangeError('too deep') });
    expect(sent.map((a) => a.summary)).toEqual(['TypeError: x is undefined', 'RangeError: too deep']);

    detach();
    fire('error', { error: new Error('after unmount') });
    expect(sent).toHaveLength(2);
  });
});
