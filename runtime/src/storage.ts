class MemoryStorage implements Storage {
  private _map = new Map<string, string>();

  get length(): number {
    return this._map.size;
  }

  getItem(key: string): string | null {
    return this._map.has(key) ? this._map.get(key)! : null;
  }

  setItem(key: string, value: string): void {
    this._map.set(String(key), String(value));
  }

  removeItem(key: string): void {
    this._map.delete(String(key));
  }

  clear(): void {
    this._map.clear();
  }

  key(index: number): string | null {
    const keys = Array.from(this._map.keys());
    return index >= 0 && index < keys.length ? keys[index] : null;
  }
}

export function createMemoryStorage(): Storage {
  const target = new MemoryStorage();
  return new Proxy(target, {
    get(t, prop, receiver) {
      if (typeof prop === 'string') {
        if (prop in t || typeof (t as any)[prop] === 'function') {
          const val = (t as any)[prop];
          return typeof val === 'function' ? val.bind(t) : val;
        }
        return t.getItem(prop);
      }
      return Reflect.get(t, prop, receiver);
    },
    set(t, prop, value, receiver) {
      if (typeof prop === 'string') {
        if (prop === 'length') return false;
        t.setItem(prop, String(value));
        return true;
      }
      return Reflect.set(t, prop, value, receiver);
    },
    deleteProperty(t, prop) {
      if (typeof prop === 'string') {
        t.removeItem(prop);
        return true;
      }
      return false;
    },
    has(t, prop) {
      if (typeof prop === 'string') {
        if (prop in t) return true;
        return t.getItem(prop) !== null;
      }
      return Reflect.has(t, prop);
    },
    ownKeys(t) {
      const keys = [];
      for (let i = 0; i < t.length; i++) {
        const k = t.key(i);
        if (k !== null) keys.push(k);
      }
      return keys;
    },
  });
}

export function installStoragePolyfill(): void {
  if (typeof window === 'undefined') return;
  for (const name of ['localStorage', 'sessionStorage'] as const) {
    try {
      const k = `__test_${name}__`;
      (window as any)[name].setItem(k, '1');
      (window as any)[name].removeItem(k);
    } catch {
      const poly = createMemoryStorage();
      try {
        Object.defineProperty(window, name, { value: poly, writable: true, configurable: true });
      } catch {
        try {
          (window as any)[name] = poly;
        } catch {
          // Sandbox restriction, ignore
        }
      }
    }
  }
}
