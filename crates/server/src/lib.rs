//! The gRPC server: the engine over the wire (`docs/design.md` §7, *Wire
//! protocol*).
//!
//! The contract is `proto/commerce/v1/commerce.proto`, compiled at build
//! time. Four services:
//!
//! - **Storefront**: one method per built-in shape, typed.
//! - **Writes**: `Apply`, a request of typed operations, atomic and
//!   idempotent; its Ack comes after the closure.
//! - **Invalidations**: the stream of what every write changed. Defined so
//!   the protocol does not change shape when it is served; until then it
//!   answers `UNIMPLEMENTED`.
//! - **Admin**: tenant creation, until the control plane exists.
//!
//! Every request names its tenant. The engine is synchronous — a write
//! waits for its sync — so each call runs on tokio's blocking pool and
//! never stalls the threads that move bytes. The decisions behind this are
//! in `docs/design.md` §14, *The wire protocol*.

mod convert;
mod failure;

pub use failure::error_detail;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};

use catalog::{Catalog, Request, TenantId};
use shapes::{Engine, GetProduct, ListCategoryPage, PageParams, RelatedBlock, RelatedParams};
use storage::Storage;
use tokio::net::TcpListener;
use tonic::codegen::tokio_stream;
use tonic::transport::server::TcpIncoming;
use tonic::{Request as Call, Response, Status};

/// The generated wire types, services and clients.
#[allow(missing_docs, clippy::all, clippy::pedantic)]
pub mod proto {
    tonic::include_proto!("commerce.v1");
}

use proto::admin_server::{Admin, AdminServer};
use proto::invalidations_server::{Invalidations, InvalidationsServer};
use proto::storefront_server::{Storefront, StorefrontServer};
use proto::writes_server::{Writes, WritesServer};

/// Every service, over one engine. Cheap to clone: clones share it.
pub struct Service<S>(Arc<Inner<S>>);

impl<S> Clone for Service<S> {
    fn clone(&self) -> Self {
        Service(Arc::clone(&self.0))
    }
}

/// The engine, and the tenants looked up so far.
struct Inner<S> {
    engine: Engine<S>,
    /// Tenant ids by name. Tenants are never renamed or deleted, so an
    /// entry never goes stale.
    tenants: Mutex<HashMap<String, TenantId>>,
}

impl<S: Storage + 'static> Service<S> {
    /// A service over `engine`.
    pub fn new(engine: Engine<S>) -> Service<S> {
        Service(Arc::new(Inner {
            engine,
            tenants: Mutex::new(HashMap::new()),
        }))
    }

    /// A service over a new engine on `storage`.
    pub fn on(storage: S) -> Service<S> {
        Service::new(Engine::new(Catalog::new(storage)))
    }

    /// The engine behind it.
    pub fn engine(&self) -> &Engine<S> {
        &self.0.engine
    }

    /// Serves every service on `listener` until the task is dropped.
    pub async fn serve(self, listener: TcpListener) -> Result<(), tonic::transport::Error> {
        tonic::transport::Server::builder()
            .add_service(StorefrontServer::new(self.clone()))
            .add_service(WritesServer::new(self.clone()))
            .add_service(InvalidationsServer::new(self.clone()))
            .add_service(AdminServer::new(self))
            .serve_with_incoming(TcpIncoming::from(listener))
            .await
    }

    /// Runs `work` on the blocking pool.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Inner<S>) -> Result<T, Status> + Send + 'static,
    ) -> Result<T, Status> {
        let inner = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || work(&inner))
            .await
            .map_err(|error| Status::internal(format!("the call did not finish: {error}")))?
    }
}

impl<S: Storage> Inner<S> {
    /// The id of the tenant named `name`.
    fn tenant(&self, name: &str) -> Result<TenantId, Status> {
        if let Some(&id) = self
            .tenants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
        {
            return Ok(id);
        }
        let id = self
            .engine
            .catalog()
            .tenant(name)
            .map_err(failure::from_catalog)?
            .ok_or_else(|| Status::not_found(format!("tenant {name:?}")))?;
        self.tenants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), id);
        Ok(id)
    }
}

/// Binds `addr` for [`Service::serve`]; also returns the address bound,
/// which tells the port when `addr` asked for any (port 0).
pub async fn bind(addr: SocketAddr) -> std::io::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    Ok((listener, bound))
}

