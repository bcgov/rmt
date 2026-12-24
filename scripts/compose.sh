#!/bin/sh
# Usage: compose.sh FILE PROJECT ARGUMENT...
#
# Runs `docker compose` on compose.yaml as PROJECT, with the service's settings from the env file
# FILE, if it exists. Needs IMAGE. Run it from the repository's root.
#
# Only names that compose.yaml passes on are loaded from FILE. Any other, such as DOCKER_HOST,
# would change what Docker does, and `make up` could then differ from `make down`.

set -eu

file=$1
project=$2
shift 2

settings=$(sed -n 's/^ *- \([A-Z][A-Z0-9_]*\)$/\1/p' compose.yaml | tr '\n' ' ')

# Otherwise it could change the container's name, which README.md states.
export COMPOSE_COMPATIBILITY=false

# Compose reads /dev/null instead of .env, which it would interpret by its own rules.
exec sh scripts/with-env.sh --only "$settings" "$file" \
	docker compose --env-file /dev/null --file compose.yaml --project-name "$project" "$@"
