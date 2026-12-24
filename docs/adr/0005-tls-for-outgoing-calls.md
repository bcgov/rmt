# Support TLS for outgoing calls

The HTTP client calls an [upstream](../../GLOSSARY.md) over `http://` or `https://`, with `reqwest` and `rustls`, although [ADR 0004](0004-push-telemetry-over-otlp.md) keeps TLS out of telemetry. A collector is ours and can run next to the service, where it adds TLS itself. An upstream often belongs to somebody else and is reachable only over `https://`, and nothing next to the service can be assumed to add it.

ADR 0004 also avoided TLS because it brings in a crate that compiles C, which could complicate the `arm64` cross-build. We tried it: `aws-lc-rs`, the default cryptography library of `reqwest`, cross-compiles with what the image build already installs. The client therefore uses the default.

## Considered Options

- **`http://` only, with a proxy that adds TLS**: no C code and fewer crates, but every service that calls an external API would need another process.
- **`ring` instead of `aws-lc-rs`**: also compiles C, and would have to be selected in code. It was the fallback if the cross-build had failed.
- **The system's OpenSSL**: needs its library for the target architecture in the build, and in an image that has no package manager.

## Consequences

- Certificates are always verified, against those that the system trusts. The client offers no way to turn this off, and does not support private certificate authorities.
- Building the service needs a C compiler and not only a linker.
- `deny.toml` allows two more licences: ISC, and CDLA-Permissive-2.0 for a list of root certificates.
- Telemetry stays `http://` only. The other reasons in ADR 0004 still hold.
- No automated test makes a successful `https://` call or checks that certificates are verified: only a TLS handshake that stalls is tested. Add these tests before a service relies on `https://`.
