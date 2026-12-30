#!/bin/sh
# Usage: check-release.sh TAG
#
# Run in a checkout of TAG, with the whole history of main. Fails unless TAG can be released: it
# agrees with Cargo.toml and CHANGELOG.md, is on a commit of main, is still where it was, and has no
# release yet. scripts/github-lib.sh names the variables that this needs.

set -eu

scripts=$(dirname "$0")
. "$scripts/changelog-lib.sh"
. "$scripts/github-lib.sh"

tag=$1

# From here on, the tag is known to have only `v`, digits and dots.
sh "$scripts/check-changelog.sh" "$tag"

shallow=$(git rev-parse --is-shallow-repository)
[ "$shallow" != true ] ||
	fail "This clone has only part of the history. Run \`git fetch --unshallow\` first."

# Only the commits that main itself was at: its first parents. Those of a pull request are not among
# them, and draft-changelog.sh would not find a tag there.
commit=$(git rev-parse HEAD)
on_main=$(git rev-list --first-parent refs/remotes/origin/main --)
printf '%s\n' "$on_main" | grep -x "$commit" >/dev/null ||
	fail "The tag $tag is not on a commit of main. Delete it, and tag the merge commit of the release pull request."

response=$(mktemp)
trap 'rm -f "$response"' EXIT
trap 'exit 1' HUP INT TERM
status=$(github GET "releases/tags/$tag" "$response") ||
	fail "Cannot tell whether $tag has a release, because the request to GitHub failed."
case $status in
	404) ;;
	200) fail_already_released "$tag" ;;
	*) fail "Cannot tell whether $tag has a release. GitHub answered with status $status:
$(cat "$response")" ;;
esac

# Asks the remote, because the tag could have been deleted or pushed again since the checkout. This
# comes last, to leave as little time as possible before create-release.sh creates the release. An
# annotated tag also has a line for its commit, which ends in ^{} and comes last.
remote=$(git ls-remote origin "refs/tags/$tag" "refs/tags/$tag^{}")
tagged=$(printf '%s\n' "$remote" | awk -v ref="refs/tags/$tag" '
	$2 == ref || $2 == ref "^{}" { commit = $1 }
	END { print commit }
')
[ "$tagged" = "$commit" ] ||
	fail "The tag $tag is no longer on commit $commit, which this run checks. If it was pushed again, use the run that this started."
