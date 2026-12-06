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
//!   engine statistics. Every call is logged to standard error.
//! - **Admin**: tenants and their settings — create, read, change,
//!   suspend — until the control plane exists, and then for it.
//!
//! Every request names its tenant. The tenant's id, status and settings
//! are kept in memory once looked up, and every Admin change updates them
//! as it writes them, so no call waits on anything but the node's own
//! storage (`docs/design.md` §12, *Static stability*). A suspended
//! tenant's Storefront and Writes calls are refused. The engine is synchronous — a write
//! waits for its sync — so each call runs on tokio's blocking pool and
//! never stalls the threads that move bytes. The decisions behind this are
//! in `docs/design.md` §14, *The wire protocol*.

mod convert;
mod failure;

pub use failure::error_detail;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use catalog::{Catalog, ImportMode, Request, TenantId, TenantSettings, TenantStatus};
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
}

/// What a call needs to know of its tenant.
#[derive(Debug, Clone, Copy)]
struct Known {
    id: TenantId,
    suspended: bool,
    /// The config version of the tenant's last change: of two records of
    /// it, the later one wins.
    changed_at: u64,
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
            .add_service(InspectionServer::new(self.clone()))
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
    /// The id of the tenant named `name`, for a Storefront or Writes call:
    /// refused if the tenant is suspended.
    fn tenant(&self, name: &str) -> Result<TenantId, Status> {
        let known = self.known(name)?;
        if known.suspended {
            return Err(failure::suspended(name));
        }
        Ok(known.id)
    }

    /// The id of the tenant named `name`, whatever its status: for
    /// Inspection, which must be able to look at a suspended tenant.
    fn any_tenant(&self, name: &str) -> Result<TenantId, Status> {
        Ok(self.known(name)?.id)
    }

