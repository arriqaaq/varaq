# Vendored GlueSQL

`gluesql-core/` is GlueSQL's core crate, version 0.21.0, as published on crates.io. The
`.crate` file it was unpacked from has SHA-256
`7181bbbbbd34522ff701761284b027bf1942370c409126c425692feab7c4b686`, the checksum crates.io
records for it. `.cargo_vcs_info.json` names the GlueSQL commit it was packaged from,
`9d3540152844c117e38454549ac166b1b6d59b2a` (the v0.21.0 release).

Both `integrations/gluesql` and `integrations/gluesql-bench` build against this copy through
`[patch.crates-io]`, so every GlueSQL 0.21 storage in the benchmarks runs on the same core.
