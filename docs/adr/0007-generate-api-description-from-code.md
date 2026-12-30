# Generate the API description from the code

The service describes its HTTP API in OpenAPI 3.1 at `GET /openapi.json`. The [API description](../../GLOSSARY.md) is generated from the code with utoipa and utoipa-axum: endpoints are registered together with their descriptions, the bodies that the service writes are types that produce both the JSON and its schema, and what every endpoint shares, such as the error format and the ID headers, is added in one place.

A description that is written apart from the code drifts from it: in `dataOps`, nothing checks the OpenAPI file against the controllers, and the two differ. Here, `make lint` rejects the usual ways of adding a route without its description, and tests fail when a response has a status or content type that is not described.

## Considered Options

- **A hand-written file**: could be shared with GMT and PMT, and designed before the code, but nothing keeps it true. Checking it would need tests for every endpoint, status and body.
- **aide**: also generates the description from Axum routes, and infers more from the handlers' types. utoipa keeps each operation in an explicit declaration next to its handler, which shows a reviewer what clients will see.
- **A JSON Schema validator in the tests**, to check each body against its schema: `jsonschema` adds 113 crates and fails the licence check. Types that produce both the JSON and the schema cover most of what it would find.

## Consequences

- Each handler declares its statuses and content types. A status that no test triggers, or a body that differs from its declared type, is not caught.
- The names of handlers are the operation IDs, so renaming one changes generated clients.
- GMT and PMT describe their APIs on their own. The contract in the documentation, not a shared file, is what they have in common.
