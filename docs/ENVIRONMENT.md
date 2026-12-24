# Environment variables

Aero reads these variables. None of them is needed for normal browsing; they
exist for debugging, measurement and tests. The renderer process inherits the
browser's environment, so a variable set for `aero open` reaches both.

## Behavior

| Variable | Effect |
| --- | --- |
| `AERO_SCRIPT_LIMITS=benchmark` | Renderer uses `ScriptLimits::benchmark()` (larger arenas, budgets and heap). Set by `aero open --benchmark`; not meant to be set by hand. |
| `AERO_TEST_HOOKS=1` | Exposes test-only hooks to pages (`aero.agent`: `createRealm`, `panic`). Never set this for real browsing: pages could crash their renderer on purpose. |
| `AERO_PROFILE=<dir>` | Profile directory of `aero open` (persistent cookies in `cookies.json`, localStorage in `local-storage/`); default `$XDG_DATA_HOME/aero` or `~/.local/share/aero`. |
| `AERO_NEW_INSTANCE=1` | Opens a separate browser window instead of forwarding the URL as a new tab to an already running instance on the same profile. |
| `AERO_SEARCH_URL=<template>` | Custom search URL template for non-URL queries entered in the address bar (must contain `%s` for the query; defaults to `https://duckduckgo.com/?q=%s`). |
| `AERO_BUNDLED_FONTS_ONLY` | Use only the bundled DejaVu faces, not system fonts (reproducible metrics). |
| `AERO_NO_FONT_CACHE` | Do not read or write the system font scan cache (`~/.cache/aero/system-fonts-v1.json`). |

## Debugging and verification

| Variable | Effect |
| --- | --- |
| `AERO_VERIFY_MEMO` | Recomputes every kept layout, kept style and kept inline SVG from scratch and reports differences on stderr; counts are in `render::memo_check` (tests/memo_verify.rs requires zero mismatches). Slow. |
| `AERO_NO_MEMO` | Lays each observation out from scratch (no layout memo), for A/B comparisons. |
| `AERO_NO_STYLE_SKIP` | Styles every element instead of leaving unchanged subtrees out of the snapshot. |
| `AERO_SEQ_STYLE` | Styles sequentially instead of in parallel. |
| `AERO_LAZY_RENDERING` | Skips the rendering update after animation-frame tasks. |
| `AERO_GC_STRESS=1` | Runs a full garbage collection after every script source and turn. |
| `AERO_DEBUG_PRIOR` | Prints why kept styles could not be reused. |

## Tracing and timings (stderr)

| Variable | Effect |
| --- | --- |
| `AERO_TRACE` | Network failures and statuses, render statistics, font fallback choices. |
| `AERO_TRACE_CALLS` | Every JSON host call from the bindings. |
| `AERO_LIVE_TRACE=1` | One line per paint and raster in the live driver. |
| `AERO_FRAME_DUMP=<file.png>` | The live driver writes the newest page frame (the page area, without browser UI) to the file, at most twice a second. |
| `AERO_LIVE_PROBE=<expression>` | The live driver evaluates the expression in the page periodically and prints the result. |
| `AERO_LAYOUT_TIMINGS` | Per-phase layout and style statistics. |
| `AERO_STYLE_TIMINGS` | Reports when the style skip pass falls back. |
| `AERO_PAINT_TIMINGS` | Per-realm layout and display-list copy times. |

## Tests only

| Variable | Effect |
| --- | --- |
| `AERO_CSS_CORPUS=<dir>` | Directory of stylesheets for the ignored aero-style corpus test. |