    /// What is known of the tenant named `name`: from memory, or on the
    /// first call from the node's storage.
    fn known(&self, name: &str) -> Result<Known, Status> {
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
        };
        // Under the lock, so budgets apply in the order records are taken.
        let answers = match record.settings.max_answers {
            _ if known.suspended => 0,
            Some(n) => usize::try_from(n).unwrap_or(usize::MAX),
            None => self.engine.budget().answers_per_tenant,
        };
        self.engine.set_answer_budget(record.id, answers);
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
        }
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
        self.blocking(move |service| {
            let tenant = service.tenant(&request.tenant)?;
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
        let request = call.into_inner();
        let params = PageParams {
            category: request.category,
            page: request.page,
            size: request.size,
        };
        self.blocking(move |service| {
            let tenant = service.tenant(&request.tenant)?;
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
        let request = call.into_inner();
        let query = FacetQuery {
            category: request.category,
            filters: convert::filters(request.filters)?,
            facets: convert::facets(request.facets)?,
            only_purchasable: request.only_purchasable,
        };
        self.blocking(move |service| {
            let tenant = service.tenant(&request.tenant)?;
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
        let request = call.into_inner();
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
        self.blocking(move |service| {
            let tenant = service.tenant(&request.tenant)?;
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

    async fn related_block(
        &self,
        call: Call<proto::RelatedBlockRequest>,
    ) -> Result<Response<proto::RelatedBlockResponse>, Status> {
        let request = call.into_inner();
        let params = RelatedParams {
            product: request.product,
            limit: request.limit,
        };
        self.blocking(move |service| {
            let tenant = service.tenant(&request.tenant)?;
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
            .blocking(move |service| {
                let tenant = service.tenant(&start.tenant)?;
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
                    let name = name.clone();
                    let (back, applied) = self
                        .blocking(move |service| {
                            // A tenant suspended halfway takes no more chunks.
                            service.tenant(&name)?;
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
                        .blocking(move |service| {
                            service
                                .engine
                                .catalog()
                                .finish_import(import, finish.products)
                                .map_err(failure::from_catalog)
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
        let mut inbound = call.into_inner();
        // A few acks may wait for a slow reader; past that, applying waits.
        let (out, responses) = mpsc::channel(4);
        let service = self.clone();
        tokio::spawn(async move {
            if let Err(status) = service.run_import(&mut inbound, &out).await {
                let _ = out.send(Err(status)).await;
            }
        });
        Ok(Response::new(Responses(responses)))
    }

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
            let catalog = service.engine.catalog();
            catalog
                .create_tenant(&name)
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
        let name = call.into_inner().name;
        self.blocking(move |service| {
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
        let request = call.into_inner();
        let settings = convert::from_tenant_settings(request.settings);
        self.blocking(move |service| {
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
        let request = call.into_inner();
        let status = convert::from_tenant_status(request.status)?;
        self.blocking(move |service| {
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
}

/// Logs an inspection call: who read what. A line on standard error until
/// there are credentials to name the caller.
fn audit(call: &str, tenant: &str, what: impl std::fmt::Display) {
    eprintln!("commerce-db: inspect {call} tenant={tenant:?} {what}");
}

#[tonic::async_trait]
impl<S: Storage + 'static> Inspection for Service<S> {
    async fn list_tenants(
        &self,
        _call: Call<proto::ListTenantsRequest>,
    ) -> Result<Response<proto::ListTenantsResponse>, Status> {
        audit("list_tenants", "", "");
        self.blocking(|service| {
            let tenants = service
                .engine
                .catalog()
                .tenants()
                .map_err(failure::from_catalog)?;
            Ok(Response::new(proto::ListTenantsResponse {
                names: tenants.into_iter().map(|(name, _)| name).collect(),
            }))
        })
        .await
    }

    async fn list_records(
        &self,
        call: Call<proto::ListRecordsRequest>,
    ) -> Result<Response<proto::ListRecordsResponse>, Status> {
        let request = call.into_inner();
        let kind = convert::record_kind(request.kind)?;
        let limit = request.limit.clamp(1, catalog::MAX_RECORDS_PAGE as u32) as usize;
        audit(
            "list_records",
            &request.tenant,
            format_args!("kind={kind:?} after={:?}", request.after),
        );
        self.blocking(move |service| {
            let tenant = service.any_tenant(&request.tenant)?;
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
        })
        .await
    }

    async fn get_record(
        &self,
        call: Call<proto::GetRecordRequest>,
    ) -> Result<Response<proto::GetRecordResponse>, Status> {
        let request = call.into_inner();
        let kind = convert::record_kind(request.kind)?;
        audit(
            "get_record",
            &request.tenant,
            format_args!("kind={kind:?} id={:?}", request.id),
        );
        self.blocking(move |service| {
            let tenant = service.any_tenant(&request.tenant)?;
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
        })
        .await
    }

    async fn explain_answer(
        &self,
        call: Call<proto::ExplainAnswerRequest>,
    ) -> Result<Response<proto::Explanation>, Status> {
        use proto::explain_answer_request::Shape as Asked;
        let request = call.into_inner();
        let shape = request
            .shape
            .ok_or_else(|| Status::invalid_argument("no shape to explain"))?;
        audit("explain_answer", &request.tenant, format_args!("{shape:?}"));
        self.blocking(move |service| {
            let tenant = service.any_tenant(&request.tenant)?;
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
        })
        .await
    }

    async fn recent_closures(
        &self,
        call: Call<proto::RecentClosuresRequest>,
    ) -> Result<Response<proto::RecentClosuresResponse>, Status> {
        let request = call.into_inner();
        audit(
            "recent_closures",
            &request.tenant,
            format_args!("limit={}", request.limit),
        );
        self.blocking(move |service| {
            let tenant = service.any_tenant(&request.tenant)?;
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
        })
        .await
    }

    async fn get_stats(
        &self,
        call: Call<proto::GetStatsRequest>,
    ) -> Result<Response<proto::EngineStats>, Status> {
        let request = call.into_inner();
        audit("get_stats", &request.tenant, "");
        self.blocking(move |service| {
            let tenant = match request.tenant.as_str() {
                "" => None,
                name => Some(service.engine.tenant_stats(service.any_tenant(name)?)),
            };
            Ok(Response::new(convert::stats(
                &service.engine.stats(),
                tenant,
                service.config_version()?,
            )))
        })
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
