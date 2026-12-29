#!/bin/sh
# Usage: check-changelog.sh [TAG]
#
# Run in the directory with Cargo.toml and CHANGELOG.md. Fails unless the newest section of
# CHANGELOG.md is for the version in Cargo.toml and has no TODO left. With TAG, TAG must also be
# v followed by that version.

set -eu

fail() {
	echo "$1" >&2
	exit 1
}

# The version of the package, not of a dependency that has a table of its own. TOML allows comments
# after a table's name, and single quotes. A multi-line string could hold a line that looks like the
# version, so one that comes first is refused.
version=$(awk -F "[\"']" '
	/"""|\047\047\047/ { print "multi-line"; exit }
	/^[ \t]*\[/ { package = ($0 ~ /^[ \t]*\[package\][ \t]*(#.*)?$/) }
	package && /^[ \t]*version[ \t]*=/ { print $2; exit }
' Cargo.toml)
[ -n "$version" ] ||
	fail "Cargo.toml: cannot read the version. Set \`version = \"X.Y.Z\"\` in [package]."
[ "$version" != multi-line ] ||
	fail "Cargo.toml: there is a multi-line string before the version. Move [package] to the top, with \`version\` as its first key."

# The newest heading, then each line with a TODO in its section. A `##` line in a fenced code block
# is an example, not a heading. A heading can be indented, or have a tab after `##`, so such lines
# are found too, and then rejected for their form. As in Markdown, four spaces make a line code, so
# it opens and closes no block.
section=
if [ -f CHANGELOG.md ]; then
	comment=$(awk '/<!--/ { print FNR; exit }' CHANGELOG.md)
	[ -z "$comment" ] ||
		fail "CHANGELOG.md: line $comment has an HTML comment, which could hide a section. Remove it."
	section=$(awk '
		{
			text = $0
			sub(/^ ? ? ?/, "", text)
			if (fence != "") {
				# Closed by at least as many of the same character, and nothing else.
				if (index(text, fence) == 1 && text ~ /^(`+|~+)[ \t]*$/) fence = ""
			} else if (text ~ /^```+[^`]*$/ || text ~ /^~~~+/) {
				match(text, /^(`+|~+)/)
				fence = substr(text, 1, RLENGTH)
			} else if ($0 ~ /^ ? ? ?##([ \t]|$)/) {
				if (++sections == 1) print
				next
			}
		}
		sections == 1 && /TODO/ { print "line " FNR ": " $0 }
	' CHANGELOG.md)
fi
heading=$(printf '%s\n' "$section" | sed -n 1p)
todos=$(printf '%s\n' "$section" | sed 1d)
[ -n "$heading" ] ||
	fail "CHANGELOG.md: there is no version section. Add one headed \`## $version - YYYY-MM-DD\`."
printf '%s\n' "$heading" | grep -Eqx '## [0-9]+\.[0-9]+\.[0-9]+ - [0-9]{4}-[0-9]{2}-[0-9]{2}' ||
	fail "CHANGELOG.md: the newest section is headed \`$heading\`. Head it \`## $version - YYYY-MM-DD\`."

newest=${heading#'## '}
newest=${newest%% *}
[ "$newest" = "$version" ] ||
	fail "CHANGELOG.md: the newest section is for $newest, but Cargo.toml has $version. Add a section for $version at the top, or set the version in Cargo.toml to $newest."

[ -z "$todos" ] ||
	fail "CHANGELOG.md: the section for $version still has a TODO. Do what each one asks, then remove it:
$todos"

if [ $# -gt 0 ] && [ "$1" != "v$version" ]; then
	printf '%s\n' "$1" | grep -Eqx 'v[0-9]+\.[0-9]+\.[0-9]+' ||
		fail "The tag \`$1\` is not vX.Y.Z. For this version, it is v$version."
	fail "The tag $1 does not agree with Cargo.toml and CHANGELOG.md, which have $version. Tag this version v$version."
fi
