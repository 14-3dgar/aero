globalThis.targetEvaluations = (globalThis.targetEvaluations ?? 0) + 1;
export const value = 'target';
export const url = import.meta.url;
// A dynamic import from inside a module resolves against the module URL.
export const later = async () => (await import('./diamond-shared.js')).shared + targetEvaluations;