#[tonic::async_trait]
impl<S: Storage + 'static> Storefront for Service<S> {
    async fn get_product(
        &self,
        call: Call<proto::GetProductRequest>,
    ) -> Result<Response<proto::GetProductResponse>, Status> {
        let request = call.into_inner();
        let at_least = convert::at_least(&request.at_least)?;
        self.blocking(move |service| {
            let tenant = service.tenant(&request.tenant)?;
            let answer = service
                .engine
                .answer::<GetProduct>(tenant, &request.product, at_least)
                .map_err(failure::from_shapes)?;
            Ok(Response::new(proto::GetProductResponse {
                product: answer.output.as_ref().as_ref().map(convert::product_view),
                version: convert::version(answer.version),
            }))
        })
        .await
    }

    async fn list_category_page(
        &self,
        call: Call<proto::ListCategoryPageRequest>,
    ) -> Result<Response<proto::ListCategoryPageResponse>, Status> {
        let request = call.into_inner();
        let at_least = convert::at_least(&request.at_least)?;
        let params = PageParams {
            category: request.category,
            page: request.page,
            size: request.size,
        };
        self.blocking(move |service| {
            let tenant = service.tenant(&request.tenant)?;
            let answer = service
                .engine
                .answer::<ListCategoryPage>(tenant, &params, at_least)
                .map_err(failure::from_shapes)?;
            Ok(Response::new(proto::ListCategoryPageResponse {
                page: answer.output.as_ref().as_ref().map(convert::category_page),
                version: convert::version(answer.version),
            }))
        })
        .await
    }

    async fn related_block(
        &self,
        call: Call<proto::RelatedBlockRequest>,
    ) -> Result<Response<proto::RelatedBlockResponse>, Status> {
        let request = call.into_inner();
        let at_least = convert::at_least(&request.at_least)?;
        let params = RelatedParams {
            product: request.product,
            limit: request.limit,
        };
        self.blocking(move |service| {
            let tenant = service.tenant(&request.tenant)?;
            let answer = service
                .engine
                .answer::<RelatedBlock>(tenant, &params, at_least)
                .map_err(failure::from_shapes)?;
            Ok(Response::new(proto::RelatedBlockResponse {
                related: answer
                    .output
                    .as_ref()
                    .as_ref()
                    .map(|cards| proto::RelatedProducts {
                        products: cards.iter().map(convert::card).collect(),
                    }),
                version: convert::version(answer.version),
            }))
        })
        .await
    }
}

#[tonic::async_trait]
impl<S: Storage + 'static> Writes for Service<S> {
    async fn apply(&self, call: Call<proto::ApplyRequest>) -> Result<Response<proto::Ack>, Status> {
        let request = call.into_inner();
        let ops = convert::ops(request.ops)?;
        self.blocking(move |service| {
            let tenant = service.tenant(&request.tenant)?;
            let ack = service
                .engine
                .apply(
                    tenant,
                    &Request {
                        idempotency_key: request.idempotency_key,
                        ops,
                    },
                )
                .map_err(failure::from_shapes)?;
            Ok(Response::new(convert::ack(&ack)))
        })
        .await
    }
}

#[tonic::async_trait]
impl<S: Storage + 'static> Invalidations for Service<S> {
    type SubscribeStream = tokio_stream::Empty<Result<proto::Invalidation, Status>>;

    async fn subscribe(
        &self,
        _call: Call<proto::SubscribeRequest>,
    ) -> Result<Response<Self::SubscribeStream>, Status> {
        Err(Status::unimplemented(
            "the invalidation stream is defined but not served yet",
        ))
    }
}

#[tonic::async_trait]
impl<S: Storage + 'static> Admin for Service<S> {
    async fn create_tenant(
        &self,
        call: Call<proto::CreateTenantRequest>,
    ) -> Result<Response<proto::CreateTenantResponse>, Status> {
        let name = call.into_inner().name;
        self.blocking(move |service| {
            service
                .engine
                .catalog()
                .create_tenant(&name)
                .map_err(failure::from_catalog)?;
            Ok(Response::new(proto::CreateTenantResponse {}))
        })
        .await
    }
}
