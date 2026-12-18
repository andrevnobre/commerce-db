//! The gRPC server: the engine over the wire (`docs/design.md` §7, *Wire
//! protocol*).
//!
//! The contract is `proto/commerce/v1/commerce.proto`, compiled at build
//! time. Four services:
//!
//! - **Storefront**: one method per built-in shape, typed.
//! - **Writes**: `Apply`, a request of typed operations, atomic and
//!   idempotent; its Ack comes after the closure. `Import`, a store's
//!   catalog as a stream of chunks, each one such a request at bulk
//!   priority, acknowledged in turn.
//! - **Invalidations**: the stream of what every write changed. Defined so
//!   the protocol does not change shape when it is served; until then it
//!   answers `UNIMPLEMENTED`.
//! - **Inspection**: read-only answers for operators — tenants, records,
//!   a record's stored keys, what an answer is made from, recent closures,
//!   engine statistics, each tenant's write-to-visible latency. Behind the
//!   `inspect` role, and every call audited — who, what, and the answer —
//!   refused calls too (the `audit` module).
//! - **Admin**: tenants and their settings — create, read, change,
//!   suspend — until the control plane exists, and then for it.
//!
//! Every call carries a credential, scoped to tenants and roles, checked
//! before any of its work runs (the `auth` module). Every request names its
//! tenant. The tenant's id, status and settings
//! are kept in memory once looked up, and every Admin change updates them
//! as it writes them, so no call waits on anything but the node's own
//! storage (`docs/design.md` §12, *Static stability*). A suspended
//! tenant's Storefront and Writes calls are refused. The engine is synchronous — a write
//! waits for its sync — so each call runs on tokio's blocking pool and
//! never stalls the threads that move bytes. The decisions behind this are
//! in `docs/design.md` §14, *The wire protocol*.

mod audit;
mod auth;
mod convert;
mod failure;
mod quota;
mod registration;
pub mod restore;

pub use audit::{Audit, AuditEntry, Stderr};
pub use failure::error_detail;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use catalog::{
    Catalog, ImportMode, NewCredential, Request, Role, Scope, TenantId, TenantSettings,
    TenantStatus,
};
use catalog::{FacetQuery, SearchQuery};
use shapes::{
    Engine, FacetCountsShape, GetProduct, ListCategoryPage, PageParams, RelatedBlock,
    RelatedParams, SearchProducts,
};
use storage::Storage;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tonic::codegen::tokio_stream;
use tonic::transport::server::TcpIncoming;
use tonic::{Request as Call, Response, Status, Streaming};

/// The generated wire types, services and clients.
#[allow(missing_docs, clippy::all, clippy::pedantic)]
pub mod proto {
    tonic::include_proto!("commerce.v1");
}

use proto::admin_server::{Admin, AdminServer};
use proto::inspection_server::{Inspection, InspectionServer};
use proto::invalidations_server::{Invalidations, InvalidationsServer};
use proto::shapes_server::ShapesServer;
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
    /// Tenants by name, as last read or written. Tenants are never renamed
    /// or deleted, and every change to one goes through this node's Admin
    /// service, which updates its entry: an entry never goes stale.
    tenants: Mutex<HashMap<String, Known>>,
    /// The credentials, by token hash, once loaded: see [`auth`].
    credentials: auth::Credentials,
    /// Where Inspection calls are recorded: see [`audit`].
    audit: Arc<dyn Audit>,
    /// What each tenant uses of its quotas: see [`quota`].
    usages: quota::Usages,
}

/// What a call needs to know of its tenant.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Known {
    id: TenantId,
    suspended: bool,
    /// The config version of the tenant's last change: of two records of
    /// it, the later one wins.
    changed_at: u64,
    /// Its quotas; `None`: no limit.
    max_write_rate: Option<u64>,
    max_stored_bytes: Option<u64>,
}

