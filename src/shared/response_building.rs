use std::io::Write as _;

use aws_lambda_events::{
    apigw::ApiGatewayProxyResponse,
    encodings::Body,
    http::{
        header::{
            ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS,
            ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, ALLOW, CONTENT_TYPE,
        },
        HeaderMap, HeaderValue, Method,
    },
};
use base64::Engine as _;
use flate2::{write::GzEncoder, Compression};
use fractic_server_error::ServerError;
use lambda_runtime::Error;
use serde::Serialize;

use crate::{
    constants::{
        API_METHODS, INTERNAL_SERVER_ERROR_MSG, METHOD_NOT_ALLOWED_MSG, UNAUTHORIZED_ERROR_MSG,
    },
    errors::{EncodingError, MethodNotAllowedError},
};

// API Gateway response utils.
// --------------------------------------------------

/// Wrapper for all API responses.
#[derive(Debug, Serialize)]
struct ResponseWrapper {
    ok: bool,

    /// If OK, response data, encoded as JSON -> gzip -> base64.
    ///
    /// TODO:
    ///     Currently, all responses are encoded in standard gzip+base64, but
    ///     this library should eventually support various encoding options,
    ///     specifyable by query parameter, and perhaps even versioning of some
    ///     sort.
    ///
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<String>,

    /// If not OK, error message safe to show to user.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn build_response(
    status_code: i64,
    content_type: ContentType,
    body: Body,
    is_base64_encoded: bool,
) -> ApiGatewayProxyResponse {
    let mut response = ApiGatewayProxyResponse::default();
    response.status_code = status_code;
    response.headers = build_headers(content_type);
    response.body = Some(body);
    response.is_base64_encoded = is_base64_encoded;
    response
}

pub fn build_simple(data: impl Into<Body>) -> ApiGatewayProxyResponse {
    let body: Body = data.into();
    let is_b64 = matches!(body, Body::Binary(_));
    build_response(200, ContentType::Text, body, is_b64)
}

pub fn build_result<T>(result: Result<T, ServerError>) -> Result<ApiGatewayProxyResponse, Error>
where
    T: serde::Serialize,
{
    match result {
        Ok(data) => build_ok(data),
        Err(error) => build_err(error),
    }
}

pub(crate) fn build_ok<T>(data: T) -> Result<ApiGatewayProxyResponse, Error>
where
    T: serde::Serialize,
{
    let payload = gzip_base64(&serde_json::to_vec(&data)?).map_err(|e| e.to_string())?;
    let wrapper = ResponseWrapper {
        ok: true,
        data: Some(payload),
        error: None,
    };
    let resp = build_response(
        200,
        ContentType::Json,
        serde_json::to_string(&wrapper)?.into(),
        false,
    );
    Ok(resp)
}

/// The response for an error that ends a request. An error the client
/// handles is wrapped in a 200 with `ok: false`, because Amplify treats any
/// 4xx or 5xx as a server failure; the rest get their status and a fixed
/// message that leaks nothing.
pub(crate) fn build_err(error: ServerError) -> Result<ApiGatewayProxyResponse, Error> {
    use fractic_server_error::ServerErrorBehaviour as Behaviour;

    match error.behaviour() {
        Behaviour::ForwardToClient
        | Behaviour::LogWarningForwardToClient
        | Behaviour::LogErrorForwardToClient => forwarded_error(error.message()),
        Behaviour::LogWarningSendFixedMsgToClient(fixed_msg)
        | Behaviour::LogErrorSendFixedMsgToClient(fixed_msg) => forwarded_error(fixed_msg),
        Behaviour::ReturnInternalServerError => Ok(error_response(500, INTERNAL_SERVER_ERROR_MSG)),
        Behaviour::ReturnUnauthorized => Ok(error_response(401, UNAUTHORIZED_ERROR_MSG)),
    }
}

/// The response to a method a CRUD route does not answer: a 405 that names
/// the methods it does. The app never sends one, so the request is recorded
/// as a client error.
pub(crate) fn build_method_not_allowed(method: &Method) -> Result<ApiGatewayProxyResponse, Error> {
    let _record = MethodNotAllowedError::new(method.as_str());
    let mut response = error_response(405, METHOD_NOT_ALLOWED_MSG);
    response
        .headers
        .insert(ALLOW, HeaderValue::from_static(API_METHODS));
    Ok(response)
}

fn forwarded_error(public_msg: &str) -> Result<ApiGatewayProxyResponse, Error> {
    let wrapper = ResponseWrapper {
        ok: false,
        data: None,
        error: Some(public_msg.into()),
    };
    Ok(build_response(
        200,
        ContentType::Json,
        serde_json::to_string(&wrapper)?.into(),
        false,
    ))
}

fn error_response(status: i64, public_msg: &str) -> ApiGatewayProxyResponse {
    build_response(status, ContentType::Text, public_msg.into(), false)
}

// Helper functions.
// --------------------------------------------------

fn gzip_base64(input: &[u8]) -> Result<String, ServerError> {
    let mut e = GzEncoder::new(Vec::new(), Compression::default());
    e.write_all(input)
        .map_err(|e| EncodingError::with_debug("gzip write", &e))?;
    let gz = e
        .finish()
        .map_err(|e| EncodingError::with_debug("gzip finish", &e))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(gz))
}

enum ContentType {
    Json,
    Text,
}

