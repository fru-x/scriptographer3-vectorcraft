# Fixing a bug

How a fix goes, from finding it to merging it. One bug, one branch, one pull request.

## Where to look

- `docs/gaps.md` ranks the work: **G6** (Automation and scripting) holds Scriptographer's done, its
  limits and what is missing; **G11** lists correctness bugs in the core tools and **G12** the panels
  that don't act yet. G1 is interaction fidelity, not scripting.
- `docs/target-app-parity.md` for what the target app does.
- Scriptographer's code: `crates/ui-egui/src/scripts.rs` (the panel, the `__init__` scripts, running
  and stopping, the console, the Tool), `crates/ui-egui/src/panels/scriptographer*.rs`,
  `crates/scriptographer/src/lib.rs` and `worker.rs`.
- Its tests: `crates/ui-egui/src/tests/scripts.rs`, `crates/scriptographer/tests/worker.rs`.

A good bug is one the app reports as done while the user sees nothing, or the other way round.

## Planning it

1. The symptom, in one sentence, as a user meets it.
2. The cause, as `file:line`.
3. The smallest change that fixes it, touching nothing else.
4. A test that fails without the change and passes with it.

## Commands

```sh
# A clean base
git checkout feature/scriptographer
git pull

# The branch
git checkout -b fix/scriptographer-<short-name>

# The change and its test

# Local checks
cargo fmt --check
cargo test -p vectorcraft-ui-egui --lib scripts::     # or -p vectorcraft-scriptographer
cargo clippy -p vectorcraft-ui-egui --all-targets 2>&1 | grep -E "scripts\.rs"

# The commit
git add <files>
git commit -m "S1: <what changes, in one line>"

# The pull request, against feature/scriptographer
git push -u origin fix/scriptographer-<short-name>
gh pr create --base feature/scriptographer --head fix/scriptographer-<short-name> \
  --title "S1: <title>" \
  --body '<what, why, the test that covers it, and what ran and what did not>'

# The merge
gh pr merge <n> --merge --delete-branch
git checkout feature/scriptographer
git pull
git fetch --prune
```

## Pitfalls

- A checkout of this fork runs no GitHub workflow, so `gh pr checks` says "no checks reported": the
  local checks are the verification.
- `cargo nextest` is not always installed; `cargo test` and `cargo xtask test -p <crate>` work without
  it.
- A newer local clippy reports warnings on code this branch never touched. Filter by the files the
  fix changes, and leave them alone: they belong to a lint PR of their own.
- Staged changes left over from a merged fix stop a merge; `git stash push -m "leftovers"`, merge, then
  `git stash drop`.
- A merge commit opens an editor: `Esc`, `:wq` accepts the message, `:cq` aborts.
- The commit messages of the Scriptographer fixes start with `S1:`, as pull requests #15–#28 do.

## The log

`plan/scriptographer-fixes.md` (gitignored) keeps one entry per fix: symptom, cause, change, test and
pull request, plus the candidates still to look at.