impl<S: Storage + 'static> Service<S> {
    /// A service over `engine`, auditing to standard error.
    pub fn new(engine: Engine<S>) -> Service<S> {
        Service::audited(engine, Arc::new(Stderr))
    }

    /// A service over `engine`, recording every Inspection call in `audit`.
    pub fn audited(engine: Engine<S>, audit: Arc<dyn Audit>) -> Service<S> {
        Service(Arc::new(Inner {
            engine,
            tenants: Mutex::new(HashMap::new()),
            credentials: auth::Credentials::default(),
            audit,
            usages: quota::Usages::default(),
        }))
    }

    /// A service over a new engine on `storage`.
    pub fn on(storage: S) -> Service<S> {
        Service::new(Engine::new(Catalog::new(storage)))
    }

    /// Makes the first credential — every role, every tenant — if there is
    /// none yet: for `token` if given, otherwise for a new token, which it
    /// returns to be shown once. Does nothing if a credential exists.
    pub fn bootstrap(&self, token: Option<&str>) -> Result<Bootstrap, catalog::Error> {
        Ok(match self.0.engine.catalog().bootstrap(token)? {
            None => Bootstrap::Existing,
            Some((credential, made)) => {
                self.0.credential_made(credential);
                match made {
                    Some(token) => Bootstrap::Made(token),
                    None => Bootstrap::Given,
                }
            }
        })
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
            .add_service(InspectionServer::new(self.clone()))
            .add_service(ShapesServer::new(self.clone()))
            .add_service(AdminServer::new(self))
            // TCP_NODELAY: a gRPC answer leaves in small writes (headers,
            // then data). With Nagle's algorithm on, the second waits for
            // the client to acknowledge the first, and Linux delays that
            // acknowledgement by up to 40 ms: every call on a quiet
            // connection took 40 ms (#126). macOS's loopback hid it.
            .serve_with_incoming(TcpIncoming::from(listener).with_nodelay(Some(true)))
            .await
    }

    /// Authenticates `token`, then runs `work` for its caller, on the
    /// blocking pool. Every call goes through here: no work runs for a
    /// call without a credential.
    async fn blocking<T: Send + 'static>(
        &self,
        token: Option<String>,
        work: impl FnOnce(&Inner<S>, &auth::Caller) -> Result<T, Status> + Send + 'static,
    ) -> Result<T, Status> {
        let inner = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || {
            let caller = inner.authenticate(token.as_deref())?;
            work(&inner, &caller)
        })
        .await
        .map_err(|error| Status::internal(format!("the call did not finish: {error}")))?
    }

    /// As [`Service::blocking`], for an Inspection call: once it is
    /// decided — answered, refused, or failed — records it in the audit,
    /// with its caller if the token was known. `what` says what it asked
    /// for, read from the request before the work takes it.
    async fn inspected<T: Send + 'static>(
        &self,
        token: Option<String>,
        call: &'static str,
        tenant: String,
        what: String,
        work: impl FnOnce(&Inner<S>, &auth::Caller) -> Result<T, Status> + Send + 'static,
    ) -> Result<T, Status> {
        let inner = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || {
            let (caller, result) = match inner.authenticate(token.as_deref()) {
                Err(status) => (None, Err(status)),
                Ok(caller) => {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        work(&inner, &caller)
                    }))
                    .unwrap_or_else(|_| Err(Status::internal("the call did not finish")));
                    (Some(caller), result)
                }
            };
            let outcome = match &result {
                Ok(_) => tonic::Code::Ok,
                Err(status) => status.code(),
            };
            inner.audit.record(&AuditEntry::new(
                call,
                caller.as_ref(),
                tenant,
                what,
                outcome,
            ));
            result
        })
        .await
        .map_err(|error| Status::internal(format!("the call did not finish: {error}")))?
    }
}

impl<S: Storage> Inner<S> {
    /// What is known of the tenant named `name`: from memory, or on the
    /// first call from the node's storage.
    pub(crate) fn known(&self, name: &str) -> Result<Known, Status> {
        if let Some(&known) = lock(&self.tenants).get(name) {
            return Ok(known);
        }
        let record = self
            .engine
            .catalog()
            .tenant_record(name)
            .map_err(failure::from_catalog)?
            .ok_or_else(|| Status::not_found(format!("tenant {name:?}")))?;
        Ok(self.learn(&record))
    }

    /// Takes `record` as the tenant's current state, unless a later one is
    /// already known — a call that read the record before an Admin change
    /// must not put the old one back — and applies its answer budget.
    fn learn(&self, record: &catalog::Tenant) -> Known {
        let mut tenants = lock(&self.tenants);
        if let Some(&known) = tenants.get(&record.name)
            && known.changed_at >= record.changed_at
        {
            return known;
        }
        let known = Known {
            id: record.id,
            suspended: record.status == TenantStatus::Suspended,
            changed_at: record.changed_at,
            max_write_rate: record.settings.max_write_rate,
            max_stored_bytes: record.settings.max_stored_bytes,
        };
        // Under the lock, so budgets apply in the order records are taken.
        let budget = self.engine.budget();
        let (answers, bytes) = if known.suspended {
            (0, 0)
        } else {
            let size = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
            (
                record
                    .settings
                    .max_answers
                    .map_or(budget.answers_per_tenant, size),
                record
                    .settings
                    .max_answer_bytes
                    .map_or(budget.answer_bytes_per_tenant, size),
            )
        };
        self.engine.set_answer_budget(record.id, answers, bytes);
        tenants.insert(record.name.clone(), known);
        known
    }

    /// `settings` with the node's defaults filled in.
    fn in_effect(&self, settings: TenantSettings) -> TenantSettings {
        TenantSettings {
            max_answers: Some(
                settings
                    .max_answers
                    .unwrap_or(self.engine.budget().answers_per_tenant as u64),
            ),
            max_answer_bytes: Some(
                settings
                    .max_answer_bytes
                    .unwrap_or(self.engine.budget().answer_bytes_per_tenant as u64),
            ),
            // No node default yet: unset is no limit.
            ..settings
        }
    }

