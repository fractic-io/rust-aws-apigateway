//! The crate's public interface. Every name a client imports is listed here
//! and reached at the crate root; the handler macros
//! (`aws_lambda_handle_raw!`, `aws_lambda_handle_with_function!`,
//! `aws_lambda_handle_with_router!`) are exported there by `#[macro_export]`.

// Requests and responses.
pub use crate::shared::request_processing::{
    parse_request_data, parse_request_metadata, RequestMetadata,
};
pub use crate::shared::response_building::{build_result, build_simple};

// The router's configuration.
pub use crate::handle_with_router::routing_config::{
    Access, CrudAccess, CrudSpec, FunctionSpec, OwnedAccess, OwnedCrudAccess, RoutingConfig,
    Validation, ValidatorSpec,
};

// The specs and validators the router comes with.
pub use crate::handle_with_router::std::crud_specs::{
    Crud, CrudOperation, ItemRef, ItemRefs, OwnedCrud,
};
pub use crate::handle_with_router::std::function_specs::{Function, NullaryFunction, OwnedFunction};
pub use crate::handle_with_router::std::validators::AdminOnly;

// Errors.
pub use crate::errors::{
    EncodingError, InvalidCrudRequestParameters, InvalidRequestError, InvalidRouteError,
    MethodNotAllowedError, UnauthorizedError,
};
pub use crate::handle_with_router::routing_config::RequireAnyWasFalse;

// Called by the expansion of the handler macros.
#[doc(hidden)]
pub use crate::shared::error_sink::{__in_request, install_lambda_error_sink};
