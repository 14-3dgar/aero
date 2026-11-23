let count = (globalThis.sharedCount ?? 0) + 1;
globalThis.sharedCount = count;
trace.push('diamond-shared');
export const shared = 'shared';
export const evaluations = () => count;
