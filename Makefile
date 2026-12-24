# Keep compatible with GNU Make 3.81, the version included with macOS.

# Keep in step with .gitea/workflows/ci.yaml and README.md.
CARGO_DENY_VERSION := 0.22.3

# The image is named after the package, so renaming the template renames it too. Docker allows
# only lower case.
IMAGE := $(shell sed -n 's/^name = "\(.*\)"$$/\1/p' Cargo.toml | head -n 1 | tr '[:upper:]' '[:lower:]')
IMAGE_ID_FILE := target/docker-image-id

.PHONY: run test lint deny check docker-build test-integration

# Values in .env override the shell's. Only this target reads the file.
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
docker-build:
	@mkdir -p $(dir $(IMAGE_ID_FILE))
	docker build --pull --tag $(IMAGE) --iidfile $(IMAGE_ID_FILE) .

# Uses the ID, because another build on the same Docker could move the tag.
test-integration: docker-build
	IMAGE="$$(cat $(IMAGE_ID_FILE))" cargo test --locked --test container -- --ignored