    /// Checks a write of `ops` to the tenant named `name` against its
    /// quotas, after its credential: refused at its storage quota if any
    /// operation may add data, and, for a typed write (`wait` false),
    /// refused over its write rate. For an import chunk (`wait` true) the
    /// operations are taken from the rate, and the time to wait before
    /// applying them returned.
    fn check_quotas(
        &self,
        name: &str,
        tenant: TenantId,
        ops: &[catalog::WriteOp],
        wait: bool,
    ) -> Result<std::time::Duration, Status> {
        let known = self.known(name)?;
        if let Some(quota) = known.max_stored_bytes
            && ops.iter().any(catalog::WriteOp::may_add_data)
        {
            let stored = self.stored_bytes(tenant)?;
            if stored >= quota {
                quota::with(&self.usages, tenant, |usage| usage.refused_bytes += 1);
                return Err(failure::over_quota(
                    name,
                    failure::Over::Bytes { stored, quota },
                ));
            }
        }
        let Some(rate) = known.max_write_rate else {
            return Ok(std::time::Duration::ZERO);
        };
        let cost = ops.len() as u64;
        let now = std::time::Instant::now();
        quota::with(&self.usages, tenant, |usage| {
            if wait {
                let waited = usage.bucket(rate, now).reserve(cost, now);
                usage.import_waited += waited;
                return Ok(waited);
            }
            usage
                .bucket(rate, now)
                .try_take(cost, now)
                .map_err(|wait| {
                    usage.refused_rate += 1;
                    failure::over_quota(name, failure::Over::Rate(wait))
                })?;
            Ok(std::time::Duration::ZERO)
        })
    }

    /// `tenant`'s stored bytes, measured at most a second ago.
    fn stored_bytes(&self, tenant: TenantId) -> Result<u64, Status> {
        let now = std::time::Instant::now();
        if let Some(bytes) = quota::with(&self.usages, tenant, |usage| usage.stored(now)) {
            return Ok(bytes);
        }
        let bytes = self
            .engine
            .catalog()
            .stored_bytes(tenant)
            .map_err(failure::from_catalog)?;
        quota::with(&self.usages, tenant, |usage| usage.measured(bytes, now));
        Ok(bytes)
    }

    /// What the tenant named `name` uses of its quotas.
    fn usage(&self, name: &str, tenant: TenantId) -> Result<proto::TenantUsage, Status> {
        let known = self.known(name)?;
        let stored_bytes = self.stored_bytes(tenant)?;
        let now = std::time::Instant::now();
        Ok(quota::with(&self.usages, tenant, |usage| {
            proto::TenantUsage {
                stored_bytes,
                max_stored_bytes: known.max_stored_bytes,
                max_write_rate: known.max_write_rate,
                write_tokens: known
                    .max_write_rate
                    .map_or(0, |rate| usage.bucket(rate, now).tokens(now)),
                refused_for_rate: usage.refused_rate,
                refused_for_bytes: usage.refused_bytes,
                import_waited_ms: u64::try_from(usage.import_waited.as_millis())
                    .unwrap_or(u64::MAX),
            }
        }))
    }

    /// `record` as Admin answers it, at the node's current config version.
    fn info(&self, record: &catalog::Tenant) -> Result<proto::TenantInfo, Status> {
        Ok(proto::TenantInfo {
            name: record.name.clone(),
            status: convert::tenant_status(record.status) as i32,
            settings: Some(convert::tenant_settings(record.settings)),
            in_effect: Some(convert::tenant_settings(self.in_effect(record.settings))),
            changed_at: record.changed_at,
            config_version: self.config_version()?,
        })
    }

    /// `credential` as Admin answers it, its tenants by name.
    fn credential(&self, credential: &catalog::Credential) -> Result<proto::Credential, Status> {
        let tenants = match &credential.scope {
            Scope::All => Vec::new(),
            Scope::Tenants(ids) => {
                let names: HashMap<TenantId, String> = self
                    .engine
                    .catalog()
                    .tenants()
                    .map_err(failure::from_catalog)?
                    .into_iter()
                    .map(|(name, id)| (id, name))
                    .collect();
                ids.iter()
                    .map(|id| names.get(id).cloned().unwrap_or_else(|| id.to_string()))
                    .collect()
            }
        };
        Ok(proto::Credential {
            id: credential.id.to_string(),
            name: credential.name.clone(),
            roles: credential
                .roles
                .iter()
                .map(|&role| convert::role(role) as i32)
                .collect(),
            tenants,
            all_tenants: credential.scope == Scope::All,
            created_at_unix_ms: i64::try_from(credential.created_at)
                .unwrap_or(i64::MAX)
                .saturating_mul(1000),
        })
    }

