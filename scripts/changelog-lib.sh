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

# Prints each version heading of CHANGELOG.md as LINE:HEADING.
changelog_headings() {
	[ -f CHANGELOG.md ] || return 0
	comment=$(awk '/<!--/ { print FNR; exit }' CHANGELOG.md)
	[ -z "$comment" ] ||
		fail "CHANGELOG.md: line $comment has an HTML comment, which could hide a section. Remove it."
	headings_of <CHANGELOG.md
}

# Prints each line of the newest section of CHANGELOG.md, with its heading, as LINE:TEXT. The newest
# heading is the first, and its section ends at the second.
newest_section() {
	sections=$(changelog_headings)
	printf '%s\n' "$sections" | awk '
		NR == FNR { if (FNR <= 2) line[FNR] = $0 + 0; next }
		line[1] && FNR >= line[1] && (!line[2] || FNR < line[2]) { print FNR ":" $0 }
	' - CHANGELOG.md
}

# Prints each version heading of stdin as LINE:HEADING. A `##` line in a fenced code block is an
# example, not a heading. A heading can be indented, or have a tab after `##`, so such lines are
# found too. As in Markdown, four spaces make a line code, so it opens no block. A block in a list
# can open after the marker of its item, and close with up to three spaces more than the item has. The
# item is not known here, so the spaces before the opening count instead.
headings_of() {
	awk '
		{
			match($0, /^ */)
			indent = RLENGTH
			text = substr($0, indent + 1)
			if (fence != "") {
				# Closed by at least as many of the same character, and nothing else.
				if (indent <= opened + 3 && index(text, fence) == 1 && text ~ /^(`+|~+)[ \t]*$/) fence = ""
				next
			}
			if (indent > 3) next
			if (match(text, /^([-*+]|[0-9]+[.)])  ? ? ?[`~]/)) {
				indent += RLENGTH - 1
				text = substr(text, RLENGTH)
			}
			if (text ~ /^```+[^`]*$/ || text ~ /^~~~+/) {
				match(text, /^(`+|~+)/)
				fence = substr(text, 1, RLENGTH)
				opened = indent
			} else if (text ~ /^##([ \t]|$)/) {
				print FNR ":" $0
			}
		}
	'
}
