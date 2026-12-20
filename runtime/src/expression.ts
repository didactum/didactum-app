/** Recursive-descent compiler for plot formulas. No `eval`, no `Function`. */

export type Scope = Record<string, number>;
export type Compiled = (scope: Scope) => number;

type Fn = ((...v: number[]) => number) & { arity?: number };

/** Every function takes one argument unless it says otherwise. */
const two = (fn: (a: number, b: number) => number): Fn => Object.assign(fn, { arity: 2 });

const FUNCTIONS = new Map<string, Fn>([
  ...('sin cos tan asin acos atan sqrt abs log log10 log2 exp floor ceil round sign'
    .split(' ')
    .map((k) => [k, (Math as any)[k]] as [string, Fn])),
  ['ln', Math.log],
  ['min', two(Math.min)],
  ['max', two(Math.max)],
  ['pow', two(Math.pow)],
]);
const CONSTANTS = new Map([
  ['pi', Math.PI],
  ['e', Math.E],
]);
const MAX_LENGTH = 300;
const TOKEN = /\s*(?:(\d+\.?\d*(?:[eE][+-]?\d+)?|\.\d+(?:[eE][+-]?\d+)?)|([A-Za-z_]\w*)|([-+*/^(),]))/y;

export const isReservedName = (name: string): boolean =>
  name === 'x' || FUNCTIONS.has(name) || CONSTANTS.has(name);

/** What models write in JavaScript, said in the formula language: `Math.sin(x) ** 2`. */
const toFormula = (source: string): string =>
  source
    .replace(/\bMath\.PI\b/g, 'pi')
    .replace(/\bMath\.E\b/g, 'e')
    .replace(/\bMath\./g, '')
    .replace(/\*\*/g, '^');

/** Variable names referenced by `source` (excluding `x`, constants, and functions). */
export function expressionVariables(source: string): string[] {
  const text = toFormula(source.trim()).trim();
  if (!text || text.length > MAX_LENGTH) return [];
  const vars: string[] = [];
  const seen = new Set<string>();
  TOKEN.lastIndex = 0;
  while (TOKEN.lastIndex < text.length) {
    const match = TOKEN.exec(text);
    if (!match) return [];
    const id = match[2];
    if (id && !isReservedName(id) && !seen.has(id)) {
      seen.add(id);
      vars.push(id);
    }
  }
  return vars;
}

export function compileExpression(source: string, parameters: readonly string[] = []): Compiled {
  const text = toFormula(source.trim()).trim();
  if (!text || text.length > MAX_LENGTH) throw new Error('Formula is empty or too long');
  const tokens: (number | string)[] = [];
  TOKEN.lastIndex = 0;
  while (TOKEN.lastIndex < text.length) {
    const at = TOKEN.lastIndex;
    const match = TOKEN.exec(text);
    if (!match) throw new Error(`Unexpected "${text[at]}" in formula`);
    tokens.push(match[1] !== undefined ? Number(match[1]) : (match[2] ?? match[3]));
  }
  const variables = new Set(['x', ...parameters]);
  let next = 0;

  const take = (expected: string) => {
    if (tokens[next++] !== expected) throw new Error(`Expected "${expected}" in formula`);
  };

  const sum = (): Compiled => {
    let left = product();
    while (tokens[next] === '+' || tokens[next] === '-') {
      const op = tokens[next++];
      const a = left;
      const b = product();
      left = op === '+' ? (s) => a(s) + b(s) : (s) => a(s) - b(s);
    }
    return left;
  };

  const product = (): Compiled => {
    let left = unary();
    for (;;) {
      const token = tokens[next];
      const a = left;
      if (token === '*' || token === '/') {
        next++;
        const b = unary();
        left = token === '*' ? (s) => a(s) * b(s) : (s) => a(s) / b(s);
      } else if (typeof token === 'number' || token === '(' || /^[A-Za-z_]/.test(token ?? '')) {
        // Juxtaposition: `2x`, `a sin(x)`.
        const b = power();
        left = (s) => a(s) * b(s);
      } else {
        return left;
      }
    }
  };

  const unary = (): Compiled => {
    if (tokens[next] === '+') {
      next++;
      return unary();
    }
    if (tokens[next] === '-') {
      next++;
      const value = unary();
      return (s) => -value(s);
    }
    return power();
  };

  const power = (): Compiled => {
    const base = primary();
    if (tokens[next] !== '^') return base;
    next++;
    const exponent = unary();
    return (s) => base(s) ** exponent(s);
  };

  const primary = (): Compiled => {
    const token = tokens[next++];
    if (typeof token === 'number') return () => token;
    if (token === '(') {
      const inner = sum();
      take(')');
      return inner;
    }
    const fn = FUNCTIONS.get(token ?? '');
    if (fn) {
      take('(');
      const args = [sum()];
      while (tokens[next] === ',') {
        next++;
        args.push(sum());
      }
      take(')');
      if (args.length !== (fn.arity ?? 1)) {
        throw new Error(`${token}() takes ${fn.arity ?? 1} argument(s)`);
      }
      return (s) => fn(...args.map((a) => a(s)));
    }
    const constant = CONSTANTS.get(token ?? '');
    if (constant !== undefined) return () => constant;
    if (token !== undefined && variables.has(token)) return (s) => s[token];
    throw new Error(token === undefined ? 'Formula ends early' : `Unknown name "${token}"`);
  };

  const compiled = sum();
  if (next !== tokens.length) throw new Error(`Unexpected "${tokens[next]}" in formula`);
  return compiled;
}