    /// The history `tenant`'s version tokens name.
    fn history(&self, tenant: TenantId) -> Result<catalog::History, Status> {
        self.engine
            .catalog()
            .history(tenant)
            .map_err(failure::from_catalog)
    }

    fn config_version(&self) -> Result<u64, Status> {
        self.engine
            .catalog()
            .config_version()
            .map_err(failure::from_catalog)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // The map is only ever inserted into whole entries.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What [`Service::bootstrap`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bootstrap {
    /// Credentials existed: nothing.
    Existing,
    /// The first admin credential is the token given.
    Given,
    /// The first admin credential is this new token, to show once.
    Made(String),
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
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            let tenant = service.tenant(caller, Role::Read, &request.tenant)?;
            let history = service.history(tenant)?;
            let at_least = convert::at_least(&request.at_least, history)?;
            let answer = service
                .engine
                .answer::<GetProduct>(tenant, &request.product, at_least)
                .map_err(failure::from_shapes)?;
            Ok(Response::new(proto::GetProductResponse {
                product: answer.output.as_ref().as_ref().map(convert::product_view),
                version: convert::version(answer.version, history),
            }))
        })
        .await
    }

    async fn list_category_page(
        &self,
        call: Call<proto::ListCategoryPageRequest>,
    ) -> Result<Response<proto::ListCategoryPageResponse>, Status> {
        let (token, request) = auth::split(call);
        let params = PageParams {
            category: request.category,
            page: request.page,
            size: request.size,
        };
        self.blocking(token, move |service, caller| {
            let tenant = service.tenant(caller, Role::Read, &request.tenant)?;
            let history = service.history(tenant)?;
            let at_least = convert::at_least(&request.at_least, history)?;
            let answer = service
                .engine
                .answer::<ListCategoryPage>(tenant, &params, at_least)
                .map_err(failure::from_shapes)?;
            Ok(Response::new(proto::ListCategoryPageResponse {
                page: answer.output.as_ref().as_ref().map(convert::category_page),
                version: convert::version(answer.version, history),
            }))
        })
        .await
    }

    async fn facet_counts(
        &self,
        call: Call<proto::FacetCountsRequest>,
    ) -> Result<Response<proto::FacetCountsResponse>, Status> {
        let (token, request) = auth::split(call);
        let query = FacetQuery {
            category: request.category,
            filters: convert::filters(request.filters)?,
            facets: convert::facets(request.facets)?,
            only_purchasable: request.only_purchasable,
        };
        self.blocking(token, move |service, caller| {
            let tenant = service.tenant(caller, Role::Read, &request.tenant)?;
            let history = service.history(tenant)?;
            let at_least = convert::at_least(&request.at_least, history)?;
            let answer = service
                .engine
                .answer::<FacetCountsShape>(tenant, &query, at_least)
                .map_err(failure::from_shapes)?;
            Ok(Response::new(proto::FacetCountsResponse {
                result: answer.output.as_ref().as_ref().map(convert::facet_counts),
                version: convert::version(answer.version, history),
            }))
        })
        .await
    }

    async fn search_products(
        &self,
        call: Call<proto::SearchProductsRequest>,
    ) -> Result<Response<proto::SearchProductsResponse>, Status> {
        let (token, request) = auth::split(call);
        let query = SearchQuery {
            text: request.text,
            category: request.category,
            filters: convert::filters(request.filters)?,
            facets: convert::facets(request.facets)?,
            only_purchasable: request.only_purchasable,
            sort: convert::sort(request.sort),
            page: request.page,
            size: request.size,
        };
        self.blocking(token, move |service, caller| {
            let tenant = service.tenant(caller, Role::Read, &request.tenant)?;
            let history = service.history(tenant)?;
            let at_least = convert::at_least(&request.at_least, history)?;
            let answer = service
                .engine
                .answer::<SearchProducts>(tenant, &query, at_least)
                .map_err(failure::from_shapes)?;
            Ok(Response::new(proto::SearchProductsResponse {
                page: answer.output.as_ref().as_ref().map(convert::search_page),
                version: convert::version(answer.version, history),
            }))
        })
        .await
    }

    async fn call(
        &self,
        call: Call<proto::CallRequest>,
    ) -> Result<Response<proto::CallResponse>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            let tenant = service.tenant(caller, Role::Read, &request.tenant)?;
            registration::call(service, tenant, request).map(Response::new)
        })
        .await
    }

    async fn related_block(
        &self,
        call: Call<proto::RelatedBlockRequest>,
    ) -> Result<Response<proto::RelatedBlockResponse>, Status> {
        let (token, request) = auth::split(call);
        let params = RelatedParams {
            product: request.product,
            limit: request.limit,
        };
        self.blocking(token, move |service, caller| {
            let tenant = service.tenant(caller, Role::Read, &request.tenant)?;
            let history = service.history(tenant)?;
            let at_least = convert::at_least(&request.at_least, history)?;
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
                version: convert::version(answer.version, history),
            }))
        })
        .await
    }
}

