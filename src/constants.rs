pub(crate) const INTERNAL_SERVER_ERROR_MSG: &str =
    "Unfortunately, an unexpected server error occurred. Please try updating to the latest version.\n\nIf the error persists, please contact the developer. We are sorry for the inconvenience. :(";
pub(crate) const UNAUTHORIZED_ERROR_MSG: &str =
    "Unfortunately, the request was not properly authenticated. Please ensure you are logged in with a valid account, have access to the requested resource, and are using the latest version of the application.\n\nIf the error persists, please contact the developer. We are sorry for the inconvenience. :(";
pub(crate) const METHOD_NOT_ALLOWED_MSG: &str = "Method not allowed.";
/// The methods the API answers: CORS allows them, and a CRUD route answers
/// each of them.
pub(crate) const API_METHODS: &str = "GET, POST, PUT, DELETE";
