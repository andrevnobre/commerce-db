//! This engine through its gRPC server: loaded through `Import`, read and
//! written through the storefront and write calls, as a storefront would.

use std::time::{SystemTime, UNIX_EPOCH};

use probe::{Band, Surface};
use server::proto;
use server::proto::admin_client::AdminClient;
use server::proto::storefront_client::StorefrontClient;
use server::proto::writes_client::WritesClient;
use stack::file::Line;
use tokio::runtime::Runtime;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::Interceptor;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::{Channel, Endpoint};

use crate::{Error, Result};

/// Operations per import chunk.
const CHUNK: usize = 500;

/// Sends a bearer token with every call.
#[derive(Clone)]
pub struct Bearer(MetadataValue<Ascii>);

impl Interceptor for Bearer {
    fn call(&mut self, mut call: tonic::Request<()>) -> Result<tonic::Request<()>, tonic::Status> {
        call.metadata_mut().insert("authorization", self.0.clone());
        Ok(call)
    }
}

/// A channel that sends the credential with every call.
pub type Authed = InterceptedService<Channel, Bearer>;

/// Where the server is and how to talk to it.
#[derive(Debug, Clone)]
pub struct Server {
    /// Its URL, such as `http://127.0.0.1:50051`.
    pub endpoint: String,
    /// A credential's token with the roles the calls need: admin to
    /// create the tenant, import and write and read on it.
    pub token: String,
    /// The tenant holding the probe's catalog.
    pub tenant: String,
}

/// Clients of the engine's services that send the server's credential.
pub struct Clients {
    /// The storefront's reads.
    pub storefront: StorefrontClient<Authed>,
    /// Writes and imports.
    pub writes: WritesClient<Authed>,
    /// Tenants.
    pub admin: AdminClient<Authed>,
}

impl Clients {
    /// Connects to `server`.
    pub async fn connect(server: &Server) -> Result<Clients> {
        let channel = Endpoint::from_shared(server.endpoint.clone())
            .map_err(|e| Error::Other(format!("{}: {e}", server.endpoint)))?
            .tcp_nodelay(true)
            .connect()
            .await?;
        let bearer = Bearer(
            format!("Bearer {}", server.token)
                .parse()
                .map_err(|_| Error::Other("the token is not valid in a header".into()))?,
        );
        Ok(Clients {
            storefront: StorefrontClient::with_interceptor(channel.clone(), bearer.clone()),
            writes: WritesClient::with_interceptor(channel.clone(), bearer.clone()),
            admin: AdminClient::with_interceptor(channel, bearer),
        })
    }
}

/// What a load did.
#[derive(Debug, Clone, Copy)]
pub struct Loaded {
    /// Products imported.
    pub products: u64,
    /// Import chunks.
    pub chunks: u64,
}

/// Lets the tenant keep up to `answers` answers taking up to `bytes`, as a
/// provider sizes a tenant's cache: the node's defaults (10,000 answers,
/// 64 MiB) are for many small tenants on one node.
pub async fn keep_answers(server: &Server, answers: u64, bytes: u64) -> Result<()> {
    let mut clients = Clients::connect(server).await?;
    clients
        .admin
        .set_tenant_settings(proto::SetTenantSettingsRequest {
            name: server.tenant.clone(),
            settings: Some(proto::TenantSettings {
                max_answers: Some(answers),
                max_answer_bytes: Some(bytes),
                ..Default::default()
            }),
        })
        .await?;
    Ok(())
}

