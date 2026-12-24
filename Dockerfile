# Keep in step with rust-toolchain.toml. The build fails if they differ.
# Always runs on the builder's own architecture, and cross-compiles if the target differs.
FROM --platform=$BUILDPLATFORM rust:1.100.1-slim-trixie AS build
WORKDIR /src
# Without this, rustup would download the toolchain that rust-toolchain.toml names.
ENV RUSTUP_TOOLCHAIN=$RUST_VERSION
# These names also exist where the compiler is native.
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
# Keep the architectures in step with Makefile.
ARG BUILDARCH TARGETARCH
RUN set -e; \
    case "$TARGETARCH" in \
        amd64) target=x86_64-unknown-linux-gnu; packages="gcc-x86-64-linux-gnu libc6-dev-amd64-cross" ;; \
        arm64) target=aarch64-unknown-linux-gnu; packages="gcc-aarch64-linux-gnu libc6-dev-arm64-cross" ;; \
        *) echo "Unsupported architecture: $TARGETARCH. Use amd64 or arm64." >&2; exit 1 ;; \
    esac; \
    echo "$target" > /rust-target; \
    if [ "$TARGETARCH" != "$BUILDARCH" ]; then \
        apt-get update; \
        apt-get install -y --no-install-recommends $packages; \
        rustup target add "$target"; \
    fi
COPY . .
RUN pinned=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml); \
    if [ "$pinned" != "$RUST_VERSION" ]; then \
        echo "Rust versions differ: Dockerfile has $RUST_VERSION, rust-toolchain.toml has $pinned" >&2; \
        exit 1; \
    fi
# The cache can hold a build of other sources that is newer than these files, such as one from
# another branch. Cargo compares times, so without `touch` it could reuse that program.
# `cargo install --locked` updates a lock file that does not match Cargo.toml, so `cargo metadata`,
# which fails instead, runs first.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    find src -type f -exec touch {} + \
    && cargo metadata --locked --format-version 1 >/dev/null \
    && cargo install --locked --path . --target "$(cat /rust-target)" --root /out --no-track \
    && mv /out/bin/* /service

# Only copies files, so building for another architecture needs no emulation.
# The same Debian release as the build stage, so that glibc matches.
FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /service /service
# The default, 127.0.0.1, cannot be reached from outside the container.
ENV HTTP_HOST=0.0.0.0
# A number, so that Kubernetes can enforce runAsNonRoot.
USER 65532:65532
ENTRYPOINT ["/service"]
