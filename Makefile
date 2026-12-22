# Keep compatible with GNU Make 3.81, the version included with macOS.

# Keep in step with .gitea/workflows/ci.yaml and README.md.
CARGO_DENY_VERSION := 0.22.3

.PHONY: run test lint deny check

# Values in .env override the shell's. Only this target reads the file.
run:
	set -a; if [ -f .env ]; then . ./.env; fi; set +a; cargo run --locked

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
