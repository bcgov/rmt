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

# As the inside of a JSON string, without the empty lines at the end. JSON does not allow control
# characters, so any that Markdown has no use for are left out. In the replacements, awk reads `\\\\&`
# as a backslash and what was found.
notes=$(newest_section | sed 's/^[0-9]*://')
notes=$(printf '%s\n' "$notes" | tr -d '\001-\010\013\014\016-\037' | awk '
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
	409) fail_already_released "$tag" ;;
	*) fail "The release $tag was not created. Gitea answered with status $status:
$(cat "$work/response")" ;;
esac
