use async_trait::async_trait;
use aws_lambda_events::{
    apigw::{ApiGatewayProxyRequest, ApiGatewayProxyResponse},
    http::Method,
};
use fractic_aws_dynamo::schema::{DynamoObject, PkSk};
use fractic_server_error::ServerError;
use lambda_runtime::Error;
use serde::{de::DeserializeOwned, Deserialize};
use std::pin::Pin;

use crate::{
    errors::{InvalidRequestError, UnauthorizedError},
    handle_with_router::routing_config::{
        is_allowed_access, is_allowed_owned_access, preliminary_access_check, CrudSpec,
    },
    shared::{
        request_processing::{parse_request_data, parse_request_metadata, request_data_is_list},
        response_building::{build_err, build_method_not_allowed, build_result},
    },
    CrudAccess, OwnedCrudAccess, Validation,
};

#[derive(Deserialize)]
#[serde(untagged)]
pub enum ItemRef {
    Id(PkSk),
    Key {
        parent_id: Option<PkSk>,
        key: String,
    },
    None {
        parent_id: Option<PkSk>,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum ItemRefs {
    Id(Vec<PkSk>),
    Key {
        parent_id: Option<PkSk>,
        keys: Vec<String>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", bound(deserialize = ""))]
pub enum CrudOperation<T: DynamoObject> {
    List {
        parent_id: Option<PkSk>,
    },
    Create {
        parent_id: Option<PkSk>,
        after: Option<PkSk>,
        data: T::Data,
    },
    CreateMultiple {
        parent_id: Option<PkSk>,
        after: Option<PkSk>,
        data: Vec<T::Data>,
    },
    Read {
        item_ref: ItemRef,
    },
    ReadMultiple {
        item_refs: ItemRefs,
    },
    Update {
        item: T,
    },
    Delete {
        item_ref: ItemRef,
        #[serde(default)]
        non_recursive: bool,
    },
    DeleteMultiple {
        item_refs: ItemRefs,
        #[serde(default)]
        non_recursive: bool,
    },
    DeleteAll {
        parent_id: Option<PkSk>,
        #[serde(default)]
        non_recursive: bool,
    },
    ReplaceAll {
        parent_id: Option<PkSk>,
        data: Vec<T::Data>,
    },
}

type BoxedCrudHandler<T, O> = Box<
    dyn Fn(
            CrudOperation<T>,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<O, ServerError>> + Send>>
        + Send
        + Sync,
>;

/// Non-owned CRUD spec with per-operation access controls.
pub struct Crud<T, O>
where
    T: DynamoObject + DeserializeOwned + Send + 'static,
    O: serde::Serialize + Send + 'static,
{
    access: CrudAccess,
    validation: Validation<CrudOperation<T>>,
    handler: BoxedCrudHandler<T, O>,
}

impl<T, O> Crud<T, O>
where
    T: DynamoObject + DeserializeOwned + Send + 'static,
    O: serde::Serialize + Send + 'static,
{
    #[allow(
        clippy::new_ret_no_self,
        reason = "routing tables hold specs as `Box<dyn CrudSpec>`, which `new` returns"
    )]
    pub fn new<H, Fut>(
        access: CrudAccess,
        validation: Validation<CrudOperation<T>>,
        handler: H,
    ) -> Box<dyn CrudSpec>
    where
        H: Fn(CrudOperation<T>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<O, ServerError>> + Send + 'static,
    {
        Box::new(Self {
            access,
            validation,
            handler: Box::new(move |op| Box::pin(handler(op))),
        })
    }
}

#[async_trait]
impl<T, O> CrudSpec for Crud<T, O>
where
    T: DynamoObject + DeserializeOwned + Send + 'static,
    O: serde::Serialize + Send + 'static,
{
    async fn resolve(
        &self,
        request: &ApiGatewayProxyRequest,
    ) -> Result<ApiGatewayProxyResponse, Error> {
        let metadata = match parse_request_metadata(request) {
            Ok(m) => m,
            Err(e) => return build_err(e),
        };
        let method = &request.http_method;
        let op = match *method {
            Method::POST => {
                if has_flag(request, "replace_all") {
                    if !is_allowed_access(&metadata, &self.access.replace_all) {
                        return build_err(UnauthorizedError::new());
                    }
                    let parent_id = match get_optional_pksk(request, "parent_id") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    let data = match parse_request_data::<Vec<T::Data>>(request) {
                        Ok(d) => d,
                        Err(e) => return build_err(e),
                    };
                    CrudOperation::ReplaceAll { parent_id, data }
                } else {
                    if !is_allowed_access(&metadata, &self.access.create) {
                        return build_err(UnauthorizedError::new());
                    }
                    let parent_id = match get_optional_pksk(request, "parent_id") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    let after = match get_optional_pksk(request, "after") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    // Batch create if body is a list, single create otherwise.
                    if request_data_is_list(request) {
                        let list = match parse_request_data::<Vec<T::Data>>(request) {
                            Ok(d) => d,
                            Err(e) => return build_err(e),
                        };
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::CreateMultiple {
                            parent_id,
                            after,
                            data: list,
                        }
                    } else {
                        let data = match parse_request_data::<T::Data>(request) {
                            Ok(d) => d,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::Create {
                            parent_id,
                            after,
                            data,
                        }
                    }
                }
            }
            Method::GET => {
                if has_flag(request, "all") {
                    if !is_allowed_access(&metadata, &self.access.list) {
                        return build_err(UnauthorizedError::new());
                    }
                    let parent_id = match get_optional_pksk(request, "parent_id") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    CrudOperation::List { parent_id }
                } else {
                    if !is_allowed_access(&metadata, &self.access.read) {
                        return build_err(UnauthorizedError::new());
                    }
                    if let Some(res) = maybe_ids(request) {
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        let ids = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::ReadMultiple {
                            item_refs: ItemRefs::Id(ids),
                        }
                    } else if let Some(res) = maybe_keys(request) {
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        let (parent_id, keys) = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::ReadMultiple {
                            item_refs: ItemRefs::Key { parent_id, keys },
                        }
                    } else if let Some(res) = maybe_id(request) {
                        let id = match res {
                            Ok(id) => id,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::Read {
                            item_ref: ItemRef::Id(id),
                        }
                    } else if let Some(res) = maybe_key(request) {
                        let (parent_id, key) = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::Read {
                            item_ref: ItemRef::Key { parent_id, key },
                        }
                    } else {
                        let parent_id = match get_optional_pksk(request, "parent_id") {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::Read {
                            item_ref: ItemRef::None { parent_id },
                        }
                    }
                }
            }
            Method::PUT => {
                if !is_allowed_access(&metadata, &self.access.update) {
                    return build_err(UnauthorizedError::new());
                }
                let item = match parse_request_data::<T>(request) {
                    Ok(i) => i,
                    Err(e) => return build_err(e),
                };
                CrudOperation::Update { item }
            }
            Method::DELETE => {
                let non_recursive = has_flag(request, "non_recursive");
                if non_recursive && !self.access.allow_non_recursive_delete {
                    return build_err(UnauthorizedError::new());
                }
                if has_flag(request, "all") {
                    if !is_allowed_access(&metadata, &self.access.delete_all) {
                        return build_err(UnauthorizedError::new());
                    }
                    let parent_id = match get_optional_pksk(request, "parent_id") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    CrudOperation::DeleteAll {
                        parent_id,
                        non_recursive,
                    }
                } else {
                    if !is_allowed_access(&metadata, &self.access.delete) {
                        return build_err(UnauthorizedError::new());
                    }
                    if let Some(res) = maybe_ids(request) {
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        let ids = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::DeleteMultiple {
                            item_refs: ItemRefs::Id(ids),
                            non_recursive,
                        }
                    } else if let Some(res) = maybe_keys(request) {
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        let (parent_id, keys) = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::DeleteMultiple {
                            item_refs: ItemRefs::Key { parent_id, keys },
                            non_recursive,
                        }
                    } else if let Some(res) = maybe_id(request) {
                        let id = match res {
                            Ok(id) => id,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::Delete {
                            item_ref: ItemRef::Id(id),
                            non_recursive,
                        }
                    } else if let Some(res) = maybe_key(request) {
                        let (parent_id, key) = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::Delete {
                            item_ref: ItemRef::Key { parent_id, key },
                            non_recursive,
                        }
                    } else {
                        let parent_id = match get_optional_pksk(request, "parent_id") {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::Delete {
                            item_ref: ItemRef::None { parent_id },
                            non_recursive,
                        }
                    }
                }
            }
            _ => return build_method_not_allowed(method),
        };
        if let Err(e) = self.validation.validate(request, &op, &metadata) {
            return build_err(e);
        }
        build_result((self.handler)(op).await)
    }
}

/// Reads the owner out of an id.
type OwnerExtractor = Box<dyn Fn(&PkSk) -> Option<&str> + Send + Sync>;

/// Owned CRUD spec with per-operation access controls and ownership extraction.
pub struct OwnedCrud<T, O>
where
    T: DynamoObject + DeserializeOwned + Send + 'static,
    O: serde::Serialize + Send + 'static,
{
    owner_of_id: OwnerExtractor,
    owner_of_parent_id: OwnerExtractor,
    access: OwnedCrudAccess,
    validation: Validation<CrudOperation<T>>,
    handler: BoxedCrudHandler<T, O>,
}

impl<T, O> OwnedCrud<T, O>
where
    T: DynamoObject + DeserializeOwned + Send + 'static,
    O: serde::Serialize + Send + 'static,
{
    #[allow(
        clippy::new_ret_no_self,
        reason = "routing tables hold specs as `Box<dyn CrudSpec>`, which `new` returns"
    )]
    pub fn new<H, Fut, FOwnerId, FOwnerParentId>(
        owner_of_id: FOwnerId,
        owner_of_parent_id: FOwnerParentId,
        access: OwnedCrudAccess,
        validation: Validation<CrudOperation<T>>,
        handler: H,
    ) -> Box<dyn CrudSpec>
    where
        FOwnerId: Fn(&PkSk) -> Option<&str> + Send + Sync + 'static,
        FOwnerParentId: Fn(&PkSk) -> Option<&str> + Send + Sync + 'static,
        H: Fn(CrudOperation<T>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<O, ServerError>> + Send + 'static,
    {
        Box::new(Self {
            owner_of_id: Box::new(owner_of_id),
            owner_of_parent_id: Box::new(owner_of_parent_id),
            access,
            validation,
            handler: Box::new(move |op| Box::pin(handler(op))),
        })
    }

    /// The owner of the parent that `parent_id` names, or of the root when
    /// there is none.
    fn parent_owner<'p>(&self, parent_id: &'p Option<PkSk>) -> Option<&'p str> {
        (self.owner_of_parent_id)(parent_id.as_ref().unwrap_or_else(|| PkSk::root()))
    }
}

#[async_trait]
impl<T, O> CrudSpec for OwnedCrud<T, O>
where
    T: DynamoObject + DeserializeOwned + Send + 'static,
    O: serde::Serialize + Send + 'static,
{
    async fn resolve(
        &self,
        request: &ApiGatewayProxyRequest,
    ) -> Result<ApiGatewayProxyResponse, Error> {
        let metadata = match parse_request_metadata(request) {
            Ok(m) => m,
            Err(e) => return build_err(e),
        };
        let method = &request.http_method;
        let op = match *method {
            Method::POST => {
                if has_flag(request, "replace_all") {
                    if !preliminary_access_check(&metadata, &self.access.replace_all) {
                        return build_err(UnauthorizedError::new());
                    }
                    let parent_id = match get_optional_pksk(request, "parent_id") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    if !is_allowed_owned_access(
                        &metadata,
                        &self.access.replace_all,
                        self.parent_owner(&parent_id),
                    ) {
                        return build_err(UnauthorizedError::new());
                    }
                    let data = match parse_request_data::<Vec<T::Data>>(request) {
                        Ok(d) => d,
                        Err(e) => return build_err(e),
                    };
                    CrudOperation::ReplaceAll { parent_id, data }
                } else {
                    if !preliminary_access_check(&metadata, &self.access.create) {
                        return build_err(UnauthorizedError::new());
                    }
                    let parent_id = match get_optional_pksk(request, "parent_id") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    let after = match get_optional_pksk(request, "after") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    if !is_allowed_owned_access(
                        &metadata,
                        &self.access.create,
                        self.parent_owner(&parent_id),
                    ) {
                        return build_err(UnauthorizedError::new());
                    }
                    // Batch create if body is a list, single create otherwise.
                    if request_data_is_list(request) {
                        let list = match parse_request_data::<Vec<T::Data>>(request) {
                            Ok(d) => d,
                            Err(e) => return build_err(e),
                        };
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::CreateMultiple {
                            parent_id,
                            after,
                            data: list,
                        }
                    } else {
                        let data = match parse_request_data::<T::Data>(request) {
                            Ok(d) => d,
                            Err(e) => return build_err(e),
                        };
                        CrudOperation::Create {
                            parent_id,
                            after,
                            data,
                        }
                    }
                }
            }
            Method::GET => {
                if has_flag(request, "all") {
                    if !preliminary_access_check(&metadata, &self.access.list) {
                        return build_err(UnauthorizedError::new());
                    }
                    let parent_id = match get_optional_pksk(request, "parent_id") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    if !is_allowed_owned_access(
                        &metadata,
                        &self.access.list,
                        self.parent_owner(&parent_id),
                    ) {
                        return build_err(UnauthorizedError::new());
                    }
                    CrudOperation::List { parent_id }
                } else {
                    if !preliminary_access_check(&metadata, &self.access.read) {
                        return build_err(UnauthorizedError::new());
                    }
                    if let Some(res) = maybe_ids(request) {
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        let ids = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        let all_authorized = ids.iter().all(|id| {
                            is_allowed_owned_access(
                                &metadata,
                                &self.access.read,
                                (self.owner_of_id)(id),
                            )
                        });
                        if !all_authorized {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::ReadMultiple {
                            item_refs: ItemRefs::Id(ids),
                        }
                    } else if let Some(res) = maybe_keys(request) {
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        let (parent_id, keys) = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        if !is_allowed_owned_access(
                            &metadata,
                            &self.access.read,
                            self.parent_owner(&parent_id),
                        ) {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::ReadMultiple {
                            item_refs: ItemRefs::Key { parent_id, keys },
                        }
                    } else if let Some(res) = maybe_id(request) {
                        let id = match res {
                            Ok(id) => id,
                            Err(e) => return build_err(e),
                        };
                        if !is_allowed_owned_access(
                            &metadata,
                            &self.access.read,
                            (self.owner_of_id)(&id),
                        ) {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::Read {
                            item_ref: ItemRef::Id(id),
                        }
                    } else if let Some(res) = maybe_key(request) {
                        let (parent_id, key) = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        if !is_allowed_owned_access(
                            &metadata,
                            &self.access.read,
                            self.parent_owner(&parent_id),
                        ) {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::Read {
                            item_ref: ItemRef::Key { parent_id, key },
                        }
                    } else {
                        let parent_id = match get_optional_pksk(request, "parent_id") {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        if !is_allowed_owned_access(
                            &metadata,
                            &self.access.read,
                            self.parent_owner(&parent_id),
                        ) {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::Read {
                            item_ref: ItemRef::None { parent_id },
                        }
                    }
                }
            }
            Method::PUT => {
                if !preliminary_access_check(&metadata, &self.access.update) {
                    return build_err(UnauthorizedError::new());
                }
                let item = match parse_request_data::<T>(request) {
                    Ok(i) => i,
                    Err(e) => return build_err(e),
                };
                if !is_allowed_owned_access(
                    &metadata,
                    &self.access.update,
                    (self.owner_of_id)(item.id()),
                ) {
                    return build_err(UnauthorizedError::new());
                }
                CrudOperation::Update { item }
            }
            Method::DELETE => {
                let non_recursive = has_flag(request, "non_recursive");
                if non_recursive && !self.access.allow_non_recursive_delete {
                    return build_err(UnauthorizedError::new());
                }
                if has_flag(request, "all") {
                    if !preliminary_access_check(&metadata, &self.access.delete_all) {
                        return build_err(UnauthorizedError::new());
                    }
                    let parent_id = match get_optional_pksk(request, "parent_id") {
                        Ok(v) => v,
                        Err(e) => return build_err(e),
                    };
                    if !is_allowed_owned_access(
                        &metadata,
                        &self.access.delete_all,
                        self.parent_owner(&parent_id),
                    ) {
                        return build_err(UnauthorizedError::new());
                    }
                    CrudOperation::DeleteAll {
                        parent_id,
                        non_recursive,
                    }
                } else {
                    if !preliminary_access_check(&metadata, &self.access.delete) {
                        return build_err(UnauthorizedError::new());
                    }
                    if let Some(res) = maybe_ids(request) {
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        let ids = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        let all_authorized = ids.iter().all(|id| {
                            is_allowed_owned_access(
                                &metadata,
                                &self.access.delete,
                                (self.owner_of_id)(id),
                            )
                        });
                        if !all_authorized {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::DeleteMultiple {
                            item_refs: ItemRefs::Id(ids),
                            non_recursive,
                        }
                    } else if let Some(res) = maybe_keys(request) {
                        if !self.access.allow_batching {
                            return build_err(UnauthorizedError::new());
                        }
                        let (parent_id, keys) = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        if !is_allowed_owned_access(
                            &metadata,
                            &self.access.delete,
                            self.parent_owner(&parent_id),
                        ) {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::DeleteMultiple {
                            item_refs: ItemRefs::Key { parent_id, keys },
                            non_recursive,
                        }
                    } else if let Some(res) = maybe_id(request) {
                        let id = match res {
                            Ok(id) => id,
                            Err(e) => return build_err(e),
                        };
                        if !is_allowed_owned_access(
                            &metadata,
                            &self.access.delete,
                            (self.owner_of_id)(&id),
                        ) {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::Delete {
                            item_ref: ItemRef::Id(id),
                            non_recursive,
                        }
                    } else if let Some(res) = maybe_key(request) {
                        let (parent_id, key) = match res {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        if !is_allowed_owned_access(
                            &metadata,
                            &self.access.delete,
                            self.parent_owner(&parent_id),
                        ) {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::Delete {
                            item_ref: ItemRef::Key { parent_id, key },
                            non_recursive,
                        }
                    } else {
                        let parent_id = match get_optional_pksk(request, "parent_id") {
                            Ok(v) => v,
                            Err(e) => return build_err(e),
                        };
                        if !is_allowed_owned_access(
                            &metadata,
                            &self.access.delete,
                            self.parent_owner(&parent_id),
                        ) {
                            return build_err(UnauthorizedError::new());
                        }
                        CrudOperation::Delete {
                            item_ref: ItemRef::None { parent_id },
                            non_recursive,
                        }
                    }
                }
            }
            _ => return build_method_not_allowed(method),
        };
        if let Err(e) = self.validation.validate(request, &op, &metadata) {
            return build_err(e);
        }
        build_result((self.handler)(op).await)
    }
}

fn get_optional_pksk(
    request: &ApiGatewayProxyRequest,
    key: &str,
) -> Result<Option<PkSk>, ServerError> {
    Ok(match request.query_string_parameters.first(key) {
        Some(val) => Some(
            PkSk::from_string(val)
                .map_err(|e| InvalidRequestError::with_debug(&format!("invalid {}", key), &e))?,
        ),
        None => None,
    })
}

fn has_flag(request: &ApiGatewayProxyRequest, key: &str) -> bool {
    request.query_string_parameters.first(key).is_some()
}

fn maybe_id(request: &ApiGatewayProxyRequest) -> Option<Result<PkSk, ServerError>> {
    request.query_string_parameters.first("id").map(|raw| {
        PkSk::from_string(raw).map_err(|e| InvalidRequestError::with_debug("invalid id", &e))
    })
}

fn maybe_key(
    request: &ApiGatewayProxyRequest,
) -> Option<Result<(Option<PkSk>, String), ServerError>> {
    request.query_string_parameters.first("key").map(|raw| {
        let key = raw.trim();
        if key.is_empty() {
            return Err(InvalidRequestError::new(
                "query parameter 'key' must not be empty",
            ));
        }
        let parent_id = get_optional_pksk(request, "parent_id")?;
        Ok((parent_id, key.to_owned()))
    })
}

fn maybe_ids(request: &ApiGatewayProxyRequest) -> Option<Result<Vec<PkSk>, ServerError>> {
    request.query_string_parameters.first("ids").map(|raw| {
        let mut ids: Vec<PkSk> = Vec::new();
        if raw.trim().is_empty() {
            return Err(InvalidRequestError::new(
                "query parameter 'ids' must not be empty",
            ));
        }
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return Err(InvalidRequestError::new(
                    "query parameter 'ids' contains empty id",
                ));
            }
            match PkSk::from_string(trimmed) {
                Ok(p) => ids.push(p),
                Err(e) => return Err(InvalidRequestError::with_debug("invalid id in 'ids'", &e)),
            }
        }
        Ok(ids)
    })
}

/// The parent id and the keys under it.
type KeysQuery = (Option<PkSk>, Vec<String>);

fn maybe_keys(request: &ApiGatewayProxyRequest) -> Option<Result<KeysQuery, ServerError>> {
    request.query_string_parameters.first("keys").map(|raw| {
        let mut keys: Vec<String> = Vec::new();
        if raw.trim().is_empty() {
            return Err(InvalidRequestError::new(
                "query parameter 'keys' must not be empty",
            ));
        }
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return Err(InvalidRequestError::new(
                    "query parameter 'keys' contains empty key",
                ));
            }
            keys.push(trimmed.to_owned());
        }
        let parent_id = get_optional_pksk(request, "parent_id")?;
        Ok((parent_id, keys))
    })
}

// Tests.
// ----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    use aws_lambda_events::{apigw::ApiGatewayRequestAuthorizer, http::header::ALLOW};

    use crate::OwnedAccess;
    use fractic_aws_dynamo::{
        dynamo_object,
        schema::{IdLogic, NestingLogic},
    };
    use fractic_server_error::{install_error_sink, ErrorKind, ErrorOrigin, ErrorRecord};
    use serde::{Deserialize, Serialize};

    use super::*;

    #[derive(Debug, Serialize, Deserialize, Clone, Default)]
    pub struct TestData;

    dynamo_object!(
        TestObject,
        TestData,
        "TEST",
        IdLogic::UuidV4,
        NestingLogic::Root
    );

    #[test]
    fn deserializes_id_and_key_references_for_generated_transports() {
        let id: ItemRef = serde_json::from_str(r#""ROOT|THING#1""#).unwrap();
        assert!(matches!(id, ItemRef::Id(_)));

        let key: ItemRef = serde_json::from_str(r#"{"parent_id":null,"key":"active"}"#).unwrap();
        assert!(matches!(key, ItemRef::Key { key, .. } if key == "active"));

        let ids: ItemRefs = serde_json::from_str(r#"["ROOT|THING#1","ROOT|THING#2"]"#).unwrap();
        assert!(matches!(ids, ItemRefs::Id(ids) if ids.len() == 2));
    }

    #[test]
    fn delete_operations_default_to_recursive() {
        let omitted: CrudOperation<TestObject> =
            serde_json::from_str(r#"{"operation":"delete","item_ref":"ROOT|TEST#1"}"#).unwrap();
        assert!(matches!(
            omitted,
            CrudOperation::Delete {
                non_recursive: false,
                ..
            }
        ));

        let omitted: CrudOperation<TestObject> =
            serde_json::from_str(r#"{"operation":"delete_multiple","item_refs":["ROOT|TEST#1"]}"#)
                .unwrap();
        assert!(matches!(
            omitted,
            CrudOperation::DeleteMultiple {
                non_recursive: false,
                ..
            }
        ));

        let omitted: CrudOperation<TestObject> =
            serde_json::from_str(r#"{"operation":"delete_all"}"#).unwrap();
        assert!(matches!(
            omitted,
            CrudOperation::DeleteAll {
                non_recursive: false,
                ..
            }
        ));

        let explicit: CrudOperation<TestObject> = serde_json::from_str(
            r#"{"operation":"delete","item_ref":"ROOT|TEST#1","non_recursive":true}"#,
        )
        .unwrap();
        assert!(matches!(
            explicit,
            CrudOperation::Delete {
                non_recursive: true,
                ..
            }
        ));
    }

    static RECORDS: Mutex<Vec<ErrorRecord>> = Mutex::new(Vec::new());

    fn record_errors() {
        install_error_sink(ErrorOrigin::default(), |record| {
            RECORDS.lock().unwrap().push(record);
        });
    }

    fn patch() -> ApiGatewayProxyRequest {
        let mut request = ApiGatewayProxyRequest::default();
        request.http_method = Method::PATCH;
        request
    }

    async fn assert_answers_patch_with_405(spec: Box<dyn CrudSpec>, handler_called: &AtomicBool) {
        let response = spec.resolve(&patch()).await.unwrap();

        assert_eq!(response.status_code, 405);
        assert_eq!(response.headers[ALLOW], "GET, POST, PUT, DELETE");
        assert!(!handler_called.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn crud_answers_an_unsupported_method_with_405() {
        let handler_called = Arc::new(AtomicBool::new(false));
        let called = handler_called.clone();
        let spec = Crud::<TestObject, ()>::new(
            CrudAccess::default(),
            Validation::None,
            move |_op: CrudOperation<TestObject>| {
                called.store(true, Ordering::SeqCst);
                async { Ok(()) }
            },
        );
        assert_answers_patch_with_405(spec, &handler_called).await;
    }

    #[tokio::test]
    async fn owned_crud_answers_an_unsupported_method_with_405() {
        let handler_called = Arc::new(AtomicBool::new(false));
        let called = handler_called.clone();
        let spec = OwnedCrud::<TestObject, ()>::new(
            |_: &PkSk| None,
            |_: &PkSk| None,
            OwnedCrudAccess::default(),
            Validation::None,
            move |_op: CrudOperation<TestObject>| {
                called.store(true, Ordering::SeqCst);
                async { Ok(()) }
            },
        );
        assert_answers_patch_with_405(spec, &handler_called).await;
    }

    fn post_by(user_sub: &str, body: &str) -> ApiGatewayProxyRequest {
        let mut authorizer = ApiGatewayRequestAuthorizer::default();
        authorizer.fields = [(
            "claims".into(),
            serde_json::json!({ "cognito:username": user_sub, "sub": user_sub }),
        )]
        .into();
        let mut request = ApiGatewayProxyRequest::default();
        request.http_method = Method::POST;
        request.request_context.authorizer = authorizer;
        request.body = Some(body.to_owned());
        request
    }

    #[tokio::test]
    async fn owned_crud_creates_only_under_a_parent_the_caller_owns() {
        let handler_called = Arc::new(AtomicBool::new(false));
        let called = handler_called.clone();
        let spec = OwnedCrud::<TestObject, ()>::new(
            |_: &PkSk| None,
            |parent: &PkSk| (parent == PkSk::root()).then_some("owner"),
            OwnedCrudAccess {
                create: OwnedAccess::Owner,
                ..OwnedCrudAccess::default()
            },
            Validation::None,
            move |_op: CrudOperation<TestObject>| {
                called.store(true, Ordering::SeqCst);
                async { Ok(()) }
            },
        );
        for body in ["null", "[null]"] {
            let refused = spec.resolve(&post_by("stranger", body)).await.unwrap();
            assert_eq!(refused.status_code, 401, "{body}");
            assert!(!handler_called.load(Ordering::SeqCst), "{body}");

            let created = spec.resolve(&post_by("owner", body)).await.unwrap();
            assert_eq!(created.status_code, 200, "{body}");
            assert!(handler_called.swap(false, Ordering::SeqCst), "{body}");
        }
    }

    #[tokio::test]
    async fn an_unsupported_method_is_recorded_as_a_client_error() {
        record_errors();
        let spec = Crud::<TestObject, ()>::new(
            CrudAccess::default(),
            Validation::None,
            |_op: CrudOperation<TestObject>| async { Ok(()) },
        );
        spec.resolve(&patch()).await.unwrap();

        // Collected before asserting: a failed assert's panic is recorded too,
        // through the same lock.
        let kinds: Vec<ErrorKind> = RECORDS
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.message.contains("'PATCH'"))
            .map(|r| r.kind)
            .collect();
        assert!(!kinds.is_empty());
        assert!(kinds.iter().all(|kind| *kind == ErrorKind::Client));
    }
}
