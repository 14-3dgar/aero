#!/usr/bin/env bash
# Runs each default Speedometer 3.1 suite alone through aero-speedometer,
# sequentially, and prints a table (suite, score, errors, console messages).
# usage: scripts/speedometer-suites.sh [OUTDIR] [SUITE...]
# Env: BIN (default target/release/aero-speedometer), CORPUS, MAX_SECONDS.
set -uo pipefail
cd "$(dirname "$0")/.."
bin=${BIN:-target/release/aero-speedometer}
corpus=${CORPUS:-$HOME/.local/share/aero-corpus/speedometer-3.1}
out=${1:-artifacts/tmp/suites-$(date +%Y%m%d-%H%M%S)}
shift || true
suites=("$@")
if [[ ${#suites[@]} -eq 0 ]]; then
  suites=(TodoMVC-JavaScript-ES5 TodoMVC-JavaScript-ES6-Webpack-Complex-DOM
    TodoMVC-WebComponents TodoMVC-React-Complex-DOM TodoMVC-React-Redux
    TodoMVC-Backbone TodoMVC-Angular-Complex-DOM TodoMVC-Vue TodoMVC-jQuery
    TodoMVC-Preact-Complex-DOM TodoMVC-Svelte-Complex-DOM TodoMVC-Lit-Complex-DOM
    NewsSite-Next NewsSite-Nuxt Editor-CodeMirror Editor-TipTap
    Charts-observable-plot Charts-chartjs React-Stockcharts-SVG Perf-Dashboard)
fi
mkdir -p "$out"
until='(document.querySelector("#result-number")?.textContent||"").length>0'
dump='({result: document.querySelector("#result-number")?.textContent, metrics: Object.fromEntries(Object.entries(benchmarkClient.metrics||{}).map(([k,v])=>[k,v.mean]))})'
printf '%-45s %10s %7s %8s %9s\n' suite score errors console elapsed_s
for suite in "${suites[@]}"; do
  "$bin" --root "$corpus" "index.html?suites=$suite&iterationCount=1&startAutomatically" \
    --max-seconds "${MAX_SECONDS:-300}" --until "$until" --dump "$dump" \
    > "$out/$suite.json" 2> "$out/$suite.err"
  python3 -I - "$out/$suite.json" "$suite" <<'EOF'
import json, sys
path, suite = sys.argv[1], sys.argv[2]
try:
    d = json.load(open(path))
except Exception:
    print(f"{suite:45} {'FAILED':>10}"); sys.exit()
dump = d.get("dump") or {}
print(f"{suite:45} {str(dump.get('result')):>10} {len(d.get('errors', [])):7} {d.get('consoleMessages', 0):8} {d.get('elapsedMs', 0)/1000:9.1f}")
EOF
done