/// The responses of a streaming call, as a task sends them.
pub struct Responses<T>(mpsc::Receiver<Result<T, Status>>);

impl<T> tokio_stream::Stream for Responses<T> {
    type Item = Result<T, Status>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

impl<S: Storage + 'static> Service<S> {
    /// Runs one import stream to its end, sending an answer for each chunk
    /// and for the finish. A stream that ends without an ImportFinish is
    /// abandoned: what its chunks applied stays, and a replace deletes
    /// nothing.
    async fn run_import(
        &self,
        token: Option<String>,
        inbound: &mut Streaming<proto::ImportRequest>,
        out: &mpsc::Sender<Result<proto::ImportResponse, Status>>,
    ) -> Result<(), Status> {
        use proto::import_request::Message as In;
        use proto::import_response::Message as Out;

        let start = match inbound.message().await?.and_then(|first| first.message) {
            Some(In::Start(start)) => start,
            _ => {
                return Err(Status::invalid_argument(
                    "an import starts with ImportStart",
                ));
            }
        };
        let mode = match proto::ImportMode::try_from(start.mode) {
            Ok(proto::ImportMode::Merge) => ImportMode::Merge,
            Ok(proto::ImportMode::Replace) => ImportMode::Replace,
            Err(_) => return Err(Status::invalid_argument("unknown import mode")),
        };
        let name = start.tenant.clone();
        let (mut import, history) = self
            .blocking(token.clone(), move |service, caller| {
                let tenant = service.tenant(caller, Role::Import, &start.tenant)?;
                let import = service
                    .engine
                    .catalog()
                    .begin_import(tenant, &start.import_id, mode)
                    .map_err(failure::from_catalog)?;
                Ok((import, service.history(tenant)?))
            })
            .await?;
        while let Some(message) = inbound.message().await? {
            let answer = match message.message {
                Some(In::Chunk(chunk)) => {
                    let ops = convert::ops(chunk.ops)?;
                    // The chunk's operations wait their turn at the
                    // tenant's write rate, off the blocking pool.
                    let (ops, wait) = self
                        .blocking(token.clone(), {
                            let name = name.clone();
                            move |service, caller| {
                                let tenant = service.tenant(caller, Role::Import, &name)?;
                                let wait = service.check_quotas(&name, tenant, &ops, true)?;
                                Ok((ops, wait))
                            }
                        })
                        .await?;
                    tokio::time::sleep(wait).await;
                    let name = name.clone();
                    let (back, applied) = self
                        .blocking(token.clone(), move |service, caller| {
                            // A tenant suspended, or a credential revoked,
                            // halfway takes no more chunks.
                            service.tenant(caller, Role::Import, &name)?;
                            let applied = service.engine.catalog().import_chunk(&mut import, ops);
                            Ok((import, applied))
                        })
                        .await?;
                    import = back;
                    let applied = applied.map_err(failure::from_catalog)?;
                    Out::Chunk(proto::ChunkAck {
                        chunk: import.chunks(),
                        ack: Some(convert::ack(&applied.ack, history)),
                    })
                }
                Some(In::Finish(finish)) => {
                    let summary = self
                        .blocking(token.clone(), {
                            let name = name.clone();
                            move |service, caller| {
                                service.tenant(caller, Role::Import, &name)?;
                                service
                                    .engine
                                    .catalog()
                                    .finish_import(import, finish.products)
                                    .map_err(failure::from_catalog)
                            }
                        })
                        .await?;
                    let done = Out::Done(proto::ImportDone {
                        chunks: summary.chunks,
                        products: summary.products,
                        deleted: summary.deleted,
                        version: convert::version(summary.version, history),
                    });
                    let _ = out
                        .send(Ok(proto::ImportResponse {
                            message: Some(done),
                        }))
                        .await;
                    return Ok(());
                }
                Some(In::Start(_)) | None => {
                    return Err(Status::invalid_argument(
                        "an import sends ImportStart once, then chunks and a finish",
                    ));
                }
            };
            if out
                .send(Ok(proto::ImportResponse {
                    message: Some(answer),
                }))
                .await
                .is_err()
            {
                // The client went away: nothing more to answer.
                return Ok(());
            }
        }
        Ok(())
    }
}