/// Creates the tenant and loads `lines` into it: the schema through
/// `Apply`, the catalog through one `Import`.
pub async fn load(server: &Server, lines: &[Line]) -> Result<Loaded> {
    use proto::import_request::Message;
    let mut clients = Clients::connect(server).await?;
    let ops = crate::catalog::ops(lines)?;
    clients
        .admin
        .create_tenant(proto::CreateTenantRequest {
            name: server.tenant.clone(),
        })
        .await?;
    for (n, chunk) in ops.schema.chunks(CHUNK).enumerate() {
        clients
            .writes
            .apply(proto::ApplyRequest {
                tenant: server.tenant.clone(),
                idempotency_key: format!("schema-{n}"),
                ops: chunk.to_vec(),
            })
            .await?;
    }
    let mut messages = vec![proto::ImportRequest {
        message: Some(Message::Start(proto::ImportStart {
            tenant: server.tenant.clone(),
            import_id: "catalog".into(),
            mode: proto::ImportMode::Merge.into(),
        })),
    }];
    messages.extend(ops.catalog.chunks(CHUNK).map(|chunk| proto::ImportRequest {
        message: Some(Message::Chunk(proto::ImportChunk {
            ops: chunk.to_vec(),
        })),
    }));
    messages.push(proto::ImportRequest {
        message: Some(Message::Finish(proto::ImportFinish { products: None })),
    });
    let mut responses = clients
        .writes
        .import(tonic::codegen::tokio_stream::iter(messages))
        .await?
        .into_inner();
    while let Some(response) = responses.message().await? {
        if let Some(proto::import_response::Message::Done(done)) = response.message {
            return Ok(Loaded {
                products: ops.products,
                chunks: done.chunks,
            });
        }
    }
    Err(Error::Other("the import ended without finishing".into()))
}

/// This engine through its gRPC server, as a [`probe::Target`]. Calls
/// block on a runtime of its own, so the probe's threads can call it.
pub struct Grpc {
    runtime: Runtime,
    /// How long a call may take, in a run with a fault.
    deadline: Option<std::time::Duration>,
    storefront: StorefrontClient<Authed>,
    writes: WritesClient<Authed>,
    tenant: String,
    per_category: usize,
    products: usize,
    /// Makes idempotency keys unique to this run.
    run: u128,
}

impl Grpc {
    /// Connects to `server`, whose tenant holds the probe's catalog for
    /// `config`.
    pub fn connect(server: &Server, config: &probe::Config) -> Result<Grpc> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::Other(e.to_string()))?;
        let clients = runtime.block_on(Clients::connect(server))?;
        Ok(Grpc {
            runtime,
            deadline: config.fault.as_ref().map(|_| probe::DEADLINE),
            storefront: clients.storefront,
            writes: clients.writes,
            tenant: server.tenant.clone(),
            per_category: config.per_category,
            products: config.products,
            run: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        })
    }

    fn missing(surface: Surface, p: usize, what: &str) -> probe::Error {
        probe::Error::Missing(format!(
            "{} has no {what} for {}",
            surface.name(),
            probe::product(p)
        ))
    }

    fn card_price(surface: Surface, p: usize, cards: &[proto::ProductCard]) -> probe::Result<u64> {
        let id = probe::product(p);
        let card = cards
            .iter()
            .find(|card| card.id == id)
            .ok_or_else(|| Self::missing(surface, p, "card"))?;
        card.price_from
            .as_ref()
            .map(|price| price.amount_minor)
            .ok_or_else(|| Self::missing(surface, p, "price"))
    }
}

fn status(status: tonic::Status) -> probe::Error {
    Error::from(status).into()
}

impl probe::Target for Grpc {
    fn name(&self) -> String {
        "this engine, over gRPC".into()
    }

    fn set_price(&self, write: usize, p: usize, price: u64) -> probe::Result<()> {
        use proto::write_op::Op;
        let mut writes = self.writes.clone();
        let request = proto::ApplyRequest {
            tenant: self.tenant.clone(),
            idempotency_key: format!("w{write}-{}", self.run),
            ops: vec![proto::WriteOp {
                op: Some(Op::SetPrice(proto::SetPrice {
                    sku: probe::sku(p),
                    price: Some(proto::Price {
                        amount_minor: price,
                        currency: "BRL".into(),
                    }),
                })),
            }],
        };
        crate::call(&self.runtime, self.deadline, writes.apply(request), status)?;
        Ok(())
    }

