# Keep compatible with GNU Make 3.81, the version included with macOS.

# Keep in step with .github/workflows/ci.yaml and README.md.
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

.PHONY: run test openapi changelog lint deny check docker-build up down infra-up infra-down test-integration

# Values in .env override the shell's. Only this target and `up` read the file.
run:
	sh scripts/with-env.sh .env cargo run --locked

test:
	cargo test --locked

# The generator is an ignored test, so that the service needs no option for it. `make test` fails
# while openapi.json is out of date. Cargo succeeds when a name matches no test, so this target
# also checks that the generator ran.
OPENAPI_TEST := tests::write_openapi_json
openapi:
	cargo test --locked --bins -- --ignored --exact $(OPENAPI_TEST)
	@cargo test --locked --quiet --bins -- --ignored --exact $(OPENAPI_TEST) --list | \
		grep -qx '$(OPENAPI_TEST): test' || { \
		echo "No ignored test is named $(OPENAPI_TEST), so openapi.json was not written." >&2; \
		exit 1; \
	}

# Adds a section for the version in Cargo.toml, for a person to edit.
changelog:
	sh scripts/draft-changelog.sh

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

# --wait fails if the service exits at once.
up: docker-build
	IMAGE="$$(cat $(IMAGE_ID_FILE))" sh scripts/compose.sh .env $(IMAGE) up --detach --wait service

# For commands that do not start the service. Compose checks the whole file even then, so it needs
# an image and a valid port, but uses neither. It does not read .env, so that an invalid line there
# cannot stop them.
COMPOSE_WITHOUT_SETTINGS = IMAGE=unused HTTP_PORT=8080 sh scripts/compose.sh /dev/null $(IMAGE)

down:
	$(COMPOSE_WITHOUT_SETTINGS) down service

# The first start downloads the image. --wait waits until it is healthy.
infra-up:
	$(COMPOSE_WITHOUT_SETTINGS) up --detach --wait collector

infra-down:
	$(COMPOSE_WITHOUT_SETTINGS) down collector

# Uses the ID, because another build on the same Docker could move the tag.
test-integration: docker-build
	IMAGE="$$(cat $(IMAGE_ID_FILE))" cargo test --locked --test container -- --ignored
