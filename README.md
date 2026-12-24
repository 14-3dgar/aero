# Aero

An experimental web engine and Linux desktop browser written in Rust, exploring data-oriented DOM storage, incremental styling and layout, and fast navigation.

> **Experimental software & security notice:** Aero is under active development. Process separation between the browser and renderer currently provides crash isolation, **not a hardened security sandbox**. Do not use Aero for untrusted browsing with sensitive accounts or data. The current webpage rasterizer runs on the CPU and uploads frames to the GPUI shell rather than using a retained GPU compositor.

## Screenshots

Aero rendering live websites in its Linux desktop shell:

![Aero rendering GitHub](assets/screenshots/github.png)

| Wikipedia | Hacker News |
| --- | --- |
| ![Aero rendering Wikipedia](assets/screenshots/wikipedia.png) | ![Aero rendering Hacker News](assets/screenshots/hackernews.png) |

## What works today

- **DOM & HTML5 parsing:** Index-based arena DOM built on `html5ever`, with Shadow DOM, `<template>`, slots, custom elements, forms, and `MutationObserver`.
- **CSS & Layout (`aero-style` + `aero::render`):** CSS Syntax 3, cascade layers (`@layer`), custom properties (`var()`), `calc()`/`min()`/`max()`/`clamp()`, `@media`, `@supports`, `@container`, nesting, Flexbox, Grid, Tables, floats, `position: fixed`/`sticky`, `transform`, `filter`, `box-shadow`, and inline SVG (`resvg`). See [docs/CSS_SUPPORT.md](docs/CSS_SUPPORT.md) for details.
- **Text & Web Fonts:** OpenType shaping (`rustybuzz`), bidi, UAX #14 line breaking, system font fallback, and `@font-face` (WOFF2, WOFF, TTF/OTF) plus bundled DejaVu fonts.
- **JavaScript & Web APIs (`script` feature):** Embedded SpiderMonkey (`mozjs`) in an isolated renderer process with DOM/CSSOM bindings, Events, `AbortSignal`, Fetch/XHR, WebSockets, `requestAnimationFrame`, timers, ES modules, Canvas 2D, WebGL (via EGL/GLES3), and Media Source Extensions / audio & video playback (`gstreamer`).
- **Networking & Storage:** Browser-process HTTP/HTTPS fetcher (`ureq` + `rustls`), HTTP cache, cookie jar, `localStorage`/`sessionStorage`, and streaming navigation.
- **Desktop Browser Shell (`desktop` feature):** GPUI-based Linux window with tabs, editable address bar, history, bookmarks, session restore, page zoom, find-in-page, `<select>` popups, context menus, modal dialogs, downloads (including `<a download>`), file uploads, and single-instance tab forwarding.

## Chromium / Blink parity

1:1 surface count comparing Aero's live JS realm ([`crates/aero/src/script`](crates/aero/src/script)) and CSS parser ([`crates/aero-style/src/properties.rs`](crates/aero-style/src/properties.rs)) against Chromium Blink's official catalogs (`global-interface-listing-expected.txt`, `css_properties.json5`, `html_tag_names.json5`, `svg_tag_names.json5`). Each cell is one real WebIDL member, interface, CSS property, or HTML/SVG element.

![Aero vs Chromium Blink WebIDL parity](assets/parity/webidl.svg)

![Aero vs Chromium Blink CSS, HTML and SVG parity](assets/parity/css-elements.svg)

> *Methodology note:* Counting exposed prototype members and parsed CSS properties measures API surface, not full WPT conformance, and does not cover non-WebIDL subsystems (OS sandboxing, retained GPU compositor, DevTools, extensions, HTTP/2–3, accessibility).

## Prerequisites (Linux)

Aero targets Linux desktop and pins its Rust toolchain in [rust-toolchain.toml](rust-toolchain.toml) (managed automatically by `rustup`).

- **Core / headless (`cargo test --workspace`):** The Rust toolchain, `pkg-config`, and `libdav1d-dev` (for AVIF decoding).
- **`desktop` feature:** GPUI's Linux dependencies — Vulkan, ALSA (`libasound2-dev`), `fontconfig`, `xkbcommon`, and Wayland/X11 development libraries (see [.github/workflows/ci.yml](.github/workflows/ci.yml) for the exact Ubuntu package list).
- **`script` feature:** SpiderMonkey (`mozjs`) build dependencies (`clang`, `libclang-dev`, `python3`, `cmake`/`ninja` depending on platform), system EGL (`libegl-dev`, for WebGL), and GStreamer development libraries (`libgstreamer1.0-dev`, `libgstreamer-plugins-base1.0-dev`) for audio/video playback.

### Optional: faster linking with `mold`

Linking the full `desktop + script` binary is significantly faster with `clang` and `mold`. You can enable it locally in `.cargo/config.toml` (gitignored):

```toml
[target.x86_64-unknown-linux-gnu]
linker = "clang"
rustflags = ["-C", "link-arg=-fuse-ld=mold"]
```

## Build and run

Use `scripts/cargo.sh` (which pins the toolchain from `rust-toolchain.toml` and uses `sccache` when installed) or invoke `cargo` directly:

```sh
# Run the default workspace tests (no desktop/script system deps required)
bash scripts/cargo.sh test --workspace

# Render a local HTML file headlessly to PNG + diagnostics under artifacts/
bash scripts/cargo.sh run -p aero -- render fixtures/html/styled-article.html --diagnostics

# Build and launch the full desktop browser (optimized fast profile for day-to-day builds)
bash scripts/cargo.sh run --profile fast -p aero --features "desktop script" --bin aero -- open https://en.wikipedia.org/wiki/Rust_(programming_language)

# Run tests with desktop + scripting enabled
bash scripts/cargo.sh test --profile fast --workspace --features "desktop script"
```

- For an X11-only launch on a machine with both Wayland and X11 variables set, prefix the command with `env -u WAYLAND_DISPLAY`.
- Running bare `aero open` restores the last session; while an instance is running on a profile, subsequent `aero open <url>` invocations open as tabs in that window (`AERO_NEW_INSTANCE=1` opens a separate browser).
- To register a Linux `.desktop` launcher entry:

```sh
bash scripts/install-desktop.sh
```

See [docs/ENVIRONMENT.md](docs/ENVIRONMENT.md) for debugging, profiling, and diagnostic environment variables.

## Repository layout

- [`crates/aero`](crates/aero): Web engine (DOM, parser, layout, rasterizer, networking, media, SpiderMonkey bindings, IPC renderer process) and GPUI desktop browser shell.
- [`crates/aero-style`](crates/aero-style): CSS parsing, selector matching, cascade, and computed values.
- [`assets/fonts`](assets/fonts): Bundled DejaVu fonts for reproducible rendering and fallback.
- [`fixtures`](fixtures): HTML, CSS reftest, media, and scripting test fixtures.
- [`vendor`](vendor): Minimal compatibility patches for upstream crates (see [vendor/README.md](vendor/README.md)).
- [`scripts`](scripts): Build, PGO, Speedometer benchmark, and desktop-entry helper scripts.

## License

Aero is licensed under the [MIT License](LICENSE).

Third-party bundled assets and vendored patches retain their respective licenses:
- Bundled DejaVu fonts: [assets/fonts/LICENSE-DejaVu.txt](assets/fonts/LICENSE-DejaVu.txt)
- Vendored crate patches (`html5ever`, `xattr`): MIT / Apache-2.0 (see [vendor/README.md](vendor/README.md))
