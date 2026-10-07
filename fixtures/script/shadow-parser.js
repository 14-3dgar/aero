if (document.currentScript !== null || document.getElementById('result') !== null) throw Error('shadow blocking parser visibility');
globalThis.shadowBlockingRuns = (globalThis.shadowBlockingRuns || 0) + 1;
