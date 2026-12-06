// Rectangle values are snapshots. Native observations share layout work, but
// changing a returned DOMRect never changes the element or another observation.
const rectSlots = K.slots('rects'), rectListSlots = K.slots('rectLists');
const rectMin = Math.min, rectMax = Math.max, rectNumber = Number;
const rectApply = Reflect.apply, rectArrayIterator = Array.prototype[Symbol.iterator];
const rectState = object => {
  const state = rectSlots.get(object);
  if (!state) throw new TypeError('Illegal invocation');
  return state;
};
const rectListState = object => {
  const state = rectListSlots.get(object);
  if (!state) throw new TypeError('Illegal invocation');
  return state;
};
const rectDictionary = other => {
  if (other === undefined || other === null) return [0, 0, 0, 0];
  if (typeof other !== 'object' && typeof other !== 'function') throw new TypeError('expected a rectangle dictionary');
  const convert = value => value === undefined ? 0 : +value;
  // WebIDL dictionary conversion reads members in lexicographic order and
  // completes conversions before constructing an object, including reentry.
  const height = convert(other.height), width = convert(other.width);
  const x = convert(other.x), y = convert(other.y);
  return [x, y, width, height];
};
class DOMRectReadOnly {
  constructor(x = 0, y = 0, width = 0, height = 0) {
    rectSlots.set(this, [+x, +y, +width, +height]);
  }
  static fromRect(other = {}) { return new DOMRectReadOnly(...rectDictionary(other)); }
  get x() { return rectState(this)[0]; }
  get y() { return rectState(this)[1]; }
  get width() { return rectState(this)[2]; }
  get height() { return rectState(this)[3]; }
  get top() { const r = rectState(this); return rectMin(r[1], r[1] + r[3]); }
  get right() { const r = rectState(this); return rectMax(r[0], r[0] + r[2]); }
  get bottom() { const r = rectState(this); return rectMax(r[1], r[1] + r[3]); }
  get left() { const r = rectState(this); return rectMin(r[0], r[0] + r[2]); }
  toJSON() {
    const [x, y, width, height] = rectState(this);
    return {x, y, width, height, top: rectMin(y, y + height), right: rectMax(x, x + width),
      bottom: rectMax(y, y + height), left: rectMin(x, x + width)};
  }
}
class DOMRect extends DOMRectReadOnly {
  static fromRect(other = {}) { return new DOMRect(...rectDictionary(other)); }
}
for (const [key, index] of Object.entries({x:0, y:1, width:2, height:3})) {
  Object.defineProperty(DOMRect.prototype, key, {
    get() { return rectState(this)[index]; },
    set(value) { const state = rectState(this); state[index] = +value; },
    enumerable:true, configurable:true,
  });
}
class DOMRectList {
  constructor() { throw new TypeError('Illegal constructor'); }
  get length() { return rectListState(this).length; }
  item(index) {
    const state = rectListState(this);
    if (!arguments.length) throw new TypeError('expected an index');
    return state[+index >>> 0] ?? null;
  }
  [Symbol.iterator]() { return rectApply(rectArrayIterator, this, []); }
}
for (const constructor of [DOMRectReadOnly, DOMRect, DOMRectList]) {
  for (const key of Object.getOwnPropertyNames(constructor.prototype)) {
    if (key !== 'constructor') Object.defineProperty(constructor.prototype, key, {enumerable:true});
  }
  Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value:constructor.name, configurable:true});
}
const rectIndex = key => typeof key === 'string' && /^(0|[1-9][0-9]*)$/.test(key) && rectNumber(key) < 4294967295;
const rectList = values => {
  const target = Object.create(DOMRectList.prototype);
  const proxy = new Proxy(target, {
    get(target, key, receiver) { return rectIndex(key) ? values[rectNumber(key)] : Reflect.get(target, key, receiver); },
    set(target, key, value, receiver) { return rectIndex(key) ? false : Reflect.set(target, key, value, receiver); },
    has(target, key) { return rectIndex(key) ? rectNumber(key) < values.length : Reflect.has(target, key); },
    ownKeys(target) { return [...values.map((_, i) => String(i)), ...Reflect.ownKeys(target)]; },
    getOwnPropertyDescriptor(target, key) {
      if (!rectIndex(key)) return Reflect.getOwnPropertyDescriptor(target, key);
      const value = values[rectNumber(key)];
      return value === undefined ? undefined : {value, writable:false, enumerable:true, configurable:true};
    },
    defineProperty(target, key, descriptor) { return rectIndex(key) ? false : Reflect.defineProperty(target, key, descriptor); },
    deleteProperty(target, key) { return rectIndex(key) ? false : Reflect.deleteProperty(target, key); },
    preventExtensions() { return false; },
  });
  rectListSlots.set(target, values); rectListSlots.set(proxy, values);
  return proxy;
};
const nativeRects = node => {
  const flat = N.clientRects(id(node)), rects = [];
  for (let i = 0; i < flat.length; i += 4) rects.push(new DOMRect(flat[i], flat[i + 1], flat[i + 2], flat[i + 3]));
  return rects;
};
Object.defineProperties(Element.prototype, {
  getClientRects: {value:function getClientRects() { return rectList(nativeRects(this)); }, enumerable:true, configurable:true, writable:true},
  getBoundingClientRect: {value:function getBoundingClientRect() {
    const rects = nativeRects(this);
    if (!rects.length) return new DOMRect();
    // Ignore empty border areas when any nonempty fragment exists. Chrome's
    // zero-width br + following-text case also verifies this interpretation.
    const nonempty = rects.filter(r => { const state = rectState(r); return state[2] !== 0 && state[3] !== 0; });
    if (!nonempty.length) return rects[0];
    let left = Infinity, top = Infinity, right = -Infinity, bottom = -Infinity;
    for (const rect of nonempty) {
      const [x, y, width, height] = rectState(rect);
      left = rectMin(left, x); top = rectMin(top, y);
      right = rectMax(right, x + width); bottom = rectMax(bottom, y + height);
    }
    return new DOMRect(left, top, right - left, bottom - top);
  }, enumerable:true, configurable:true, writable:true},
});
Object.assign(globalThis, {DOMRectReadOnly, DOMRect, DOMRectList});
