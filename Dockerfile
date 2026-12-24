# Keep in step with rust-toolchain.toml. The build fails if they differ.
FROM rust:1.100.1-slim-trixie AS build
WORKDIR /src
# Without this, rustup would download the toolchain that rust-toolchain.toml names.
ENV RUSTUP_TOOLCHAIN=$RUST_VERSION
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
    && cargo install --locked --path . --root /out --no-track \
    && mv /out/bin/* /service

# The same Debian release as the build stage, so that glibc matches.
FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /service /service
# The default, 127.0.0.1, cannot be reached from outside the container.
ENV HTTP_HOST=0.0.0.0
# A number, so that Kubernetes can enforce runAsNonRoot.
USER 65532:65532
ENTRYPOINT ["/service"]