#[tonic::async_trait]
impl<S: Storage + 'static> Writes for Service<S> {
    type ImportStream = Responses<proto::ImportResponse>;

    async fn import(
        &self,
        call: Call<Streaming<proto::ImportRequest>>,
    ) -> Result<Response<Self::ImportStream>, Status> {
        let (token, mut inbound) = auth::split(call);
        // A few acks may wait for a slow reader; past that, applying waits.
        let (out, responses) = mpsc::channel(4);
        let service = self.clone();
        tokio::spawn(async move {
            if let Err(status) = service.run_import(token, &mut inbound, &out).await {
                let _ = out.send(Err(status)).await;
            }
        });
        Ok(Response::new(Responses(responses)))
    }

    async fn apply(&self, call: Call<proto::ApplyRequest>) -> Result<Response<proto::Ack>, Status> {
        // Write-to-visible starts here: the wait for a blocking thread and
        // for the tenant's write lock is part of what a client feels.
        let received = std::time::Instant::now();
        let (token, request) = auth::split(call);
        let ops = convert::ops(request.ops)?;
        self.blocking(token, move |service, caller| {
            let tenant = service.tenant(caller, Role::Write, &request.tenant)?;
            service.check_quotas(&request.tenant, tenant, &ops, false)?;
            let ack = service
                .engine
                .apply_received(
                    tenant,
                    &Request {
                        idempotency_key: request.idempotency_key,
                        ops,
                    },
                    received,
                )
                .map_err(failure::from_shapes)?;
            Ok(Response::new(convert::ack(&ack, service.history(tenant)?)))
        })
        .await
    }
}

#[tonic::async_trait]
impl<S: Storage + 'static> Invalidations for Service<S> {
    type SubscribeStream = tokio_stream::Empty<Result<proto::Invalidation, Status>>;

    async fn subscribe(
        &self,
        call: Call<proto::SubscribeRequest>,
    ) -> Result<Response<Self::SubscribeStream>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            service.tenant(caller, Role::Read, &request.tenant)?;
            Err(Status::unimplemented(
                "the invalidation stream is defined but not served yet",
            ))
        })
        .await
    }
}

#[tonic::async_trait]
impl<S: Storage + 'static> Admin for Service<S> {
    async fn create_tenant(
        &self,
        call: Call<proto::CreateTenantRequest>,
    ) -> Result<Response<proto::CreateTenantResponse>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            service.over_all(caller, Role::Admin)?;
            service
                .engine
                .catalog()
                .create_tenant(&request.name)
                .map_err(failure::from_catalog)?;
            Ok(Response::new(proto::CreateTenantResponse {
                config_version: service.config_version()?,
            }))
        })
        .await
    }

    async fn get_tenant(
        &self,
        call: Call<proto::GetTenantRequest>,
    ) -> Result<Response<proto::TenantInfo>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            service.managed(caller, Role::Admin, &request.name)?;
            let name = request.name;
            let record = service
                .engine
                .catalog()
                .tenant_record(&name)
                .map_err(failure::from_catalog)?
                .ok_or_else(|| Status::not_found(format!("tenant {name:?}")))?;
            service.learn(&record);
            Ok(Response::new(service.info(&record)?))
        })
        .await
    }

    async fn set_tenant_settings(
        &self,
        call: Call<proto::SetTenantSettingsRequest>,
    ) -> Result<Response<proto::TenantInfo>, Status> {
        let (token, request) = auth::split(call);
        let settings = convert::from_tenant_settings(request.settings);
        self.blocking(token, move |service, caller| {
            service.managed(caller, Role::Admin, &request.name)?;
            let record = service
                .engine
                .catalog()
                .set_tenant_settings(&request.name, settings)
                .map_err(failure::from_catalog)?;
            service.learn(&record);
            Ok(Response::new(service.info(&record)?))
        })
        .await
    }

    async fn set_tenant_status(
        &self,
        call: Call<proto::SetTenantStatusRequest>,
    ) -> Result<Response<proto::TenantInfo>, Status> {
        let (token, request) = auth::split(call);
        let status = convert::from_tenant_status(request.status)?;
        self.blocking(token, move |service, caller| {
            service.managed(caller, Role::Admin, &request.name)?;
            let record = service
                .engine
                .catalog()
                .set_tenant_status(&request.name, status)
                .map_err(failure::from_catalog)?;
            service.learn(&record);
            Ok(Response::new(service.info(&record)?))
        })
        .await
    }

    async fn create_credential(
        &self,
        call: Call<proto::CreateCredentialRequest>,
    ) -> Result<Response<proto::CreateCredentialResponse>, Status> {
        let (token, request) = auth::split(call);
        let roles = convert::roles(&request.roles)?;
        self.blocking(token, move |service, caller| {
            service.over_all(caller, Role::Admin)?;
            let catalog = service.engine.catalog();
            let scope = if request.all_tenants {
                Scope::All
            } else {
                let mut tenants = std::collections::BTreeSet::new();
                for name in &request.tenants {
                    tenants.insert(service.known(name)?.id);
                }
                Scope::Tenants(tenants)
            };
            let (credential, token) = catalog
                .create_credential(&NewCredential {
                    name: request.name,
                    roles,
                    scope,
                })
                .map_err(failure::from_catalog)?;
            let wire = service.credential(&credential)?;
            service.credential_made(credential);
            Ok(Response::new(proto::CreateCredentialResponse {
                credential: Some(wire),
                token,
            }))
        })
        .await
    }

    async fn list_credentials(
        &self,
        call: Call<proto::ListCredentialsRequest>,
    ) -> Result<Response<proto::ListCredentialsResponse>, Status> {
        let (token, _) = auth::split(call);
        self.blocking(token, move |service, caller| {
            service.over_all(caller, Role::Admin)?;
            let credentials = service
                .engine
                .catalog()
                .credentials()
                .map_err(failure::from_catalog)?;
            Ok(Response::new(proto::ListCredentialsResponse {
                credentials: credentials
                    .iter()
                    .map(|credential| service.credential(credential))
                    .collect::<Result<_, _>>()?,
            }))
        })
        .await
    }

    async fn revoke_credential(
        &self,
        call: Call<proto::RevokeCredentialRequest>,
    ) -> Result<Response<proto::Credential>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            service.over_all(caller, Role::Admin)?;
            let id = request
                .id
                .parse()
                .map_err(|_| Status::not_found(format!("credential {:?}", request.id)))?;
            let revoked = service
                .engine
                .catalog()
                .revoke_credential(id)
                .map_err(failure::from_catalog)?;
            service.credential_revoked(&revoked);
            Ok(Response::new(service.credential(&revoked)?))
        })
        .await
    }
}

