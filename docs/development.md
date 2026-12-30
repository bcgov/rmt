# Development

The [README](../README.md) lists the prerequisites and the commands.

## Supported platforms

| Platform | Environment |
|---|---|
| Linux | Native |
| macOS | Native, Intel and Apple Silicon |
| Windows | WSL 2 |

Native Windows shells are not supported. On Windows, clone the repository inside the WSL filesystem rather than under `/mnt/c`, where file access is slower.

To keep behaviour the same on every platform:

- Keep the `Makefile` compatible with GNU Make 3.81, the version included with macOS.
- Avoid options specific to GNU or BSD command-line tools in scripts.
- Enforce LF line endings through `.gitattributes`.
- Use container images that support both `amd64` and `arm64`.

## Checks

Run `make check` before opening a pull request, and `make test-integration` too if Docker is available. Its dependency rules are in `deny.toml`. It needs network access to update the vulnerability database. Continuous integration runs it and `make test-integration`, and builds the `arm64` image, on every pull request to `main`, again on `main` after each merge, and for a [version tag](releases.md#release-a-version). It skips a pull request or a merge that changes only Markdown files (`*.md`) other than `CHANGELOG.md`, which a test reads. The others are read by neither the build nor any test. The workflow names those at the root one by one, so a change to a new one there is not skipped until it is added. `make deny` does not run for a skipped change either, so a new advisory is first seen on the next change to another file.

## Local workflow

For daily development, run dependencies in Docker Compose and the service with `make run`. This keeps incremental builds fast and debugging simple. Use `make up` to verify the container itself.

- Docker is not required to run the service or `make check`, until a service uses a containerized dependency.
- Each capability adds its own Docker Compose service with a health check, so it can be removed independently.
