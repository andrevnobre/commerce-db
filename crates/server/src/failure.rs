//! The engine's errors as gRPC statuses.
//!
//! The code tells a client what to do next: `UNAVAILABLE` is worth
//! retrying — a write with the same idempotency key, so it applies at most
//! once — while `INVALID_ARGUMENT`, `NOT_FOUND`, `ALREADY_EXISTS` and
//! `FAILED_PRECONDITION` fail the same way again. Which operation of a
//! request failed, and the stock an insufficient-stock failure found,
//! travel in the status details as an [`ErrorDetail`](proto::ErrorDetail).

use prost::Message;
use tonic::{Code, Status};

use crate::proto;

pub(crate) fn from_catalog(error: catalog::Error) -> Status {
    let mut detail = proto::ErrorDetail::default();
    let error = match error {
        catalog::Error::Op { index, source } => {
            detail.op_index = u32::try_from(index).ok();
            *source
        }
        error => error,
    };
    let code = match &error {
        catalog::Error::Storage(_) => Code::Unavailable,
        catalog::Error::Corruption(_) => Code::DataLoss,
        catalog::Error::NotFound(_) => Code::NotFound,
        catalog::Error::AlreadyExists(_) | catalog::Error::IdempotencyConflict(_) => {
            Code::AlreadyExists
        }
        catalog::Error::Invalid(_) => Code::InvalidArgument,
        catalog::Error::InsufficientStock { sku, stock } => {
            detail.reason = Some(proto::error_detail::Reason::InsufficientStock(
                proto::InsufficientStock {
                    sku: sku.clone(),
                    stock: *stock,
                },
            ));
            Code::FailedPrecondition
        }
        // Not nested: a request reports its first failure.
        catalog::Error::Op { .. } => Code::Internal,
    };
    let message = match detail.op_index {
        Some(index) => format!("operation {index}: {error}"),
        None => error.to_string(),
    };
    if detail == proto::ErrorDetail::default() {
        Status::new(code, message)
    } else {
        Status::with_details(code, message, detail.encode_to_vec().into())
    }
}

pub(crate) fn from_shapes(error: shapes::Error) -> Status {
    match error {
        shapes::Error::Catalog(error) => from_catalog(error),
        shapes::Error::Invalid(why) => Status::invalid_argument(why),
        shapes::Error::NotYetVisible => {
            Status::unavailable("the requested version is not yet visible here")
        }
    }
}
