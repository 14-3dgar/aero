export class Point {
  #x; #y;
  static count = 0;
  static #secret = 'point';
  constructor(x, y) { this.#x = x; this.#y = y; Point.count++; }
  length() { return Math.hypot(this.#x, this.#y); }
  static hasSecret(object) { return #x in object && Point.#secret === 'point'; }
}
