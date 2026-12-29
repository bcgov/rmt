#!/bin/sh
# Usage: check-changelog.sh [TAG]
#
# Run in the directory with Cargo.toml and CHANGELOG.md. Fails unless the newest section of
# CHANGELOG.md is for the version in Cargo.toml and has no TODO left. With TAG, TAG must also be
# v followed by that version.

set -eu

. "$(dirname "$0")/changelog-lib.sh"

version=$(package_version)

# The newest heading is the first, and its section ends at the second.
headings=$(changelog_headings)
first=$(printf '%s\n' "$headings" | sed -n 1p)
second=$(printf '%s\n' "$headings" | sed -n 2p)
heading=${first#*:}
[ -n "$heading" ] ||
	fail "CHANGELOG.md: there is no version section. Add one headed \`## $version - YYYY-MM-DD\`."
printf '%s\n' "$heading" | grep -Eqx '## [0-9]+\.[0-9]+\.[0-9]+ - [0-9]{4}-[0-9]{2}-[0-9]{2}' ||
	fail "CHANGELOG.md: the newest section is headed \`$heading\`. Head it \`## $version - YYYY-MM-DD\`."

newest=${heading#'## '}
newest=${newest%% *}
[ "$newest" = "$version" ] ||
	fail "CHANGELOG.md: the newest section is for $newest, but Cargo.toml has $version. Add a section for $version at the top, or set the version in Cargo.toml to $newest."

todos=$(awk -v first="${first%%:*}" -v second="${second%%:*}" '
	FNR > first && (second == "" || FNR < second + 0) && /TODO/ { print "line " FNR ": " $0 }
' CHANGELOG.md)
[ -z "$todos" ] ||
	fail "CHANGELOG.md: the section for $version still has a TODO. Do what each one asks, then remove it:
$todos"

if [ $# -gt 0 ] && [ "$1" != "v$version" ]; then
	printf '%s\n' "$1" | grep -Eqx 'v[0-9]+\.[0-9]+\.[0-9]+' ||
		fail "The tag \`$1\` is not vX.Y.Z. For this version, it is v$version."
	fail "The tag $1 does not agree with Cargo.toml and CHANGELOG.md, which have $version. Tag this version v$version."
fi
