# fractic-aws-apigateway

Lambda handlers for an API behind API Gateway: the macros that define a
Lambda's `main` (`aws_lambda_handle_raw!`, `aws_lambda_handle_with_function!`,
`aws_lambda_handle_with_router!` with a `RoutingConfig` of `function_routes`
/ `crud_routes`), the route specs (`Function`, `NullaryFunction`,
`OwnedFunction`, `Crud`, `OwnedCrud`, `Access`, `Validation`, `AdminOnly`),
request parsing and access checks, JSON response building and the standard
API errors.

- `src/hdr/mod.rs` is the public interface: it lists every name a client can
  import, and `lib.rs` re-exports it at the crate root. Code can move behind
  it freely; a name added, renamed or removed there changes the interface.
- `README.md` is also the crate's rustdoc front page, and its examples run
  as doctests.
- `serde_json` is remapped to `serde_json_path_to_error` crate-wide, in
  `lib.rs`.
- Verify macro changes by building a consumer. The macros expand in the
  consuming crate: they reach this crate through `$crate`, so what they call
  is listed in `src/hdr/mod.rs` (`#[doc(hidden)]` when it is not for clients),
  and every other path they name (`lambda_runtime`, `aws_lambda_events`,
  `tokio`, `tracing`, `tracing_subscriber`) must be a dependency of the
  consumer.
- `aws_lambda_handle_raw!` installs the error sink (`error_sink.rs`) and
  runs each invocation under its request id: every constructed
  `ServerError` and every panic is one JSON `ErrorRecord` line on stdout,
  with the invocation's id as `request`. Nothing else prints errors; alarms and
  log readers filter these records.
- CORS headers are hard-coded for `https://fractic.io` in
  `response_building.rs`; the response shape is what client apps parse, so
  changing it breaks them.
