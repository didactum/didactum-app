import { beforeEach, describe, expect, it } from 'vitest';
import { BRAND } from '../src/brand.generated.js';
import { initBindings } from '../src/bindings.js';

describe('Declarative Bindings', () => {
  const BIND_ATTR = `${BRAND.DATA_ATTR_PREFIX}bind`;
  const SHOW_ATTR = `${BRAND.DATA_ATTR_PREFIX}show`;

  beforeEach(() => {
    document.body.innerHTML = '';
  });

  it('updates text content of bound elements', () => {
    const span = document.createElement('span');
    span.setAttribute(BIND_ATTR, 'user.name');
    document.body.appendChild(span);

    let state: any = { user: { name: 'Alice' } };
    const bindings = initBindings(() => state);

    bindings.update(state);
    expect(span.textContent).toBe('Alice');

    state = { user: { name: 'Bob' } };
    bindings.update(state);
    expect(span.textContent).toBe('Bob');

    bindings.destroy();
  });

  it('handles input elements and protects user-edited inputs from being stomped', () => {
    const input = document.createElement('input');
    input.type = 'text';
    input.setAttribute(BIND_ATTR, 'store.title');
    document.body.appendChild(input);

    let state: any = { store: { title: 'Initial' } };
    let storeSetKey = '';
    let storeSetVal: any = null;

    const bindings = initBindings(
      () => state,
      (k, v) => {
        storeSetKey = k;
        storeSetVal = v;
      },
    );

    bindings.update(state);
    expect(input.value).toBe('Initial');

    // Simulate user typing into input
    input.value = 'User typed this';
    input.dispatchEvent(new Event('input', { bubbles: true }));

    expect(storeSetKey).toBe('title');
    expect(storeSetVal).toBe('User typed this');

    // Server sends a delayed or stale state update with "Old State"
    state = { store: { title: 'Old State' } };
    bindings.update(state);

    // Because input was edited by user, it MUST NOT be overwritten!
    expect(input.value).toBe('User typed this');

    bindings.destroy();
  });

  it('handles show and inverted !show conditions', () => {
    const box1 = document.createElement('div');
    box1.setAttribute(SHOW_ATTR, 'flags.active');
    document.body.appendChild(box1);

    const box2 = document.createElement('div');
    box2.setAttribute(SHOW_ATTR, '!flags.active');
    document.body.appendChild(box2);

    let state: any = { flags: { active: true } };
    const bindings = initBindings(() => state);

    bindings.update(state);
    expect(box1.style.display).not.toBe('none');
    expect(box2.style.display).toBe('none');

    state = { flags: { active: false } };
    bindings.update(state);
    expect(box1.style.display).toBe('none');
    expect(box2.style.display).not.toBe('none');

    bindings.destroy();
  });
});
