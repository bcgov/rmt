//! The API description: the OpenAPI document that tells clients what the service accepts and
//! returns. It is generated from the handlers that are registered with [`router`].

use axum::{Router, body::Bytes, http::header, routing::get};
use utoipa::{
    PartialSchema, ToSchema,
    openapi::{
        Components, Content, Info, OpenApi, Paths, Ref, RefOr, Required, Response, ResponseBuilder,
        header::Header,
        path::{Operation, Parameter, ParameterBuilder, ParameterIn, PathItem},
        schema::{ObjectBuilder, Type},
    },
};
use utoipa_axum::router::OpenApiRouter;

use crate::{
    error::{PROBLEM_JSON, Problem},
    request_log::{CORRELATION_ID_MAX_LENGTH, CORRELATION_ID_PATTERN},
};

pub const PATH: &str = "/openapi.json";

/// An empty router to register endpoints in, so that the description has them.
pub fn router<S: Clone + Send + Sync + 'static>() -> OpenApiRouter<S> {
    // `OpenApiRouter::new` would name utoipa-axum, its authors and its licence.
    let info = Info::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    OpenApiRouter::with_openapi(OpenApi::new(info, Paths::new()))
}

/// The routes of the endpoints, and `GET /openapi.json` with their description.
pub fn into_router<S: Clone + Send + Sync + 'static>(endpoints: OpenApiRouter<S>) -> Router<S> {
    let (routes, mut description) = endpoints.split_for_parts();
    add_shared_parts(&mut description);
    let json = serde_json::to_vec(&description).expect("the API description should be JSON");
    let response = (
        [(header::CONTENT_TYPE, "application/json")],
        Bytes::from(json),
    );
    // Allowed for this one route only: an attribute on the function, or on a call, would also allow
    // every route added to it.
    #[expect(
        clippy::disallowed_methods,
        reason = "the description does not describe itself"
    )]
    let add_undescribed_route = Router::route;
    add_undescribed_route(routes, PATH, get(response))
}

/// Adds what every operation has in common, so that no handler declares it.
fn add_shared_parts(description: &mut OpenApi) {
    description
        .components
        .get_or_insert_with(Components::new)
        .schemas
        .insert(Problem::name().into_owned(), Problem::schema());
    for operation in description.paths.paths.values_mut().flat_map(operations) {
        let parameters = operation.parameters.get_or_insert_default();
        parameters.push(RefOr::T(correlation_id_parameter()));
        add_shared_errors(operation);
        // After the errors, so that they get the headers too.
        add_id_headers(operation);
    }
    // Last, so that `HEAD` gets all of the above.
    for item in description.paths.paths.values_mut() {
        if item.head.is_none() {
            item.head = item.get.as_ref().map(head_of);
        }
    }
}

/// Axum also answers `HEAD` with the handler of a `GET` endpoint, and leaves out the body.
fn head_of(get: &Operation) -> Operation {
    let mut head = get.clone();
    // Operation IDs must be unique, and no function name has a hyphen.
    head.operation_id = head.operation_id.map(|id| format!("{id}-head"));
    for response in head.responses.responses.values_mut() {
        if let RefOr::T(response) = response {
            response.content.clear();
        }
    }
    head
}

fn operations(item: &mut PathItem) -> impl Iterator<Item = &mut Operation> {
    [
        &mut item.get,
        &mut item.put,
        &mut item.post,
        &mut item.delete,
        &mut item.options,
        &mut item.head,
        &mut item.patch,
        &mut item.trace,
    ]
    .into_iter()
    .flatten()
}

/// The `X-Correlation-ID` request header.
fn correlation_id_parameter() -> Parameter {
    let value = ObjectBuilder::new()
        .schema_type(Type::String)
        .min_length(Some(1))
        .max_length(Some(CORRELATION_ID_MAX_LENGTH))
        .pattern(Some(CORRELATION_ID_PATTERN));
    ParameterBuilder::new()
        .name("X-Correlation-ID")
        .parameter_in(ParameterIn::Header)
        .required(Required::False)
        .description(Some(
            "The ID of the whole operation. An invalid or repeated value does not fail the \
             request: it is replaced by a generated one.",
        ))
        .schema(Some(value))
        .build()
}

/// The errors that the middleware can return for any endpoint. A handler that declares one of these
/// statuses itself keeps its declaration.
fn add_shared_errors(operation: &mut Operation) {
    let has_request_body = operation.request_body.is_some();
    let errors = [
        ("413", "The request body is too large", has_request_body),
        ("500", "An unexpected error", true),
        ("503", "The request took too long", true),
    ];
    for (status, description, applies) in errors {
        if applies {
            operation
                .responses
                .responses
                .entry(status.to_owned())
                .or_insert_with(|| RefOr::T(error_response(description)));
        }
    }
}

fn error_response(description: &str) -> Response {
    let schema = Ref::from_schema_name(Problem::name());
    ResponseBuilder::new()
        .description(description)
        .content(PROBLEM_JSON, Content::new(Some(schema)))
        .build()
}

fn add_id_headers(operation: &mut Operation) {
    let headers = [
        ("X-Request-ID", "The ID of this request"),
        ("X-Correlation-ID", "The ID of the whole operation"),
    ];
    for response in operation.responses.responses.values_mut() {
        let RefOr::T(response) = response else {
            panic!("declare each response inline: a referenced one would lack the ID headers");
        };
        for (name, description) in headers {
            let mut header = Header::new(ObjectBuilder::new().schema_type(Type::String));
            header.description = Some(description.to_owned());
            response.headers.insert(name.to_owned(), RefOr::T(header));
        }
    }
}
