#!/bin/sh
# Usage: compose.sh FILE PROJECT ARGUMENT...
#
# Runs `docker compose` on compose.yaml as PROJECT, with the service's settings from the env file
# FILE, if it exists. Needs IMAGE. Run it from the repository's root.
#
# A set OTEL_EXPORTER_OTLP_ENDPOINT, from FILE or the shell, becomes the address of compose.yaml's
# collector, which the container can reach.
#
# Only names that compose.yaml passes on are loaded from FILE. Any other, such as DOCKER_HOST,
# would change what Docker does, and `make up` could then differ from `make down`.

set -eu

file=$1
project=$2
shift 2

settings=$(sed -n 's/^ *- \([A-Z][A-Z0-9_]*\)$/\1/p' compose.yaml | tr '\n' ' ')

# Otherwise it could change the container's name, which docs/container-image.md states.
export COMPOSE_COMPATIBILITY=false

# The inner shell runs after FILE is loaded. Compose cannot do this itself: it would pass an unset
# variable on as empty, which the service rejects.
# shellcheck disable=SC2016 # The inner shell expands it.
replace_endpoint='
	if [ -n "${OTEL_EXPORTER_OTLP_ENDPOINT+set}" ]; then
		# The last dot keeps DNS search domains from being tried: see compose.yaml.
		export OTEL_EXPORTER_OTLP_ENDPOINT=http://collector.invalid.:4318
	fi
	exec "$@"'

# Compose reads /dev/null instead of .env, which it would interpret by its own rules.
exec sh scripts/with-env.sh --only "$settings" "$file" \
	sh -c "$replace_endpoint" sh \
	docker compose --env-file /dev/null --file compose.yaml --project-name "$project" "$@"
