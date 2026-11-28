# Notes for Claude

## Program version

The version is the constant `VERSION` in `crates/gm-text/src/lib.rs`
(currently `1.0.0`). Keep `[workspace.package] version` in the root
`Cargo.toml` equal to it.

Rules for every change you make to the program:

- Increase the third digit (patch) by one, e.g. `1.0.0` → `1.0.1`, in both places.
- If the user explicitly asks for a different version number, use exactly that instead.
- If the previous changes are not committed yet (the working tree already has
  uncommitted changes, so the version was already bumped for this batch), do
  NOT increase the version again. Check with `git status` / `git diff` first.
