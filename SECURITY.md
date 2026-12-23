# Security Policy

## Project status & threat model

Aero is an **experimental** web engine and browser under active development.

- **No security sandbox yet:** Browser and renderer process separation currently provides crash isolation, not a hardened OS sandbox. Do not use Aero to browse untrusted websites or access sensitive accounts.
- **Incomplete web security model:** Many web security boundaries (full CORS/CSP enforcement, origin isolation, hardened IPC validation, and memory-safety auditing of FFI layers such as SpiderMonkey/WebGL/GStreamer) are still work in progress.

## Reporting a vulnerability

If you find a security issue (for example, sandbox/IPC escape bugs once sandboxing lands, memory safety issues in Rust/FFI boundaries, local file disclosure, or crash/DoS bugs worth tracking privately), please report it through GitHub Security Advisories:

https://github.com/14-3dgar/aero/security/advisories/new

Please include a minimal reproduction case (HTML/JS snippet, command, or stack trace) and the commit SHA you tested against. Because this is a personal experimental project, response times are best-effort.
