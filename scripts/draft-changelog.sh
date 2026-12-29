#!/bin/sh
# Usage: draft-changelog.sh
#
# Run in the directory with Cargo.toml and CHANGELOG.md. Adds a section to CHANGELOG.md for the
# version in Cargo.toml, from the titles of the pull requests merged into main since the last version
# tag. A person then edits it. If it fails, it changes nothing.

set -eu

# Titles can be in any encoding. Some versions of sed and awk stop at a byte that they cannot read.
export LC_ALL=C

. "$(dirname "$0")/changelog-lib.sh"

[ -f CHANGELOG.md ] ||
	fail "CHANGELOG.md: there is no such file. Create it with the line \`# Changelog\`."

# The new changelog. It replaces the old one only when it is complete. While it exists, no other run
# can start: with -C, the shell fails to create a file that exists.
new=CHANGELOG.md.new
(set -C && : >"$new") 2>/dev/null ||
	fail "$new exists. Another run may be writing it. If none is, delete or move the file."
trap 'rm -f "$new"' EXIT
trap 'exit 1' HUP INT TERM

version=$(package_version)
headings=$(changelog_headings)

# Also finds a heading of another form, such as `## [v0.2.0]`.
existing=$(printf '%s\n' "$headings" | awk -v version="$version" '
	{
		line = $1
		sub(/:.*/, "", line)
		name = $2
		gsub(/[][]/, "", name)
		sub(/^v/, "", name)
		if (name == version "") { print line; exit }
	}
')
[ -z "$existing" ] ||
	fail "CHANGELOG.md: line $existing already has a section for $version. Set the version in Cargo.toml to the next one, or remove that section to draft it again."

shallow=$(git rev-parse --is-shallow-repository)
[ "$shallow" != true ] ||
	fail "This clone has only part of the history. Run \`git fetch --unshallow --tags\` first."

# The highest version that is tagged in the history of this commit.
tag=$(git for-each-ref --merged HEAD --sort=-version:refname --format='%(refname)' 'refs/tags/v*' |
	sed 's|^refs/tags/||' | grep -Ex 'v[0-9]+\.[0-9]+\.[0-9]+' | sed -n 1p)

# The first line of each merge commit into main, newest first. Commits come before their parents, so
# one pass can follow the first parents from HEAD. A pull request's own commits are never reached:
# they can have merges of their own, even of a fork's pull requests. Only a merge of main, such as
# into a release branch, is followed on every side, and is not printed.
commits=$(git log --topo-order --no-show-signature --encoding=UTF-8 --format='%H %P%n%s' \
	${tag:+"^refs/tags/$tag"} HEAD)
subjects=$(printf '%s\n' "$commits" | awk '
	NR % 2 { count = split($0, hashes, " "); next }
	NR == 2 || (hashes[1] in reached) {
		of_main = ($0 ~ /^Merge (remote-tracking )?branch \047([^ \047]*\/)?main\047( of [^ ]+)?( into [^ ]+)?$/)
		for (i = 2; i <= (of_main ? count : 2); i++) reached[hashes[i]]
		if (count > 2 && !of_main) print
	}
')

# A line that Gitea writes becomes `NUMBER TITLE`. The title can have quotes, so it ends at the last
# one that a number follows. A pull request into another branch than main is left out. Any other line
# could be a pull request whose merge message was edited, so it becomes `- LINE`.
pulls=$(printf '%s\n' "$subjects" | sed -n "
	/^\$/d
	s/^Merge pull request '\(.*\)' (#\([0-9][0-9]*\)) from [^ ]* into main\$/\2 \1/p
	t
	/^Merge pull request '.*' (#[0-9]*) from [^ ]* into [^ ]*\$/d
	s/^/- /p
")
[ -n "$pulls" ] ||
	fail "No merge commit of a pull request into main was found${tag:+ since $tag}. Merge pull requests with a merge commit, or write the section by hand."

section=$(
	printf '## %s - %s\n' "$version" "$(date +%Y-%m-%d)"
	printf '%s\n' "$pulls" | awk '
		# In a scope, `)` ends it only before `:` or `!`, so that it can hold both `(` and `:`.
		{
			if ($1 == "-") { other = other $0 "\n"; next }
			number = $1
			title = substr($0, length(number) + 2)
			text = title
			type = ""
			if (match(title, /^[A-Za-z0-9_-]+(\(([^)]|\)+[^):!])*\)+)?!?:[ \t]*/)) {
				type = tolower(substr(title, 1, RLENGTH))
				text = substr(title, RLENGTH + 1)
			}
			entry = " (#" number ")"
			if (type ~ /!:[ \t]*$/) breaking = breaking "- " text entry ". TODO: say what to do.\n"
			else if (type ~ /^feat[(:]/) added = added "- " text entry "\n"
			else if (type ~ /^fix[(:]/) fixed = fixed "- " text entry "\n"
			else other = other "- " title entry "\n"
		}
		function part(name, entries) {
			if (entries != "") printf "\n### %s\n\n%s", name, entries
		}
		END {
			part("Breaking changes", breaking)
			part("Added", added)
			part("Fixed", fixed)
			if (other != "")
				part("Other", "TODO: move each entry to a part above or delete it, then delete this part.\n\n" other)
		}
	'
)

# Above the newest section, or at the end if there is none.
printf '%s\n' "$section" | awk -v newest="${headings%%:*}" '
	NR == FNR { section = section $0 "\n"; next }
	FNR == newest { add_section(); print "" }
	{ print; previous = $0 }
	END { if (newest == "") add_section() }
	function add_section() {
		if (previous != "") print ""
		printf "%s", section
	}
' - CHANGELOG.md >"$new"
mv "$new" CHANGELOG.md

echo "Added a section for $version to CHANGELOG.md, with the pull requests merged${tag:+ since $tag}. Edit it, and do what each TODO asks."
