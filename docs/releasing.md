# Releasing

This page is for maintainers.

## CI and releases

- **CI** (`.github/workflows/ci.yml`) runs on every PR into `dev`, `staging` or `main`, on pushes to those branches, in the merge queue, and on manual **Run workflow**. It lints and tests; it does **not** publish a release. See [CI](ci.md).
- **Release** (`.github/workflows/release.yml`) publishes multi-platform binaries only when you cut a version tag (or manually with `create_release`).

This repository releases the CLI only. The desktop app is developed and released from a separate repository.

Supported release targets:

| Asset | Platform |
|-------|----------|
| `loop-x86_64-unknown-linux-gnu.tar.gz` | Linux x86_64 |
| `loop-aarch64-unknown-linux-gnu.tar.gz` | Linux ARM64 |
| `loop-x86_64-apple-darwin.tar.gz` | macOS Intel |
| `loop-aarch64-apple-darwin.tar.gz` | macOS Apple Silicon |

## Branches

Work moves in sprints of 2 weeks. There are three long-lived branches.

| Branch | Holds | Who merges into it |
|--------|-------|--------------------|
| `dev` | All features in progress, together | Any feature branch, after the fast CI gate. No review |
| `staging` | The features that will be in the next release | A feature branch, after full CI and one review |
| `main` | Released code | Only `staging`, or a `hotfix/*` branch |

The rules:

1. **Branch from `main`.** Not from `dev` or `staging`.
2. **Nothing merges out of `dev`.** A feature goes to `staging` with a second PR from the same feature branch. Do not merge `dev` into a feature branch.
3. **Only `staging` merges into `main`**, as one set, at the end of the sprint. Use a merge commit, not a squash, so that the commits keep their IDs.

The `Flow guard` job in CI refuses a PR that breaks rule 2 or 3.

A feature:

1. Make a branch from `main`.
2. Open PR 1 into `dev`. Merge it when CI is green.
3. Test on dev. Correct defects on the branch and merge into `dev` again.
4. Open PR 2 from the same branch into `staging`.

Special cases:

- **Conflict with `dev`.** Make `dev-merge/<name>` from `dev`, merge the feature branch into it, and open that PR into `dev`. The feature branch stays clean.
- **Conflict with `staging`.** Merge `staging` into the feature branch. All of `staging` goes to `main`, so this is safe.
- **A feature fails on staging.** Revert its merge in `staging` before the freeze.
- **A hotfix.** Make `hotfix/<name>` from `main` and open a PR into `main`. Tag a patch version. Then merge `main` into `staging` and `dev`.
- **A PR from a fork.** See [Contributing](../.github/CONTRIBUTING.md#pull-requests-from-forks).

### Sprint reset

At the start of a sprint, set `dev` and `staging` back to `main`: **Actions → Sprint reset → Run workflow**, once for each branch. `main` is never reset.

- `dev`: all commits that are only on `dev` are discarded. A feature that is not ready stays on its branch; merge it into the new `dev`.
- `staging`: the run stops if `staging` has commits that `main` does not have.

### The web repository

The web repository has branches with the same names. When `dev` or `staging` moves here, the `Notify loop-web` workflow tells it, and it builds its branch of the same name with the new tip of this branch. Thus, for a change in the two repositories, merge here first.

## Cut a release

1. Stop feature merges into `staging` (the freeze).
2. On a branch from `main` (for example `release/0.7.2`), bump `[workspace.package] version` in the root `Cargo.toml`. It must match the tag without the `v` prefix; the Release workflow stops if they differ. Run `cargo update --workspace` so `Cargo.lock` has the same version (release builds use `--locked`). Merge this branch into `staging` with a PR.
3. Open a PR from `staging` into `main` and merge it with a merge commit. A ruleset on `main` refuses direct pushes.
4. Tag the merge commit on `main` and push the tag:

```bash
git fetch origin
git tag v0.7.2 origin/main
git push origin v0.7.2
```

That starts the Release workflow, builds all targets, and creates a GitHub Release
with archives, `.sha256` checksums, and `install.sh`.

Before tagging, require the Linux and macOS lifecycle tests in CI to
pass (`cargo test -p loop-update --locked`). They check running-binary updates,
rollback, uninstall and preservation of user data. See
[Install and update](install-update.md) and the incremental
[repository structure migration](repo-structure.md).

## Publisher verification follow-up

Release SHA-256 files verify integrity against the value published on GitHub.
They do not independently verify publisher identity. Before claiming publisher
verification, choose GitHub artifact attestations or signed manifests with an
embedded verification key. Define key rotation and revocation, verify before
running the staged binary, and test rejection of an unsigned, altered or
incorrectly signed artifact on all supported platforms. Keep this separate from
the current integrity-checking updater.
