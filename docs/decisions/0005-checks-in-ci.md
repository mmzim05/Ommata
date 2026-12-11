# 5. One check script, run locally and in CI

Status: accepted (#33, #34)

`scripts/check.sh` runs `cargo fmt --check`, `cargo clippy -D warnings` and the tests.
GitHub Actions runs the same script on every push to `main` and every pull request, so
the two cannot drift. GPU and VA-API tests are ignored on the hosted runner and run
locally.
