import { Point } from './private-class.js';
export { Point };
export class ColorPoint extends Point {
  #color;
  constructor(x, y, color) { super(x, y); this.#color = color; }
  get color() { return this.#color; }
}
export const hasSecret = object => Point.hasSecret(object);
