# 1. Split the app into a Cargo workspace

Status: accepted (#18)

The app was one crate with 21 flat modules. The player, the editing code and the UI
depended on each other in ways nobody could see, so none of them could be reused or
tested alone.

Decision: four library crates (`ommata-core`, `ommata-player`, `ommata-render`,
`ommata-ui`) and the `ommata` binary, with the dependency direction fixed by Cargo.

Consequences: reusable parts, tests per crate, faster partial rebuilds. Every crate
that links FFmpeg needs the shared `build.rs` and a `static` feature.
