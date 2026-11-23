// a <-> b: b evaluates first, and sees a's hoisted function.
import { b, readA } from './cycle-b.js';
export function a() { return 'a'; }
export const fromA = 'a+' + b();
export const fromB = readA();
