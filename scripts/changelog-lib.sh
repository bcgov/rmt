# Functions for the scripts that read CHANGELOG.md and Cargo.toml in the current directory.
# Source this file: it does nothing on its own.
# shellcheck shell=sh

fail() {
	echo "$1" >&2
	exit 1
}

# Prints the version of the package, not of a dependency that has a table of its own. TOML allows
# comments after a table's name, and single quotes. A multi-line string could hold a line that looks
# like the version, so one that comes first is refused.
package_version() {
	found=$(awk -F "[\"']" '
		/"""|\047\047\047/ { print "multi-line"; exit }
		/^[ \t]*\[/ { package = ($0 ~ /^[ \t]*\[package\][ \t]*(#.*)?$/) }
		package && /^[ \t]*version[ \t]*=/ { print $2; exit }
	' Cargo.toml)
	[ -n "$found" ] ||
		fail "Cargo.toml: cannot read the version. Set \`version = \"X.Y.Z\"\` in [package]."
	[ "$found" != multi-line ] ||
		fail "Cargo.toml: there is a multi-line string before the version. Move [package] to the top, with \`version\` as its first key."
	printf '%s\n' "$found"
}

# Prints each version heading of CHANGELOG.md as LINE:HEADING. A `##` line in a fenced code block is
# an example, not a heading. A heading can be indented, or have a tab after `##`, so such lines are
# found too. As in Markdown, four spaces make a line code, so it opens and closes no block.
changelog_headings() {
	[ -f CHANGELOG.md ] || return 0
	comment=$(awk '/<!--/ { print FNR; exit }' CHANGELOG.md)
	[ -z "$comment" ] ||
		fail "CHANGELOG.md: line $comment has an HTML comment, which could hide a section. Remove it."
	found=$(awk '
		{
			text = $0
			sub(/^ ? ? ?/, "", text)
			if (fence != "") {
				# Closed by at least as many of the same character, and nothing else.
				if (index(text, fence) == 1 && text ~ /^(`+|~+)[ \t]*$/) fence = ""
			} else if (text ~ /^```+[^`]*$/ || text ~ /^~~~+/) {
				match(text, /^(`+|~+)/)
				fence = substr(text, 1, RLENGTH)
				opened = FNR
			} else if ($0 ~ /^ ? ? ?##([ \t]|$)/) {
				headings = headings FNR ":" $0 "\n"
			}
		}
		END { printf "%s", (fence == "" ? headings : "unclosed " opened) }
	' CHANGELOG.md)
	case $found in
	"unclosed "*)
		fail "CHANGELOG.md: the code block that starts at line ${found#unclosed } is not closed, which could hide a section. Close it."
		;;
	esac
	printf '%s\n' "$found"
}