    fn price(&self, surface: Surface, p: usize) -> probe::Result<u64> {
        let mut storefront = self.storefront.clone();
        let tenant = self.tenant.clone();
        match surface {
            Surface::Page => {
                let request = proto::GetProductRequest {
                    tenant,
                    product: probe::product(p),
                    at_least: Vec::new(),
                };
                let response = crate::call(
                    &self.runtime,
                    self.deadline,
                    storefront.get_product(request),
                    status,
                )?
                .into_inner();
                response
                    .product
                    .and_then(|product| product.price_from)
                    .map(|price| price.amount_minor)
                    .ok_or_else(|| Self::missing(surface, p, "price"))
            }
            Surface::Listing => {
                let request = proto::ListCategoryPageRequest {
                    tenant,
                    category: probe::category_of(p, self.per_category),
                    page: 0,
                    size: self.per_category as u32,
                    at_least: Vec::new(),
                };
                let response = crate::call(
                    &self.runtime,
                    self.deadline,
                    storefront.list_category_page(request),
                    status,
                )?
                .into_inner();
                let page = response
                    .page
                    .ok_or_else(|| Self::missing(surface, p, "listing"))?;
                Self::card_price(surface, p, &page.products)
            }
            Surface::Related => {
                let request = proto::RelatedBlockRequest {
                    tenant,
                    product: probe::product(probe::shown_by(p, self.products)),
                    limit: 1,
                    at_least: Vec::new(),
                };
                let response = crate::call(
                    &self.runtime,
                    self.deadline,
                    storefront.related_block(request),
                    status,
                )?
                .into_inner();
                let related = response
                    .related
                    .ok_or_else(|| Self::missing(surface, p, "block"))?;
                Self::card_price(surface, p, &related.products)
            }
            Surface::Facets | Surface::Search => Err(probe::Error::Config(format!(
                "no price call for {}",
                surface.name()
            ))),
        }
    }

    fn search(&self, p: usize, min: u64) -> probe::Result<Option<u64>> {
        let mut storefront = self.storefront.clone();
        let request = proto::SearchProductsRequest {
            tenant: self.tenant.clone(),
            text: format!("{} ", probe::product(p)),
            category: None,
            filters: vec![proto::Filter {
                filter: Some(proto::filter::Filter::Price(proto::PriceRange {
                    currency: "BRL".into(),
                    min: Some(min),
                    max: None,
                })),
            }],
            facets: Vec::new(),
            only_purchasable: false,
            sort: Some(proto::Sort {
                sort: Some(proto::sort::Sort::Newest(proto::Newest {})),
            }),
            page: 0,
            size: 1,
            at_least: Vec::new(),
        };
        let response = crate::call(
            &self.runtime,
            self.deadline,
            storefront.search_products(request),
            status,
        )?
        .into_inner();
        let page = response
            .page
            .ok_or_else(|| Self::missing(Surface::Search, p, "page"))?;
        match page.products.first() {
            None => Ok(None),
            Some(_) => Self::card_price(Surface::Search, p, &page.products).map(Some),
        }
    }

    fn facet_band(&self, p: usize, boundaries: &[u64]) -> probe::Result<Band> {
        let mut storefront = self.storefront.clone();
        let n = i64::try_from(p).expect("a product number");
        let request = proto::FacetCountsRequest {
            tenant: self.tenant.clone(),
            category: probe::category_of(p, self.per_category),
            filters: vec![proto::Filter {
                filter: Some(proto::filter::Filter::Integer(proto::IntegerRange {
                    attribute: "n".into(),
                    min: Some(n),
                    max: Some(n),
                })),
            }],
            facets: vec![proto::Facet {
                facet: Some(proto::facet::Facet::Price(proto::PriceBands {
                    currency: "BRL".into(),
                    boundaries: boundaries.to_vec(),
                })),
            }],
            only_purchasable: false,
            at_least: Vec::new(),
        };
        let response = crate::call(
            &self.runtime,
            self.deadline,
            storefront.facet_counts(request),
            status,
        )?
        .into_inner();
        let result = response
            .result
            .ok_or_else(|| Self::missing(Surface::Facets, p, "counts"))?;
        let counts = result
            .facets
            .first()
            .ok_or_else(|| Self::missing(Surface::Facets, p, "facet"))?;
        let Some(count) = counts.counts.iter().find(|count| count.products == 1) else {
            return Ok(Band::None);
        };
        match &count.value {
            Some(proto::facet_count::Value::Price(band)) => Ok(match band.min {
                None => Band::Below,
                Some(min) => Band::From(min),
            }),
            _ => Err(Self::missing(Surface::Facets, p, "price band")),
        }
    }
}
