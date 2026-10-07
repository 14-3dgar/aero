# Aero html5ever patch

Vendored html5ever 0.40.1, copied from the pinned Cargo registry package, with its MIT/Apache licenses retained.

One functional change in `src/tree_builder/mod.rs`: recognize the HTML enumerated `shadowrootmode` values with ASCII case-insensitive matching. The upstream check compares exact lowercase strings before calling the declarative shadow sink hook. Without the fix, an uppercase `OPEN` first template stays inert and a later template can incorrectly attach instead.

Aero native parser regression covers uppercase mode, flags, nested roots, duplicate templates and whole-buffer/chunked equivalence. A headless Chrome reference also confirms uppercase mode, first-root selection and classic script execution in declarative roots.

Reference: https://html.spec.whatwg.org/multipage/scripting.html#attr-template-shadowrootmode

Remove this patch when the pinned upstream version incorporates equivalent behavior.
