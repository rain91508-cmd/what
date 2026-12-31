#!/usr/bin/env python3
"""Apply the WHAT WASI patch to a copy of the ratchet frontend.

Usage: patch-frontend.py <frontend-crate-src-dir>

Upstream emit_wasm (and the differential/schedule entries) compute
their parse-cache dir as std::env::temp_dir().join(
"ratchet-frontend-wasm-cache"). On wasm32-wasip1 std::env::temp_dir
panics ("not supported by WASI yet", sys/paths/wasi.rs), so the
shipped frontend wasm traps before emitting anything under a WASI
host. The patch routes those call sites through
stub::wasm_cache_dir(): RATCHET_FRONTEND_CACHE_DIR if set, else
".ratchet-frontend-cache" inside the WASI preopen on wasm32 (the
shell filters that prefix out of the files written back to the
project), else the upstream temp_dir() path natively — native
behaviour is unchanged.

Exact-match replacements; fails if upstream text drifts (e.g. once
upstream fixes temp_dir on WASI, delete this patch).
"""
import sys
from pathlib import Path

HELPER = '''
/// Parse-cache directory for emit-wasm and friends. WHAT WASI
/// patch (tools/ratchet-frontend/patch-frontend.py):
/// std::env::temp_dir() panics on wasm32-wasip1, so the browser
/// build caches inside the preopen instead; native builds keep
/// the upstream temp_dir() location.
pub(crate) fn wasm_cache_dir() -> std::path::PathBuf {
    if let Some(d) = std::env::var_os("RATCHET_FRONTEND_CACHE_DIR") {
        return std::path::PathBuf::from(d);
    }
    #[cfg(target_arch = "wasm32")]
    {
        std::path::PathBuf::from(".ratchet-frontend-cache")
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::temp_dir().join("ratchet-frontend-wasm-cache")
    }
}
'''


def main():
    src = Path(sys.argv[1])
    stub = src / "stub.rs"
    text = stub.read_text()
    anchor = "fn attr_tokens(attr: &syn::Attribute) -> TokenStream {"
    if text.count(anchor) != 1:
        sys.exit("ERROR: stub.rs anchor drifted; update patch-frontend.py")
    text = text.replace(anchor, HELPER.strip() + "\n\n" + anchor)
    old = 'let cache_dir = std::env::temp_dir().join("ratchet-frontend-wasm-cache");'
    if text.count(old) != 3:
        sys.exit(f"ERROR: stub.rs: expected 3 temp_dir cache sites, "
                 f"found {text.count(old)}; update patch-frontend.py")
    text = text.replace(old, "let cache_dir = wasm_cache_dir();")
    stub.write_text(text)

    schedule = src / "schedule.rs"
    text = schedule.read_text()
    if text.count(old) != 1:
        sys.exit(f"ERROR: schedule.rs: expected 1 temp_dir cache site, "
                 f"found {text.count(old)}; update patch-frontend.py")
    schedule.write_text(text.replace(
        old, "let cache_dir = crate::stub::wasm_cache_dir();"))


if __name__ == "__main__":
    main()
