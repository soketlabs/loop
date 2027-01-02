# CI

This page is for maintainers. Loop supports Linux and macOS only, so no
workflow has a Windows job or step.

## Workflows

| Workflow | File | Runs on | Does |
|----------|------|---------|------|
| CI | `.github/workflows/ci.yml` | push to `main`, `dev` or `staging`; PR into `main`, `staging` or `dev`; merge queue; manual | Format, lint, tests, flow guard |
| Release | `.github/workflows/release.yml` | tag `v*.*.*`; manual | Builds, signs, publishes. See [Releasing](releasing.md) |
| Notify loop-web | `.github/workflows/notify-web.yml` | push to `dev` or `staging` | Tells the web repository that the branch moved |
| Sprint reset | `.github/workflows/sprint-reset.yml` | manual | Sets `dev` or `staging` back to `main`. See [Releasing](releasing.md) |

The desktop app is developed in a separate repository and has its own CI.

## CI jobs

| Job | Runner | What it runs |
|-----|--------|--------------|
| `Changes` | Linux | Reads the changed files of a PR and sets `rust` |
| `Lint (fmt + clippy)` | Linux | `cargo fmt`, ShellCheck, clippy for: the workspace, loop-cli without telemetry, loop-cli without the usage view, and **with `orchestration`** |
| `Test (ubuntu-latest)` | Linux | `cargo test --locked` (default members), `bash -n install.sh` |
| `Test (macos-latest)` | macOS | `cargo test` for the crates that have OS-specific code (see below), `bash -n install.sh` |
| `Test (ubuntu-latest, feature sets)` | Linux | Tests without telemetry, and tests with `orchestration` |
| `Flow guard` | Linux | On a PR only. Refuses a PR that breaks the branch flow (`.github/scripts/flow-guard.sh`) |
| `CI gate` | Linux | Passes when all jobs passed or were skipped. **Require this one check.** |

All jobs run in parallel. There is no separate `cargo build` step: `cargo test`
builds the same binaries.

### Which jobs run

- Push to `main`, `dev` or `staging`, merge queue, manual run: all jobs.
- PR into `dev`: the fast gate. It runs `cargo fmt`, ShellCheck, the
  workspace clippy run and the Linux tests. It does not run the macOS tests,
  the other clippy feature sets or the feature-set tests. Many developers
  merge into `dev`, so this gate must be fast.
- After a merge into `dev`, the push runs all jobs. This run blocks nobody,
  but a red run means that `dev` is broken: correct it before more merges.
- PR into `staging` or `main`: all jobs.
- PR: `Flow guard` checks the branch names and the commits.
  - Into `main`: only `staging` or `hotfix/*`, and not from a fork.
  - Into `staging`: not `dev`, and no commit that was made on `dev`.
  - Into `dev`: no limit.
- PR: `Changes` looks at the files.
  - Only docs (`docs/`, root and `.github/` Markdown files, `resources/`,
    `LICENSE`, issue templates): the Rust jobs are skipped. The gate still
    passes, because skipped jobs count as passed.
  - Anything else: all jobs.
- A new push to a PR cancels the older run of that PR. Runs on `main`, `dev`
  and `staging` are never cancelled.

### Why these feature sets

`orchestration` is off by default, so the default clippy and test runs never
compile the code behind it. A defect in that code passed CI for this reason.
`--features loop-cli/orchestration` turns it on in loop-agent and loop-runtime
too. These sets run on Linux only: they have no OS-specific parts.

### What runs on macOS, and why

macOS minutes cost 10 times a Linux minute. macOS runs the tests of the crates
that have `cfg(target_os)` or `cfg(unix)` code: loop-agent (seatbelt sandbox,
host environment), loop-app-core, loop-cli, loop-runtime, loop-wire,
loop-telemetry, loop-mcp, loop-update (the update lifecycle) and
loop-test-support. loop-ai, loop-orchestration, loop-protocol, loop-acp and
loop-dashboard have no such code, so only Linux runs their tests. They still
compile on macOS as dependencies. A new crate runs on macOS until you add it
to the exclude list in `ci.yml`. Clippy is not run on macOS, so the
`cfg(target_os = "macos")` code is compiled (by the tests) but not linted.

### Caches

- `Swatinem/rust-cache`. Only `main` saves caches. PRs restore
  them, so per-PR copies do not push the shared caches out of the 10 GB limit.
- Lint and test have separate keys (`lint`, `test-<os>`): clippy and test
  builds make different files, and a cache key can be saved only once.
- The feature-set job restores `test-ubuntu-latest` and never saves. Its
  dependencies are the same.
- `CARGO_PROFILE_DEV_DEBUG=line-tables-only` keeps `target/` small.
- `cache-on-failure` saves the cache of a failed run on `main`.

### Other settings

- `permissions: contents: read` for every workflow. Only the release job can
  write.
- Actions are pinned to commit SHAs. `.github/dependabot.yml` opens weekly PRs
  to update them.
- Every job has `timeout-minutes`.

## Probes

`e1_recovery` and `e3_enforcement` are `#[ignore]` in the normal test run
(1 to 2 minutes each). They use the `faux` provider: no model tokens, no
network. E3 needs `--features orchestration`. The E3 harness switches off
external diff windows, so no probe opens a GUI.

CI does not run them. Run them by hand with the commands in
[E1](probes/e1-results.md) and [E3](probes/e3-results.md).

## Release workflow

Release semantics, artifact names and the signing steps and secrets did not
change. A tag run cannot restore the cache of an older tag (caches belong to a
ref, plus the default branch), so the release builds save a cache only on
`main`. To make a tag build warm, first run Release by hand on `main` without
"create_release".

## Not done, and why

- **cargo-nextest.** It can cut test wall time, but it does not run doctests,
  and it runs each test in its own process, so shared in-process state in
  tests behaves differently. Try it on a branch: install with
  `taiki-e/install-action`, run `cargo nextest run --locked` plus
  `cargo test --doc --locked`, and compare the times.
- **Shared cache for lint and test.** See Caches.
- **Clippy on macOS.** About one extra macOS minute per run (10 Linux minutes).
