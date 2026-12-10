# fractic-aws-apigateway

AWS Lambda handlers for an API behind API Gateway. A macro turns a function
or a table of routes into the Lambda's `main`; the crate parses the proxy
request, reads the caller from the Cognito authoriser's claims, checks access
and builds the JSON response.

## Use

```rust,no_run
use std::collections::HashMap;

use fractic_aws_apigateway::{
    aws_lambda_handle_with_router, Access, AdminOnly, Function, NullaryFunction, RoutingConfig,
    Validation,
};
use fractic_server_error::ServerError;
use serde::Deserialize;

#[derive(Deserialize)]
struct ListNotesInput {
    include_archived: bool,
}

async fn list_notes(input: ListNotesInput) -> Result<Vec<String>, ServerError> {
    Ok(vec![])
}

async fn count_notes() -> Result<usize, ServerError> {
    Ok(0)
}

aws_lambda_handle_with_router!(RoutingConfig {
    function_routes: HashMap::from([
        (
            "list-notes",
            Function::new(
                Access::AnyUser,
                Validation::Require(AdminOnly::if_true(|input: &ListNotesInput| {
                    input.include_archived
                })),
                list_notes,
            ),
        ),
        (
            "count-notes",
            NullaryFunction::new(Access::Guest, Validation::None, count_notes),
        ),
    ]),
    crud_routes: HashMap::new(),
});
```

Each macro defines `main`, so a Lambda is a binary that invokes one of them
once:

| Macro | Takes |
| --- | --- |
| `aws_lambda_handle_with_router!(config)` | a `RoutingConfig`, built on the first invocation |
| `aws_lambda_handle_with_function!(validator, func, Input)` | one function for the whole Lambda: the body is parsed into `Input`, `validator(&input, metadata)` is called with the caller's `RequestMetadata`, then `func(input)` |
| `aws_lambda_handle_with_function!(validator, func)` | the same for a function without input: `validator(metadata)`, then `func()` |
| `aws_lambda_handle_with_function!(RAW func)` | `func(headers, body)` with the request's `HeaderMap` and `Option<String>` body, for a caller that is not the API's own client, such as a webhook; its result becomes the response body as it is |
| `aws_lambda_handle_raw!(handler)` | a `lambda_runtime` handler for any event type; nothing is parsed or checked |

The expansions name `lambda_runtime`, `aws_lambda_events`, `tokio`,
`tracing` and `tracing_subscriber`, so the Lambda's crate depends on those
itself (`tokio` with `macros`, `tracing-subscriber` with `fmt`).

### Routes

The router looks a request up by its `proxy` path parameter, so the API
Gateway resource is `/{proxy+}` and the keys of `function_routes` and
`crud_routes` are the paths below it. A function route answers `POST` only.

A route's spec checks access before it parses the body, and runs its
`Validation` after:

- `Access` is `Guest`, `AnyUser`, `Admin` or `None`. A caller is
  authenticated when the authoriser's claims hold `cognito:username`, and an
  admin when `cognito:groups` lists the group `admin`.
- `OwnedFunction` and `OwnedCrud` take a closure that returns the owner of
  what is requested, and `OwnedAccess::Owner` and `OwnerOrAdmin` compare it
  with the caller's `sub` claim.
- `Validation::Require`, `RequireAll` and `RequireAny` hold `ValidatorSpec`s,
  which see the request, the parsed input and the caller. `AdminOnly::if_true`
  is the one provided: it lets only admins through when the predicate holds.

### CRUD routes

`Crud::new(access, validation, handler)` serves one `fractic-aws-dynamo`
object type `T` on one path. The handler takes a `CrudOperation<T>`, which
the spec builds from the method and the query parameters:

| Request | Operation |
| --- | --- |
| `GET ?all` | `List` |
| `GET` with `id`, `key`, or neither | `Read` |
| `GET` with `ids` or `keys` | `ReadMultiple` |
| `POST` | `Create`, or `CreateMultiple` when the body is an array |
| `POST ?replace_all` | `ReplaceAll` |
| `PUT` | `Update` |
| `DELETE` | `Delete`, `DeleteMultiple` or `DeleteAll`, chosen as for `GET` |

`parent_id` and `after` are further query parameters and `non_recursive` is
a flag on a `DELETE`; the operation carries them to the handler. A method not
in the table is answered with a 405. `CrudAccess` gives each operation its
own `Access`; `CrudAccess::default()` denies them all, allows the batch forms
and refuses `non_recursive`. The `crud_scaffolding!` macro of
`fractic-crate-scaffolding` generates handlers of this shape.

### Responses

`build_result` turns a `Result<T, ServerError>` into the response. The route
specs and `aws_lambda_handle_with_function!` answer with it, and a raw handler
can call it:

- `Ok(data)` is a 200 with the body `{"ok": true, "data": "…"}`, where `data`
  is the value as JSON, gzipped and base64-encoded.
- An error with a message for the caller (`define_user_error!`,
  `define_temporary_error!`, and `define_client_error!` with its fixed
  message) is also a 200, with the body `{"ok": false, "error": "…"}`, because
  AWS Amplify treats every 4xx and 5xx as a failed call.
- An internal or critical error is a 500 and a sensitive one a 401, both with
  a fixed plain-text body.

`build_simple` answers 200 with a plain-text or binary body.

Every response carries CORS headers that allow the origin
`https://fractic.io` only. They are fixed in
`src/shared/response_building.rs`, so a browser application served from
another origin cannot read the responses; other clients are not affected.

### Error records

The macros install `fractic-server-error`'s sink. Every `ServerError` built
while handling an invocation, and every panic, is printed to stdout as one
JSON line that carries the invocation's request id. The record's environment
comes from the variable `ENVIRONMENT` and its version from `API_VERSION`
(as `v<API_VERSION>`), or else from the version of the Lambda's crate.

## Status

Beta. The interface is the crate root: every public name is imported as
`fractic_aws_apigateway::<Name>`. It can still change between versions.
