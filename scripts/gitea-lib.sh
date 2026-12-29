# Functions for the scripts that call Gitea's API. Source this file after changelog-lib.sh: it does
# nothing on its own. `gitea` needs these variables, which Gitea sets in a job, except for the token:
#
#   GITHUB_API_URL      such as https://gitea.example.com/api/v1
#   GITHUB_REPOSITORY   such as owner/name
#   GITHUB_TOKEN
# shellcheck shell=sh

# Usage: gitea METHOD PATH RESPONSE [BODY]
#
# Calls PATH of the repository, with the JSON in the file BODY if there is one. Writes the response to
# the file RESPONSE, and prints its status.
gitea() {
	: "${GITHUB_API_URL:?}" "${GITHUB_REPOSITORY:?}" "${GITHUB_TOKEN:?}"
	# The token goes through stdin, because any user of the machine can see a command's arguments.
	# --disable, which must come first, ignores the user's own settings for curl.
	printf 'header = "Authorization: token %s"\n' "$GITHUB_TOKEN" |
		curl --disable --config - --silent --show-error --max-time 60 \
			--request "$1" --output "$3" --write-out '%{http_code}' \
			${4:+--header "Content-Type: application/json" --data-binary "@$4"} \
			"$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/$2"
}

fail_already_released() {
	fail "$1 already has a release, which was not changed. A published version is never reused: release the fix as a new version."
}
