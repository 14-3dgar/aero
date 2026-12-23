# Dependency compatibility patches

- **`xattr/`** — crates.io `xattr` 0.2.3 (MIT / Apache-2.0; licenses included), pulled transitively by GPUI. Its only source modification uses `libc::ENODATA` for the absent-attribute error on Linux/Android, where newer `libc` crates removed the `ENOATTR` alias. Other platforms retain their existing value. Remove this patch when GPUI updates this dependency.
- **`html5ever/`** — crates.io `html5ever` 0.40.1 (MIT / Apache-2.0; licenses included), with a narrow tree-builder patch for ASCII case-insensitive `shadowrootmode` matching. See [html5ever/AERO_PATCH.md](html5ever/AERO_PATCH.md) for details.
