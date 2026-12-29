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

# The first lines of the merge commits. Those that Gitea writes become `NUMBER TITLE`. The title can
# have quotes, so it ends at the last one that a number follows. Merges of branches, and of pull
# requests into another branch than main, are left out. Any other line could be a pull request whose
# merge message was edited, so it becomes `- LINE`.
subjects=$(git log --merges --topo-order --no-show-signature --encoding=UTF-8 --format=%s \
	${tag:+"^refs/tags/$tag"} HEAD)
pulls=$(printf '%s\n' "$subjects" | sed -n "
	/^\$/d
	s/^Merge pull request '\(.*\)' (#\([0-9][0-9]*\)) from [^ ]* into main\$/\2 \1/p
	t
	/^Merge pull request '.*' (#[0-9]*) from [^ ]* into [^ ]*\$/d
	/^Merge branch /d
	/^Merge remote-tracking branch /d
	s/^/- /p
")
[ -n "$pulls" ] ||
	fail "No merge commit of a pull request into main was found${tag:+ since $tag}. Merge pull requests with a merge commit, or write the section by hand."

section=$(
	printf '## %s - %s\n' "$version" "$(date +%Y-%m-%d)"
	printf '%s\n' "$pulls" | awk '
		{
			if ($1 == "-") { other = other $0 "\n"; next }
			number = $1
			title = substr($0, length(number) + 2)
			text = title
			type = ""
			if (match(title, /^[A-Za-z0-9_-]+(\([^:]*\))?!?:[ \t]*/)) {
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

# Above the newest section, or at the end if there is none. The new file replaces the old one only
# when it is complete.
new=CHANGELOG.md.new
trap 'rm -f "$new"' EXIT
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
