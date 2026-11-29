use aws_lambda_events::apigw::ApiGatewayProxyRequest;
use fractic_server_error::ServerError;

use crate::{
    errors::InvalidRequestError,
    shared::auth_utils::{get_sub_of_authenticated_user, is_admin, is_authenticated},
};

#[derive(Debug, Clone)]
pub struct RequestMetadata {
    pub is_authenticated: bool,
    pub is_admin: bool,
    pub user_sub: Option<String>,
}

// API Gateway request utils.
// --------------------------------------------------

pub fn parse_request_data<T>(request: &ApiGatewayProxyRequest) -> Result<T, ServerError>
where
    T: serde::de::DeserializeOwned,
{
    let body = match &request.body {
        Some(b) => b,
        None => {
            return Err(InvalidRequestError::new("missing request body"));
        }
    };
    serde_json::from_str(body).map_err(|e| InvalidRequestError::with_debug("parsing error", &e))
}

/// Whether the body is a JSON array, judged by its first token so that
/// choosing between a list and a single item builds no parse error.
pub(crate) fn request_data_is_list(request: &ApiGatewayProxyRequest) -> bool {
    request
        .body
        .as_deref()
        .is_some_and(|body| body.trim_start().starts_with('['))
}

pub fn parse_request_metadata(
    request: &ApiGatewayProxyRequest,
) -> Result<RequestMetadata, ServerError> {
    let is_authenticated = is_authenticated(request);
    Ok(RequestMetadata {
        is_authenticated,
        is_admin: is_admin(request),
        user_sub: if is_authenticated {
            Some(get_sub_of_authenticated_user(request)?)
        } else {
            None
        },
    })
}

// Tests.
// --------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize, Debug, PartialEq)]
    struct TestData {
        key: String,
    }

    fn request_with_body(body: Option<&str>) -> ApiGatewayProxyRequest {
        let mut request = ApiGatewayProxyRequest::default();
        request.body = body.map(str::to_owned);
        request
    }

    #[test]
    fn test_parse_request() {
        let request = request_with_body(Some("{\"key\":\"value\"}"));
        let result = parse_request_data::<TestData>(&request);
        assert_eq!(
            result.unwrap(),
            TestData {
                key: "value".to_string()
            }
        );
    }

    #[test]
    fn test_parse_request_missing_body() {
        let request = request_with_body(None);
        let result = parse_request_data::<TestData>(&request);
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("missing request body"));
    }

    #[test]
    fn test_parse_request_invalid_json() {
        let request = request_with_body(Some("{invalid}"));
        let result = parse_request_data::<TestData>(&request);
        assert!(format!("{:?}", result.unwrap_err()).contains("InvalidRequestError"));
    }

    #[test]
    fn test_request_data_is_list() {
        assert!(request_data_is_list(&request_with_body(Some(
            " \n[{\"key\":\"value\"}]"
        ))));
        assert!(!request_data_is_list(&request_with_body(Some(
            "{\"key\":\"value\"}"
        ))));
        assert!(!request_data_is_list(&request_with_body(None)));
    }

    #[test]
    fn test_parse_request_valid_json_wrong_type() {
        let request = request_with_body(Some("{\"different_key\":\"value\"}"));
        let result = parse_request_data::<TestData>(&request);
        assert!(format!("{:?}", result.unwrap_err()).contains("InvalidRequestError"));
    }
}