#[tonic::async_trait]
impl<S: Storage + 'static> Inspection for Service<S> {
    async fn list_tenants(
        &self,
        call: Call<proto::ListTenantsRequest>,
    ) -> Result<Response<proto::ListTenantsResponse>, Status> {
        let (token, _) = auth::split(call);
        self.inspected(
            token,
            "list_tenants",
            String::new(),
            String::new(),
            |service, caller| {
                if !caller.credential().has(Role::Inspect) {
                    return Err(Status::permission_denied(format!(
                        "credential {:?} may not inspect",
                        caller.credential().name
                    )));
                }
                let tenants = service
                    .engine
                    .catalog()
                    .tenants()
                    .map_err(failure::from_catalog)?;
                Ok(Response::new(proto::ListTenantsResponse {
                    names: tenants
                        .into_iter()
                        .filter(|&(_, id)| Inner::<S>::covers(caller, id))
                        .map(|(name, _)| name)
                        .collect(),
                }))
            },
        )
        .await
    }

    async fn list_records(
        &self,
        call: Call<proto::ListRecordsRequest>,
    ) -> Result<Response<proto::ListRecordsResponse>, Status> {
        let (token, request) = auth::split(call);
        let kind = convert::record_kind(request.kind)?;
        let limit = request.limit.clamp(1, catalog::MAX_RECORDS_PAGE as u32) as usize;
        let what = format!("kind={kind:?} after={:?}", request.after);
        self.inspected(
            token,
            "list_records",
            request.tenant.clone(),
            what,
            move |service, caller| {
                let tenant = service.managed(caller, Role::Inspect, &request.tenant)?;
                let after = (!request.after.is_empty()).then_some(request.after.as_str());
                let records = service
                    .engine
                    .catalog()
                    .read(tenant)
                    .and_then(|reader| reader.records(kind, after, limit))
                    .map_err(failure::from_catalog)?;
                let next = if records.len() == limit {
                    records.last().map(|r| r.id.clone()).unwrap_or_default()
                } else {
                    String::new()
                };
                Ok(Response::new(proto::ListRecordsResponse {
                    records: records
                        .into_iter()
                        .map(|r| proto::RecordSummary {
                            id: r.id,
                            label: r.label,
                            detail: r.detail,
                        })
                        .collect(),
                    next,
                }))
            },
        )
        .await
    }

    async fn get_record(
        &self,
        call: Call<proto::GetRecordRequest>,
    ) -> Result<Response<proto::GetRecordResponse>, Status> {
        let (token, request) = auth::split(call);
        let kind = convert::record_kind(request.kind)?;
        let what = format!("kind={kind:?} id={:?}", request.id);
        self.inspected(
            token,
            "get_record",
            request.tenant.clone(),
            what,
            move |service, caller| {
                let tenant = service.managed(caller, Role::Inspect, &request.tenant)?;
                let reader = service
                    .engine
                    .catalog()
                    .read(tenant)
                    .map_err(failure::from_catalog)?;
                let entries = reader
                    .raw(kind, &request.id)
                    .map_err(failure::from_catalog)?
                    .ok_or_else(|| Status::not_found(format!("{kind:?} {:?}", request.id)))?;
                // From the same snapshot as the keys.
                let record = match kind {
                    catalog::RecordKind::Product => reader
                        .product(&request.id)
                        .map(|r| r.map(convert::Record::Product)),
                    catalog::RecordKind::Category => reader
                        .category(&request.id)
                        .map(|r| r.map(convert::Record::Category)),
                    catalog::RecordKind::Attribute => reader
                        .attribute(&request.id)
                        .map(|r| r.map(convert::Record::Attribute)),
                }
                .map_err(failure::from_catalog)?;
                Ok(Response::new(proto::GetRecordResponse {
                    record: record.map(convert::record),
                    entries: entries
                        .into_iter()
                        .map(|e| proto::RawEntry {
                            key: e.key,
                            key_bytes: e.key_bytes,
                            value: e.value,
                            value_size: u32::try_from(e.value_size).unwrap_or(u32::MAX),
                        })
                        .collect(),
                }))
            },
        )
        .await
    }

    async fn explain_answer(
        &self,
        call: Call<proto::ExplainAnswerRequest>,
    ) -> Result<Response<proto::Explanation>, Status> {
        use proto::explain_answer_request::Shape as Asked;
        let (token, request) = auth::split(call);
        let shape = request
            .shape
            .ok_or_else(|| Status::invalid_argument("no shape to explain"))?;
        let what = format!("{shape:?}");
        self.inspected(
            token,
            "explain_answer",
            request.tenant.clone(),
            what,
            move |service, caller| {
                let tenant = service.managed(caller, Role::Inspect, &request.tenant)?;
                let engine = &service.engine;
                let explanation = match shape {
                    Asked::GetProduct(r) => engine.explain::<GetProduct>(tenant, &r.product),
                    Asked::ListCategoryPage(r) => engine.explain::<ListCategoryPage>(
                        tenant,
                        &PageParams {
                            category: r.category,
                            page: r.page,
                            size: r.size,
                        },
                    ),
                    Asked::RelatedBlock(r) => engine.explain::<RelatedBlock>(
                        tenant,
                        &RelatedParams {
                            product: r.product,
                            limit: r.limit,
                        },
                    ),
                }
                .map_err(failure::from_shapes)?;
                Ok(Response::new(proto::Explanation {
                    kept: explanation.kept,
                    version: convert::version(explanation.version, service.history(tenant)?),
                    tags: explanation.tags.iter().map(convert::tag).collect(),
                }))
            },
        )
        .await
    }

    async fn recent_closures(
        &self,
        call: Call<proto::RecentClosuresRequest>,
    ) -> Result<Response<proto::RecentClosuresResponse>, Status> {
        let (token, request) = auth::split(call);
        let what = format!("limit={}", request.limit);
        self.inspected(
            token,
            "recent_closures",
            request.tenant.clone(),
            what,
            move |service, caller| {
                let tenant = service.managed(caller, Role::Inspect, &request.tenant)?;
                let history = service.history(tenant)?;
                let limit = match request.limit {
                    0 => shapes::RECENT_CLOSURES,
                    limit => limit as usize,
                };
                Ok(Response::new(proto::RecentClosuresResponse {
                    closures: service
                        .engine
                        .recent_closures(tenant, limit)
                        .iter()
                        .map(|closure| convert::closure(closure, history))
                        .collect(),
                }))
            },
        )
        .await
    }

    async fn get_stats(
        &self,
        call: Call<proto::GetStatsRequest>,
    ) -> Result<Response<proto::EngineStats>, Status> {
        let (token, request) = auth::split(call);
        self.inspected(
            token,
            "get_stats",
            request.tenant.clone(),
            String::new(),
            move |service, caller| {
                // The engine's own counters add up every tenant's work: only a
                // credential over every tenant sees them. A narrower one gets
                // its tenant's share alone.
                let everything = service.over_all(caller, Role::Inspect);
                let tenant = match request.tenant.as_str() {
                    "" => {
                        everything.clone()?;
                        None
                    }
                    name => {
                        let tenant = service.managed(caller, Role::Inspect, name)?;
                        Some((
                            service.engine.tenant_stats(tenant),
                            service.usage(name, tenant)?,
                        ))
                    }
                };
                if everything.is_err() {
                    return Ok(Response::new(convert::stats(
                        &shapes::Stats::default(),
                        tenant,
                        0,
                    )));
                }
                let mut stats =
                    convert::stats(&service.engine.stats(), tenant, service.config_version()?);
                stats.answer_bytes_cap = service.engine.budget().answer_bytes_total as u64;
                Ok(Response::new(stats))
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::MemoryStorage;

    #[test]
    fn an_older_record_does_not_replace_a_newer_one() {
        let service = Service::on(MemoryStorage::new());
        let inner = &service.0;
        let catalog = inner.engine.catalog();
        catalog.create_tenant("acme").unwrap();
        // A call reads the record, then an Admin change lands before the
        // call takes what it read.
        let read = catalog.tenant_record("acme").unwrap().unwrap();
        let suspended = catalog
            .set_tenant_status("acme", TenantStatus::Suspended)
            .unwrap();
        inner.learn(&suspended);
        inner.learn(&read);
        assert!(inner.known("acme").unwrap().suspended);
        assert_eq!(inner.engine.tenant_stats(read.id).budget, 0);
    }
}
