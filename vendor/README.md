# Dependency compatibility patches

`xattr/` is crates.io xattr 0.2.3 (MIT/Apache-2.0; licenses included), pulled transitively by GPUI. Its only source modification uses `libc::ENODATA` for the absent-attribute error on Linux/Android, where newer libc crates removed the `ENOATTR` alias. Other platforms retain their existing value. This permits current libc and nix versions without downgrading the dependency graph. Remove this patch when GPUI updates this dependency.
