import { a } from './cycle-a.js';
export function b() { return 'b'; }
export const readA = () => 'b+' + a();
trace.push('cycle-b');
