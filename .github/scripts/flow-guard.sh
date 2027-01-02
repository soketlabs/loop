#!/usr/bin/env bash
# Enforces the branch flow on a pull request. See docs/releasing.md.
#
#   feature (from main) -> dev        tested together; nothing merges out of dev
#   feature (from main) -> staging    the same branch, a second pull request
#   staging             -> main       the only way into main, apart from hotfix/*
#
# Input (environment):
#   BASE_REF   branch the pull request merges into
#   HEAD_REF   branch the pull request comes from
#   BASE_REPO  owner/name of the base repository
#   HEAD_REPO  owner/name of the head repository (a fork differs from BASE_REPO)
#   HEAD_SHA   tip of the pull request; default HEAD^2 (the checkout is the
#              merge commit of the pull request)
#
# The repository must have full history and the remote branches of origin.
set -euo pipefail

base="${BASE_REF:?BASE_REF is not set}"
head="${HEAD_REF:?HEAD_REF is not set}"
base_repo="${BASE_REPO:-}"
head_repo="${HEAD_REPO:-$base_repo}"

fail() {
  echo "::error::$*"
  exit 1
}

case "$base" in
  main)
    if [ "$head_repo" != "$base_repo" ]; then
      fail "A pull request from a fork into main is for review only. A maintainer moves its commits to a contrib/pr-<number> branch, and that branch goes through dev and staging. The commits keep their author. See CONTRIBUTING.md."
    fi
    case "$head" in
      staging | hotfix/*) ;;
      *) fail "Only staging or a hotfix/* branch can merge into main. This pull request comes from '$head'. Open it into dev, then into staging." ;;
    esac
    ;;
  staging)
    if [ "$head_repo" = "$base_repo" ] && [ "$head" = dev ]; then
      fail "dev cannot merge into staging. Open a pull request from your feature branch into staging."
    fi
    if git rev-parse -q --verify refs/remotes/origin/dev >/dev/null; then
      head_sha="${HEAD_SHA:-$(git rev-parse HEAD^2)}"
      # Commits made on dev itself: the merges of other features into dev.
      # A feature branch has them only if dev was merged into it.
      dev_own="$(git rev-list --first-parent origin/main..origin/dev)"
      if [ -n "$dev_own" ]; then
        found="$(git rev-list "origin/staging..$head_sha" | grep -Fx -f <(printf '%s\n' "$dev_own") | head -n 1 || true)"
        if [ -n "$found" ]; then
          fail "This branch contains commit ${found:0:9}, which was made on dev. dev was merged into it, so it would bring other features into staging. Make the branch from main again and move only your commits to it."
        fi
      fi
    fi
    ;;
esac

echo "Flow guard passed: '$head' -> '$base'."
