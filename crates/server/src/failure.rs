//! The engine's errors as gRPC statuses.
//!
//! The code tells a client what to do next: `UNAVAILABLE` is worth
//! retrying — a write with the same idempotency key, so it applies at most
//! once — while `INVALID_ARGUMENT`, `NOT_FOUND`, `ALREADY_EXISTS` and
//! `FAILED_PRECONDITION` fail the same way again. Which operation of a
//! request failed, and the stock an insufficient-stock failure found,
//! travel in the status details as an [`ErrorDetail`](proto::ErrorDetail),
//! the way every gRPC library expects them: a `google.rpc.Status` whose
//! `details` hold it in an `Any`. Raw bytes there make other clients — Go's
//! among them — turn the whole status into `INTERNAL`.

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
        catalog::Error::InUse(_) => Code::FailedPrecondition,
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
        with_detail(code, message, &detail)
    }
}

/// A call to a suspended tenant: refused, with a detail that says why.
pub(crate) fn suspended(tenant: &str) -> Status {
    let detail = proto::ErrorDetail {
        op_index: None,
        reason: Some(proto::error_detail::Reason::TenantSuspended(
            proto::TenantSuspended {
                tenant: tenant.to_owned(),
            },
        )),
    };
    with_detail(
        Code::FailedPrecondition,
        format!("tenant {tenant:?} is suspended"),
        &detail,
    )
}

/// What a quota refusal names.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Over {
    Rate(std::time::Duration),
    Bytes { stored: u64, quota: u64 },
}

/// A call over one of its tenant's quotas.
pub(crate) fn over_quota(tenant: &str, over: Over) -> Status {
    let (quota, wait, message) = match over {
        Over::Rate(wait) => (
            proto::Quota::WriteRate,
            wait,
            format!(
                "tenant {tenant:?} is over its write rate: retry in {} ms",
                wait.as_millis().max(1)
            ),
        ),
        Over::Bytes { stored, quota } => (
            proto::Quota::StoredBytes,
            std::time::Duration::ZERO,
            format!(
                "tenant {tenant:?} stores {stored} bytes, at or over its quota of {quota}: \
                 only writes that change values in place or remove data go through"
            ),
        ),
    };
    let detail = proto::ErrorDetail {
        op_index: None,
        reason: Some(proto::error_detail::Reason::QuotaExceeded(
            proto::QuotaExceeded {
                tenant: tenant.to_owned(),
                quota: quota as i32,
                // Rounded up, so a client that waits this long gets in.
                retry_after_ms: u64::try_from(wait.as_micros().div_ceil(1000)).unwrap_or(u64::MAX),
            },
        )),
    };
    with_detail(Code::ResourceExhausted, message, &detail)
}

/// The type URL of an [`ErrorDetail`](proto::ErrorDetail) in an `Any`.
pub(crate) const ERROR_DETAIL_TYPE: &str = "type.googleapis.com/commerce.v1.ErrorDetail";

fn with_detail(code: Code, message: String, detail: &proto::ErrorDetail) -> Status {
    let rich = tonic_types::Status {
        code: code as i32,
        message: message.clone(),
        details: vec![prost_types::Any {
            type_url: ERROR_DETAIL_TYPE.into(),
            value: detail.encode_to_vec(),
        }],
    };
    Status::with_details(code, message, rich.encode_to_vec().into())
}

/// The [`ErrorDetail`](proto::ErrorDetail) a failed call carries, if any.
pub fn error_detail(status: &Status) -> Option<proto::ErrorDetail> {
    let rich = tonic_types::Status::decode(status.details()).ok()?;
    rich.details
        .iter()
        .find(|any| any.type_url == ERROR_DETAIL_TYPE)
        .and_then(|any| proto::ErrorDetail::decode(any.value.as_slice()).ok())
}

pub(crate) fn from_shapes(error: shapes::Error) -> Status {
    match error {
        shapes::Error::Catalog(error) => from_catalog(error),
        shapes::Error::Invalid(why) => Status::invalid_argument(why),
        shapes::Error::NotYetVisible => {
            Status::unavailable("the requested version is not yet visible here")
        }
        shapes::Error::Refused(refused) => Status::invalid_argument(refused.to_string()),
    }
}

/// As [`from_shapes`], for a call about a shape's `text`: a refusal
/// carries each problem with its place in the text.
pub(crate) fn from_shape_text(text: &str, error: shapes::Error) -> Status {
    let shapes::Error::Refused(refused) = error else {
        return from_shapes(error);
    };
    let detail = proto::ErrorDetail {
        op_index: None,
        reason: Some(proto::error_detail::Reason::ShapeRefused(
            proto::ShapeRefused {
                problems: problems(text, &refused),
            },
        )),
    };
    with_detail(
        Code::InvalidArgument,
        format!("the shape was refused:\n{}", refused.render(text)),
        &detail,
    )
}

/// A refusal's problems on the wire, placed in `text`.
pub(crate) fn problems(
    text: &str,
    refused: &shapes::registered::Refused,
) -> Vec<proto::ShapeProblem> {
    refused
        .problems
        .iter()
        .map(|problem| {
            let start = problem.position(text);
            let end = define::Position::of(text, problem.span.end);
            let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
            proto::ShapeProblem {
                message: problem.message.clone(),
                line: number(start.line),
                column: number(start.column),
                end_line: number(end.line),
                end_column: number(end.column),
                why: problem.why.clone().unwrap_or_default(),
                instead: problem.instead.clone().unwrap_or_default(),
            }
        })
        .collect()
}
