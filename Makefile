# Keep compatible with GNU Make 3.81, the version included with macOS.

# Keep in step with .gitea/workflows/ci.yaml and README.md.
CARGO_DENY_VERSION := 0.22.3

# The image is named after the package, so renaming the template renames it too. Docker allows
# only lower case.
IMAGE := $(shell sed -n 's/^name = "\(.*\)"$$/\1/p' Cargo.toml | head -n 1 | tr '[:upper:]' '[:lower:]')
# Builds for this machine if empty. Otherwise linux/amd64 or linux/arm64, from the command line only:
# the environment could hold a PLATFORM meant for another tool.
PLATFORM :=
# Docker would use it when PLATFORM is empty, for the build and for the integration tests.
unexport DOCKER_DEFAULT_PLATFORM
# An image for a named platform gets its own tag and ID file, such as rmt:arm64, so that it never
# replaces the one for this machine.
IMAGE_TAG := $(IMAGE)$(if $(PLATFORM),:$(notdir $(PLATFORM)))
IMAGE_ID_FILE := target/docker-image-id$(if $(PLATFORM),-$(notdir $(PLATFORM)))

# Naming the file and the project keeps `up` and `down` on the same ones, whatever .env sets.
# Compose itself reads /dev/null instead of .env. Keep in step with tests/container.rs.
COMPOSE := docker compose --env-file /dev/null --file compose.yaml --project-name $(IMAGE)

.PHONY: run test lint deny check docker-build up down test-integration

# Values in .env override the shell's. Only this target and `up` read the file.
run:
	sh scripts/with-env.sh .env cargo run --locked

test:
	cargo test --locked

lint:
	cargo fmt --all -- --check
	cargo clippy --locked --all-targets -- -D warnings

deny:
	@command -v cargo-deny >/dev/null 2>&1 || { \
		echo "cargo-deny is not installed. Install it with:" >&2; \
		echo "  cargo install --locked cargo-deny@$(CARGO_DENY_VERSION)" >&2; \
		exit 1; \
	}
	cargo deny --locked check

check: lint test deny

# --pull gets the current base images, with their security fixes.
# Keep the platforms in step with Dockerfile.
docker-build:
	@case "$(PLATFORM)" in \
		""|linux/amd64|linux/arm64) ;; \
		*) echo "Unsupported PLATFORM: $(PLATFORM). Use linux/amd64 or linux/arm64." >&2; exit 1 ;; \
	esac
	@mkdir -p $(dir $(IMAGE_ID_FILE))
	docker build --pull $(if $(PLATFORM),--platform $(PLATFORM) )--tag $(IMAGE_TAG) --iidfile $(IMAGE_ID_FILE) .

# These are set after .env is loaded, so that the file cannot replace the image, or choose another
# Docker than `docker-build` and `down` use. Docker treats an empty value as absent.
# --wait fails if the service exits at once.
up: docker-build
	sh scripts/with-env.sh .env env IMAGE="$$(cat $(IMAGE_ID_FILE))" \
		DOCKER_HOST="$$DOCKER_HOST" DOCKER_CONTEXT="$$DOCKER_CONTEXT" \
		$(COMPOSE) up --detach --wait

# Compose checks the whole file even here, so it needs an image and a valid port, but uses neither.
down:
	IMAGE=unused HTTP_PORT=8080 $(COMPOSE) down

# Uses the ID, because another build on the same Docker could move the tag.
test-integration: docker-build
	IMAGE="$$(cat $(IMAGE_ID_FILE))" cargo test --locked --test container -- --ignored
