const markupString = String;
const markupText = value => {
  if (typeof value === 'symbol') throw new TypeError('cannot convert Symbol to DOMString');
  return value === null ? '' : markupString(value);
};