fn build_headers(content_type: ContentType) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        match content_type {
            ContentType::Json => HeaderValue::from_static("application/json; charset=utf-8"),
            ContentType::Text => HeaderValue::from_static("text/plain; charset=utf-8"),
        },
    );
    //
    // Build CORS headers to support web clients hosted on https://fractic.io
    // accessing the API.
    //
    // Most modern browsers will not allow a web client to make a request to an
    // API unless the relevant CORS headers are set.
    //
    // NOTE: In addition to requiring the proper response headers on the request
    // itself, most modern browsers also make preflight OPTION requests before
    // sending the actual API request. These preflight requests should be
    // handled separately, and should also respond with the same CORS response
    // headers as we do here (and no body). Those preflight handlers can be
    // auto-generated by API Gateway by configuring the 'Cors' property on the
    // AWS::Serverless::Api resource:
    //
    //   Cors:
    //     AllowMethods: "'GET, POST, PUT, DELETE'"
    //     AllowHeaders: "'Content-Type,X-Amz-Date,Authorization,X-Api-Key,X-Amz-Security-Token,X-Amz-User-Agent'"
    //     AllowOrigin: "'https://example.com'"
    //     MaxAge: "'600'"
    //     AllowCredentials: true
    //   Auth:
    //     AddApiKeyRequiredToCorsPreflight: false
    //     AddDefaultAuthorizerToCorsPreflight: false
    //
    headers.insert(
        ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("https://fractic.io"),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Content-Type,X-Amz-Date,Authorization,X-Api-Key,X-Amz-Security-Token,X-Amz-User-Agent",
        ),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(API_METHODS),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers
}

// Tests.
// --------------------------------------------------

#[cfg(test)]
mod tests {
    use crate::errors::UnauthorizedError;

    use super::*;
    use aws_lambda_events::encodings::Body;
    use flate2::read::GzDecoder;
    use fractic_server_error::{define_client_error, define_user_error, CriticalError};
    use serde::Deserialize;
    use serde_json::Value;

    #[derive(Debug, Serialize, Deserialize)]
    struct MockResponseData {
        key: String,
    }

    fn decode(payload: &str) -> String {
        use std::io::Read;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .expect("failed to decode base64 payload");
        let mut gz = GzDecoder::new(&decoded[..]);
        let mut s = String::new();
        gz.read_to_string(&mut s)
            .expect("failed to decompress gzip payload");
        s
    }

    #[test]
    fn test_build_result_string() {
        let data = "Test string.".to_string();
        let result = build_ok(data).unwrap();
        let body: Value = serde_json::from_str(match &result.body.unwrap() {
            Body::Text(b) => b,
            _ => panic!("Expected response body."),
        })
        .unwrap();

        assert_eq!(result.status_code, 200);
        assert!(body["ok"].as_bool().unwrap());
        assert_eq!(decode(body["data"].as_str().unwrap()), "\"Test string.\"");
        assert!(body["error"].is_null());
    }

    #[test]
    fn test_build_result_object() {
        let error = MockResponseData {
            key: "Test value.".to_string(),
        };
        let result = build_ok(error).unwrap();
        let body: Value = serde_json::from_str(match &result.body.unwrap() {
            Body::Text(b) => b,
            _ => panic!("Expected response body."),
        })
        .unwrap();

        assert_eq!(result.status_code, 200);
        assert!(body["ok"].as_bool().unwrap());
        assert_eq!(
            serde_json::from_str::<MockResponseData>(&decode(body["data"].as_str().unwrap()))
                .unwrap()
                .key,
            "Test value."
        );
        assert!(body["error"].is_null());
    }

    #[test]
    fn test_build_user_error() {
        define_user_error!(TestError, "User error: {details}.", { details: &str });
        let error = TestError::new("test details");
        let result = build_err(error).unwrap();
        let body: Value = serde_json::from_str(match &result.body.unwrap() {
            Body::Text(b) => b,
            _ => panic!("Expected response body."),
        })
        .unwrap();

        assert_eq!(result.status_code, 200);
        assert!(!body["ok"].as_bool().unwrap());
        assert!(body["data"].is_null());
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("User error: test details."));
    }

    #[test]
    fn test_build_client_error() {
        define_client_error!(TestError, "Client error: {details}.", { details: &str });
        let error = TestError::new("test details");
        let result = build_err(error).unwrap();
        let body: Value = serde_json::from_str(match &result.body.unwrap() {
            Body::Text(b) => b,
            _ => panic!("Expected response body."),
        })
        .unwrap();

        assert_eq!(result.status_code, 200);
        assert!(!body["ok"].as_bool().unwrap());
        assert!(body["data"].is_null());
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("An invalid request was made by the application."));
        assert!(!body["error"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("client error"));
    }

    #[test]
    fn test_build_internal_error() {
        let error = CriticalError::new("internal error message");
        let result = build_err(error).unwrap();
        let body = match result.body.unwrap() {
            Body::Text(b) => b,
            _ => panic!("Expected response body."),
        };
        assert_eq!(result.status_code, 500);
        assert!(!body.contains("internal error message"));
    }

    #[test]
    fn test_build_unauthorized_error() {
        let error =
            UnauthorizedError::with_debug(&"internal authentication error message".to_string());
        let result = build_err(error).unwrap();
        let body = match result.body.unwrap() {
            Body::Text(b) => b,
            _ => panic!("Expected response body."),
        };
        assert_eq!(result.status_code, 401);
        assert!(!body.contains("internal authentication error message"));
    }
}
