# Patched dependencies

- `xattr` 0.2.3 (MIT/Apache-2.0, pulled in by GPUI): newer `libc` no longer exports
  `ENOATTR` on Linux, so it uses the equivalent `ENODATA` there. One-line change in
  `src/sys/mod.rs`. Remove this patch once GPUI depends on a fixed `xattr`.
