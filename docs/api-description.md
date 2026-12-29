# API description

`GET /openapi.json` returns the [API description](../GLOSSARY.md) in [OpenAPI 3.1](https://spec.openapis.org/oas/v3.1.0.html), with content type `application/json`. It is generated from the code: see [ADR 0007](adr/0007-generate-api-description-from-code.md).

**Anyone who can reach the service can read it.** It is always on and has no setting, so block the path at a proxy if your API is not public. There is no documentation page, such as Swagger UI: [open the file in a viewer](#open-it-in-a-viewer) on your machine.

A request for it is like any other: it has an `INFO` [request line](logging.md#request-lines), a [span](telemetry.md#traces) and a [measurement](telemetry.md#metrics).

| Part | Contract |
|---|---|
| Endpoints | Every endpoint of the service: `/`, and the [health checks](service-lifecycle.md#health-checks) under the tag `Health checks`. The description does not describe itself, unknown paths or wrong methods. |
| `HEAD` | Every `GET` endpoint is also described for `HEAD`, which gets the same status and headers without a body, so its responses describe no content. No handler declares it. |
| Title and version | The Cargo package's name and version |
| Contact, licence and servers | Absent, because they depend on the service and where it runs |
| Operation ID | The name of the handler's function, followed by `-head` for `HEAD`. **Renaming a handler changes generated clients.** |
| Response headers | Every described response has `X-Request-ID` and `X-Correlation-ID` |
| Request header | Every operation has the optional `X-Correlation-ID`, limited to the [values that are accepted](logging.md#request-and-correlation-ids). An invalid one is replaced and does not fail the request. |
| Shared errors | Every operation has 500 and 503, and one with a request body also has 413. A handler that declares one of these itself keeps its declaration. Another operation also answers 413 to a request that declares a body over the [limit](http.md#request-body-limit), which the description leaves out. |
| Error format | One schema, `Problem`, for the [error response](http.md#error-responses), with content type `application/problem+json` |

## The committed file

[`openapi.json`](../openapi.json), at the root of the repository, has the same content as `GET /openapi.json`. A pull request therefore shows every change to the description, and a client can be generated without running the service.

`make openapi` rewrites it. `make test`, and so `make check`, fails while it is missing or out of date, and never changes it. Run the command and commit the result after any change to the description, such as to:

- an endpoint, or a type or `///` comment that the description takes from the code;
- the package's name or version in `Cargo.toml`. Run `cargo check` first, so that `Cargo.lock` has the new value: the `make` commands do not change it.

It is formatted over several lines, with the keys of each object in alphabetical order. Do not edit it by hand.

## Open it in a viewer

[Swagger UI](https://github.com/swagger-api/swagger-ui) can show the file from a container on your machine. From the root of the repository:

```sh
docker run --rm -p 127.0.0.1:8081:8080 -v "$PWD/openapi.json:/openapi.json:ro" \
  -e SWAGGER_JSON=/openapi.json swaggerapi/swagger-ui:v5.36.0
```

Open <http://127.0.0.1:8081>, and stop the viewer with Ctrl-C. It is for reading: the description names no server, so **Try it out** does not reach the service.

## Describe a new endpoint

1. Describe the handler with `#[utoipa::path]`:

   ```rust
   /// The stock of a product.
   ///
   /// How many units can be ordered now.
   // A note for developers, which clients do not see.
   #[utoipa::path(
       get,
       path = "/stock/{id}",
       params(("id" = u32, Path, description = "The product's number")),
       responses(
           (status = 200, description = "The units in stock", body = String, content_type = "text/plain; charset=utf-8"),
           (status = 400, description = "The number is not valid", body = String, content_type = "text/plain; charset=utf-8"),
           (status = 404, description = "There is no such product", body = Problem, content_type = PROBLEM_JSON),
       ),
   )]
   async fn stock(Path(id): Path<u32>) -> Result<String, Error> {
       // ...
   }
   ```

2. Register it in `endpoints()` in `src/main.rs`, with `.routes(utoipa_axum::routes!(stock))`.
3. Test each of its responses with `send_described`, the helper in the tests of `src/main.rs`. It takes the request to send, and the path as `#[utoipa::path]` has it:

   ```rust
   let request = request("GET", "/stock/42");
   send_described(router(), "/stock/{id}", request).await;
   ```

4. Run `make openapi`, and commit [`openapi.json`](#the-committed-file) with your change.

- **Clients read the `///` comments** of handlers, types and fields. The first paragraph of a handler's comment is its summary, and the rest its description. Put notes for developers in `//` comments.
- **Declare every response of the handler**, with the content type exactly as it is sent. Declare each one inline, not by reference, or the service panics at startup. Leave out the [shared errors and headers](#api-description), which are added. A handler that [calls an upstream](http-client.md#when-a-call-fails) declares its 502 and 504, and one with an extractor declares the plain-text rejections, such as the 400 above.
- **Declare a `request_body`** if the handler reads one. Otherwise the description has neither the body nor the 413.
- **Use types for bodies** that derive `ToSchema`, and `Serialize` for those that the service sends. Mark an `Option` field that is left out when empty with `#[schema(nullable = false)]`.
- `endpoints()` starts from `api_description::router()`. Starting from `OpenApiRouter::new()` instead would put utoipa-axum's own title and licence in the description.

## What the checks cannot catch

`make lint` rejects an endpoint added with a `route`, `route_service` or `nest_service` method, which would leave it out of the description: the list is in `clippy.toml`. `send_described` fails if a response has a status or content type that is not described. Neither catches:

- A status or content type that no test triggers.
- A body that differs from its declared type, or a missing or wrong header.
- A request body, parameter or header of the handler that is not declared.
- A method added to a registered route, such as with `routes!(stock).map(|route| route.post(order))`.
- A path that a fallback or a middleware answers.
- Code that turns the lint off.
