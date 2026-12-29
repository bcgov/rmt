#!/bin/sh
# Usage: create-release.sh TAG
#
# Run in a checkout of TAG, with the whole history of main. Creates the Gitea release of TAG, with the
# newest section of CHANGELOG.md as its notes, if check-release.sh finds that it can be released. It
# never changes an existing release. scripts/gitea-lib.sh names the variables that this needs.

set -eu

# Some versions of awk stop at a byte that they cannot read in the user's encoding.
export LC_ALL=C

scripts=$(dirname "$0")
. "$scripts/changelog-lib.sh"
. "$scripts/gitea-lib.sh"

tag=$1

sh "$scripts/check-release.sh" "$tag"

# Without the empty lines at the end.
headings=$(changelog_headings)
notes=$(printf '%s\n' "$headings" | awk '
	NR == FNR { if (FNR <= 2) line[FNR] = $0 + 0; next }
	FNR >= line[1] && (!line[2] || FNR < line[2])
' - CHANGELOG.md)

# As the inside of a JSON string. In the replacements, awk reads `\\\\&` as a backslash and what was
# found.
notes=$(printf '%s\n' "$notes" | awk '
	{
		gsub(/[\\"]/, "\\\\&")
		gsub(/\t/, "\\t")
		gsub(/\r/, "\\r")
		printf "%s%s", (NR > 1 ? "\\n" : ""), $0
	}
')

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

# If the tag is deleted just before the request, Gitea creates it again. target_commitish makes sure
# that it is on the commit that was checked.
printf '{"tag_name":"%s","target_commitish":"%s","name":"%s","body":"%s"}' \
	"$tag" "$(git rev-parse HEAD)" "$tag" "$notes" >"$work/request"
status=$(gitea POST releases "$work/response" "$work/request") ||
	fail "The request to create the release $tag failed. Check in Gitea whether it exists before you try again."
case $status in
	201) echo "Created the release $tag." ;;
	409) already_released "$tag" ;;
	*) fail "The release $tag was not created. Gitea answered with status $status:
$(cat "$work/response")" ;;
esac
