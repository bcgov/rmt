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

# main, and the branch that it tracks or else origin/main, which can be newer. HEAD, if there is
# neither.
upstream=$(git for-each-ref --format='%(upstream)' refs/heads/main)
main=
for ref in refs/heads/main "${upstream:-refs/remotes/origin/main}"; do
	if git rev-parse --quiet --verify "$ref^{commit}" >/dev/null; then main="$main $ref"; fi
done
: "${main:=HEAD}"

# The commits that were made on main: its first parents. Those of a pull request are not among them.
# They can have merges and tags of their own, even of a fork.
# shellcheck disable=SC2086 # One argument for each.
on_main=$(git rev-list --first-parent $main --)
# With those of this branch since it left main.
# shellcheck disable=SC2086
mainline=$(git rev-list --first-parent HEAD $main --)

# The highest version that is tagged on main, in the history of HEAD. An annotated tag has the commit
# in its third field.
tags=$(git for-each-ref --merged HEAD --sort=-version:refname \
	--format='%(refname) %(objectname) %(*objectname)' 'refs/tags/v*')
tag=$(printf '%s\n\n%s\n' "$on_main" "$tags" | awk '
	!listed { if ($0 == "") listed = 1; else on_main[$0]; next }
	!found && $1 ~ /^refs\/tags\/v[0-9]+\.[0-9]+\.[0-9]+$/ && ((NF > 2 ? $3 : $2) in on_main) {
		found = 1
		print substr($1, length("refs/tags/") + 1)
	}
')

# The first line of each merge commit of the mainline since then, newest first. A merge of main itself,
# such as into a release branch, is left out. GitHub writes `Merge pull request #NUMBER from BRANCH`,
# and the title as the next line of text. Such a merge is printed as Gitea wrote it, which has both in
# one line, because older commits are from there. %w puts a space before each line of the rest.
merges=$(git log --merges --topo-order --no-show-signature --encoding=UTF-8 \
	--format='%H %P%n%s%n%w(0,1,1)%b%w(0,0,0)' \
	${tag:+"^refs/tags/$tag"} HEAD)
subjects=$(printf '%s\n\n%s\n' "$mainline" "$merges" | awk '
	!listed { if ($0 == "") listed = 1; else mainline[$0]; next }
	in_subject { subject = $0; in_subject = 0; next }
	/^ / { if (title == "") { title = $0; sub(/^ +/, "", title) } next }
	$0 == "" { next }
	{
		print_subject()
		count = split($0, hash, " ")
		wanted = (hash[1] in mainline)
		for (i = 3; i <= count; i++) if (hash[i] in mainline) wanted = 0
		title = ""
		in_subject = 1
	}
	END { print_subject() }
	function print_subject(word) {
		if (!wanted) return
		if (title != "" && subject ~ /^Merge pull request #[0-9]+ from [^ ]+$/) {
			split(subject, word, " ")
			subject = "Merge pull request \047" title "\047 (" word[4] ") from " word[6] " into main"
		}
		print subject
	}
')

# A line in the form of Gitea becomes `NUMBER TITLE`. The title can have quotes, so it ends at the last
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

# At the end of the changelog, the section could become part of a code block.
if [ -z "$headings" ]; then
	probe=$({ cat CHANGELOG.md; printf '\n## \n'; } | headings_of)
	[ -n "$probe" ] ||
		fail "CHANGELOG.md: the last code block is not closed, so a new section would be part of it. Close it."
fi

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
