import { left } from './diamond-left.js';
import { right } from './diamond-right.js';
import { evaluations } from './diamond-shared.js';
trace.push('diamond-main');
document.documentElement.setAttribute('data-diamond', [left, right, evaluations(), import.meta.url].join(' '));
