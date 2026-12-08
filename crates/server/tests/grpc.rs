//! The server end to end: generated clients against a server on a free
//! port.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use server::proto::admin_client::AdminClient;
use server::proto::inspection_client::InspectionClient;
use server::proto::invalidations_client::InvalidationsClient;
use server::proto::shapes_client::ShapesClient;
use server::proto::storefront_client::StorefrontClient;
use server::proto::writes_client::WritesClient;
use server::proto::{self, write_op::Op};
use server::{Audit, AuditEntry, Service, bind};
use storage::MemoryStorage;
use tonic::Code;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::Interceptor;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::Channel;

/// The token of the first admin credential of every server started here.
const ADMIN: &str = "admin-token-for-the-grpc-tests-0123456789";

/// Sends a bearer token with every call, if it has one.
#[derive(Clone)]
struct Bearer(Option<MetadataValue<Ascii>>);

impl Interceptor for Bearer {
    fn call(&mut self, mut call: tonic::Request<()>) -> Result<tonic::Request<()>, tonic::Status> {
        if let Some(value) = &self.0 {
            call.metadata_mut().insert("authorization", value.clone());
        }
        Ok(call)
    }
}

type Authed = InterceptedService<Channel, Bearer>;

struct Clients {
    channel: Channel,
    storefront: StorefrontClient<Authed>,
    writes: WritesClient<Authed>,
    admin: AdminClient<Authed>,
    invalidations: InvalidationsClient<Authed>,
    inspection: InspectionClient<Authed>,
    shapes: ShapesClient<Authed>,
}

impl Clients {
    /// Clients on `channel` that send `token`.
    fn on(channel: Channel, token: &str) -> Clients {
        Clients::with(channel, Some(token))
    }

    /// Clients on `channel` that send `token`, or no credential.
    fn with(channel: Channel, token: Option<&str>) -> Clients {
        let bearer = Bearer(token.map(|token| format!("Bearer {token}").parse().unwrap()));
        Clients {
            channel: channel.clone(),
            storefront: StorefrontClient::with_interceptor(channel.clone(), bearer.clone()),
            writes: WritesClient::with_interceptor(channel.clone(), bearer.clone()),
            admin: AdminClient::with_interceptor(channel.clone(), bearer.clone()),
            invalidations: InvalidationsClient::with_interceptor(channel.clone(), bearer.clone()),
            inspection: InspectionClient::with_interceptor(channel.clone(), bearer.clone()),
            shapes: ShapesClient::with_interceptor(channel, bearer),
        }
    }
}

/// A server on a free port, with [`ADMIN`] as its first credential, and
/// clients connected to it that send [`ADMIN`].
async fn start() -> Clients {
    Clients::on(serve().await, ADMIN)
}

/// A server on a free port, with [`ADMIN`] as its first credential, and a
/// channel to it.
async fn serve() -> Channel {
    serve_audited(Arc::new(Recorded::default())).await
}

/// As [`serve`], recording Inspection calls in `audit`.
async fn serve_audited(audit: Arc<dyn Audit>) -> Channel {
    let (listener, addr) = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let service = Service::audited(
        shapes::Engine::new(catalog::Catalog::new(MemoryStorage::new())),
        audit,
    );
    service.bootstrap(Some(ADMIN)).unwrap();
    tokio::spawn(service.serve(listener));
    Channel::from_shared(format!("http://{addr}"))
        .unwrap()
        .connect()
        .await
        .unwrap()
}

/// The audit entries a server made, kept for a test to read.
#[derive(Default)]
struct Recorded(Mutex<Vec<AuditEntry>>);

impl Audit for Recorded {
    fn record(&self, entry: &AuditEntry) {
        self.0.lock().unwrap().push(entry.clone());
    }
}

impl Recorded {
    /// The entries made since the last call.
    fn take(&self) -> Vec<AuditEntry> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// `message` as a call that carries [`ADMIN`], for a service called
/// directly.
fn authed<T>(message: T) -> tonic::Request<T> {
    let mut call = tonic::Request::new(message);
    call.metadata_mut()
        .insert("authorization", format!("Bearer {ADMIN}").parse().unwrap());
    call
}

fn op(op: Op) -> proto::WriteOp {
    proto::WriteOp { op: Some(op) }
}

fn brl(amount_minor: u64) -> proto::Price {
    proto::Price {
        amount_minor,
        currency: "BRL".into(),
    }
}

fn apply(key: &str, ops: Vec<Op>) -> proto::ApplyRequest {
    proto::ApplyRequest {
        tenant: "acme".into(),
        idempotency_key: key.into(),
        ops: ops.into_iter().map(op).collect(),
    }
}

fn product(id: &str, amount: u64) -> Op {
    Op::UpsertProduct(proto::ProductInput {
        external_id: id.into(),
        status: proto::Status::Active as i32,
        title: format!("T-shirt {id}"),
        description: "Cotton".into(),
        attributes: HashMap::from([(
            "size".into(),
            proto::AttributeValue {
                value: Some(proto::attribute_value::Value::Enum("M".into())),
            },
        )]),
        variants: vec![proto::VariantInput {
            external_id: format!("{id}-M"),
            attributes: HashMap::new(),
            price: Some(brl(amount)),
        }],
    })
}

fn in_category(product: &str, category: &str) -> Op {
    Op::LinkCategory(proto::LinkCategory {
        product: product.into(),
        category: category.into(),
        rank: 0,
    })
}

/// Tenant acme with size M, roupas > camisetas, p1 and p2 in camisetas with
/// stock 5, and p1 showing p2.
async fn storefront() -> (Clients, Vec<u8>) {
    storefront_on(start().await).await
}

/// As [`storefront`], on a server that records Inspection calls in `audit`.
async fn storefront_audited(audit: Arc<dyn Audit>) -> (Clients, Vec<u8>) {
    storefront_on(Clients::on(serve_audited(audit).await, ADMIN)).await
}

async fn storefront_on(mut clients: Clients) -> (Clients, Vec<u8>) {
    clients
        .admin
        .create_tenant(proto::CreateTenantRequest {
            name: "acme".into(),
        })
        .await
        .unwrap();
    let category = |id: &str, parent: Option<&str>| {
        Op::PutCategory(proto::CategoryInput {
            external_id: id.into(),
            name: id.to_uppercase(),
            slug: id.into(),
            parent: parent.map(Into::into),
            rank: 0,
        })
    };
    let ack = clients
        .writes
        .apply(apply(
            "setup",
            vec![
                Op::DefineAttribute(proto::DefineAttribute {
                    name: "size".into(),
                    kind: proto::AttributeKind::Enum as i32,
                    scale: 0,
                }),
                Op::AddEnumValue(proto::AddEnumValue {
                    attribute: "size".into(),
                    value: "M".into(),
                }),
                category("roupas", None),
                category("camisetas", Some("roupas")),
                product("p1", 1990),
                product("p2", 2990),
                in_category("p1", "camisetas"),
                in_category("p2", "camisetas"),
                Op::AdjustStock(proto::AdjustStock {
                    sku: "p1-M".into(),
                    delta: 5,
                    allow_negative: false,
                }),
                Op::AdjustStock(proto::AdjustStock {
                    sku: "p2-M".into(),
                    delta: 5,
                    allow_negative: false,
                }),
                Op::LinkRelated(proto::LinkRelated {
                    product: "p1".into(),
                    shown: "p2".into(),
                    position: 0,
                }),
            ],
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ack.results.len(), 11);
    (clients, ack.version)
}

fn get(product: &str, at_least: Vec<u8>) -> proto::GetProductRequest {
    proto::GetProductRequest {
        tenant: "acme".into(),
        product: product.into(),
        at_least,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_shape_answers_over_the_wire() {
    let (mut clients, version) = storefront().await;

    let page = clients
        .storefront
        .get_product(get("p1", version.clone()))
        .await
        .unwrap()
        .into_inner();
    let view = page.product.unwrap();
    assert_eq!(view.title, "T-shirt p1");
    assert_eq!(view.price_from.unwrap().amount_minor, 1990);
    assert!(view.purchasable);
    assert_eq!(view.variants[0].stock, 5);
    let crumbs: Vec<&str> = view.breadcrumbs[0]
        .categories
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(crumbs, ["roupas", "camisetas"]);
    assert_eq!(
        view.variants[0].attributes["size"].value,
        Some(proto::attribute_value::Value::Enum("M".into()))
    );
    assert!(!page.version.is_empty());

    let listing = clients
        .storefront
        .list_category_page(proto::ListCategoryPageRequest {
            tenant: "acme".into(),
            category: "camisetas".into(),
            page: 0,
            size: 10,
            at_least: version.clone(),
        })
        .await
        .unwrap()
        .into_inner()
        .page
        .unwrap();
    let ids: Vec<&str> = listing.products.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["p1", "p2"]);
    assert!(!listing.has_next);

    let related = clients
        .storefront
        .related_block(proto::RelatedBlockRequest {
            tenant: "acme".into(),
            product: "p1".into(),
            limit: 5,
            at_least: version,
        })
        .await
        .unwrap()
        .into_inner()
        .related
        .unwrap();
    assert_eq!(related.products[0].id, "p2");

    let missing = clients
        .storefront
        .get_product(get("nope", Vec::new()))
        .await
        .unwrap()
        .into_inner();
    assert!(missing.product.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_with_the_acks_version_sees_the_write() {
    let (mut clients, version) = storefront().await;
    // Kept before the write.
    clients
        .storefront
        .get_product(get("p1", version))
        .await
        .unwrap();
    let ack = clients
        .writes
        .apply(apply(
            "price",
            vec![Op::SetPrice(proto::SetPrice {
                sku: "p1-M".into(),
                price: Some(brl(990)),
            })],
        ))
        .await
        .unwrap()
        .into_inner();
    let view = clients
        .storefront
        .get_product(get("p1", ack.version))
        .await
        .unwrap()
        .into_inner()
        .product
        .unwrap();
    assert_eq!(view.price_from.unwrap().amount_minor, 990);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_is_replayed_and_a_reused_key_is_refused() {
    let (mut clients, _) = storefront().await;
    let sell = |delta| {
        apply(
            "order-1",
            vec![Op::AdjustStock(proto::AdjustStock {
                sku: "p1-M".into(),
                delta,
                allow_negative: false,
            })],
        )
    };
    let first = clients.writes.apply(sell(-1)).await.unwrap().into_inner();
    let retry = clients.writes.apply(sell(-1)).await.unwrap().into_inner();
    assert!(!first.replayed && retry.replayed);
    assert_eq!(first.results, retry.results);
    assert_eq!(
        retry.results[0].result,
        Some(proto::op_result::Result::Stock(4))
    );
    let reused = clients.writes.apply(sell(-2)).await.unwrap_err();
    assert_eq!(reused.code(), Code::AlreadyExists);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_operation_is_named_in_the_status_details() {
    let (mut clients, _) = storefront().await;
    let status = clients
        .writes
        .apply(apply(
            "oversell",
            vec![
                Op::SetAvailability(proto::SetAvailability {
                    sku: "p2-M".into(),
                    available: true,
                }),
                Op::AdjustStock(proto::AdjustStock {
                    sku: "p1-M".into(),
                    delta: -9,
                    allow_negative: false,
                }),
            ],
        ))
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::FailedPrecondition);
    // On the wire, the standard form every gRPC library reads: a
    // google.rpc.Status with the same code, holding the detail in an Any.
    // Raw bytes there make a Go client report INTERNAL instead.
    let rich = <tonic_types::Status as prost::Message>::decode(status.details()).unwrap();
    assert_eq!(rich.code, Code::FailedPrecondition as i32);
    assert_eq!(rich.message, status.message());
    assert_eq!(rich.details.len(), 1);
    assert_eq!(
        rich.details[0].type_url,
        "type.googleapis.com/commerce.v1.ErrorDetail"
    );
    let detail = server::error_detail(&status).unwrap();
    assert_eq!(detail.op_index, Some(1));
    assert_eq!(
        detail.reason,
        Some(proto::error_detail::Reason::InsufficientStock(
            proto::InsufficientStock {
                sku: "p1-M".into(),
                stock: 5,
            }
        ))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_requests_get_the_codes_that_say_not_to_retry() {
    let (mut clients, _) = storefront().await;
    let unknown = clients
        .storefront
        .get_product(proto::GetProductRequest {
            tenant: "nobody".into(),
            product: "p1".into(),
            at_least: Vec::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), Code::NotFound);

    let size = clients
        .storefront
        .list_category_page(proto::ListCategoryPageRequest {
            tenant: "acme".into(),
            category: "camisetas".into(),
            page: 0,
            size: 0,
            at_least: Vec::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(size.code(), Code::InvalidArgument);

    let empty_op = clients
        .writes
        .apply(proto::ApplyRequest {
            tenant: "acme".into(),
            idempotency_key: "k".into(),
            ops: vec![proto::WriteOp { op: None }],
        })
        .await
        .unwrap_err();
    assert_eq!(empty_op.code(), Code::InvalidArgument);
    assert!(empty_op.message().starts_with("operation 0"));

    let version = clients
        .storefront
        .get_product(get("p1", vec![0xFF]))
        .await
        .unwrap_err();
    assert_eq!(version.code(), Code::InvalidArgument);

    let taken = clients
        .admin
        .create_tenant(proto::CreateTenantRequest {
            name: "acme".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(taken.code(), Code::AlreadyExists);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_invalidation_stream_is_defined_but_not_served() {
    let (mut clients, _) = storefront().await;
    let status = clients
        .invalidations
        .subscribe(proto::SubscribeRequest {
            tenant: "acme".into(),
            after: Vec::new(),
        })
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::Unimplemented);
}

#[tokio::test(flavor = "multi_thread")]
async fn inspection_lists_tenants_and_records_a_page_at_a_time() {
    let (mut clients, _) = storefront().await;
    let tenants = clients
        .inspection
        .list_tenants(proto::ListTenantsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(tenants.names, ["acme"]);

    let page = |after: &str| proto::ListRecordsRequest {
        tenant: "acme".into(),
        kind: proto::RecordKind::Product as i32,
        after: after.into(),
        limit: 1,
    };
    let first = clients
        .inspection
        .list_records(page(""))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(first.records[0].id, "p1");
    assert_eq!(first.records[0].detail, "active, 1 variant");
    assert_eq!(first.next, "p1");
    let second = clients
        .inspection
        .list_records(page(&first.next))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(second.records[0].id, "p2");
    let last = clients
        .inspection
        .list_records(page(&second.next))
        .await
        .unwrap()
        .into_inner();
    assert!(last.records.is_empty() && last.next.is_empty());

    let unspecified = clients
        .inspection
        .list_records(proto::ListRecordsRequest {
            tenant: "acme".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(unspecified.code(), Code::InvalidArgument);
}

#[tokio::test(flavor = "multi_thread")]
async fn inspection_shows_a_records_keys() {
    let (mut clients, _) = storefront().await;
    let record = |id: &str| proto::GetRecordRequest {
        tenant: "acme".into(),
        kind: proto::RecordKind::Product as i32,
        id: id.into(),
    };
    let response = clients
        .inspection
        .get_record(record("p1"))
        .await
        .unwrap()
        .into_inner();
    let Some(proto::get_record_response::Record::Product(product)) = response.record else {
        panic!("no product record: {response:?}");
    };
    assert_eq!(product.variants[0].stock, 5);
    assert_eq!(product.categories[0].category, "camisetas");
    assert_eq!(product.related, ["p2"]);
    let entries = response.entries;
    assert!(
        entries
            .iter()
            .any(|e| e.key.ends_with("Variant, 1, Price)") && e.value.contains("1990"))
    );
    assert!(
        entries
            .iter()
            .any(|e| e.key.contains("ProductByExternalId, \"p1\""))
    );
    let missing = clients
        .inspection
        .get_record(record("nope"))
        .await
        .unwrap_err();
    assert_eq!(missing.code(), Code::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn inspection_explains_answers_and_shows_what_writes_dropped() {
    let (mut clients, version) = storefront().await;
    let explain = || proto::ExplainAnswerRequest {
        tenant: "acme".into(),
        shape: Some(proto::explain_answer_request::Shape::GetProduct(get(
            "p1",
            Vec::new(),
        ))),
    };
    let before = clients
        .inspection
        .explain_answer(explain())
        .await
        .unwrap()
        .into_inner();
    assert!(!before.kept);
    let product_tag = proto::Tag {
        kind: Some(proto::tag::Kind::Product("p1".into())),
    };
    assert!(before.tags.contains(&product_tag));

    clients
        .storefront
        .get_product(get("p1", version))
        .await
        .unwrap();
    let kept = clients
        .inspection
        .explain_answer(explain())
        .await
        .unwrap()
        .into_inner();
    assert!(kept.kept);

    let ack = clients
        .writes
        .apply(apply(
            "price",
            vec![Op::SetPrice(proto::SetPrice {
                sku: "p1-M".into(),
                price: Some(brl(990)),
            })],
        ))
        .await
        .unwrap()
        .into_inner();
    let closures = clients
        .inspection
        .recent_closures(proto::RecentClosuresRequest {
            tenant: "acme".into(),
            limit: 1,
        })
        .await
        .unwrap()
        .into_inner()
        .closures;
    assert_eq!(closures.len(), 1);
    assert_eq!(closures[0].version, ack.version);
    assert_eq!(closures[0].dropped, 1);
    assert!(closures[0].changed.contains(&product_tag));

    let stats = clients
        .inspection
        .get_stats(proto::GetStatsRequest {
            tenant: "acme".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(stats.closures >= 2 && stats.invalidated >= 1);
    assert_eq!(stats.tenant.unwrap().kept, 0);
}

#[tokio::test]
async fn facets_and_search_answer_over_the_wire() {
    let (mut clients, version) = storefront().await;
    let size = proto::Facet {
        facet: Some(proto::facet::Facet::Values(proto::ValuesFacet {
            attribute: "size".into(),
        })),
    };
    let price = proto::Facet {
        facet: Some(proto::facet::Facet::Price(proto::PriceBands {
            currency: "BRL".into(),
            boundaries: vec![2000],
        })),
    };
    let under_25 = proto::Filter {
        filter: Some(proto::filter::Filter::Price(proto::PriceRange {
            currency: "BRL".into(),
            min: None,
            max: Some(2500),
        })),
    };

    let counts = clients
        .storefront
        .facet_counts(proto::FacetCountsRequest {
            tenant: "acme".into(),
            category: "roupas".into(),
            filters: vec![under_25.clone()],
            facets: vec![size.clone(), price.clone()],
            only_purchasable: false,
            at_least: version.clone(),
        })
        .await
        .unwrap()
        .into_inner()
        .result
        .unwrap();
    assert_eq!(counts.total, 1, "only p1 is under 25.00");
    let count = |name: &str, products| proto::FacetCount {
        value: Some(proto::facet_count::Value::Name(name.into())),
        products,
    };
    assert_eq!(counts.facets[0].counts, [count("M", 1)]);
    // The price facet ignores the price filter: both bands have a product.
    let bands: Vec<u64> = counts.facets[1].counts.iter().map(|c| c.products).collect();
    assert_eq!(bands, [1, 1]);

    let search = |text: &str, sort| proto::SearchProductsRequest {
        tenant: "acme".into(),
        text: text.into(),
        category: Some("roupas".into()),
        filters: vec![],
        facets: vec![size.clone()],
        only_purchasable: false,
        sort: Some(proto::Sort { sort: Some(sort) }),
        page: 0,
        size: 10,
        at_least: version.clone(),
    };
    let highest = proto::sort::Sort::PriceHighest(proto::PriceHighest {
        currency: "BRL".into(),
    });
    let page = clients
        .storefront
        .search_products(search("t-shirt ", highest))
        .await
        .unwrap()
        .into_inner()
        .page
        .unwrap();
    assert_eq!(page.total, 2);
    let ids: Vec<&str> = page.products.iter().map(|card| card.id.as_str()).collect();
    assert_eq!(ids, ["p2", "p1"]);
    assert_eq!(page.facets[0].counts, [count("M", 2)]);
    assert!(!page.truncated);

    // Typing narrows: "p1" is in one SKU.
    let typing = clients
        .storefront
        .search_products(search(
            "cotton p1",
            proto::sort::Sort::Relevance(proto::Relevance {}),
        ))
        .await
        .unwrap()
        .into_inner()
        .page
        .unwrap();
    assert_eq!(typing.total, 1);

    // A missing category is an absent answer; a bad page size is refused.
    let mut missing = search("", proto::sort::Sort::Newest(proto::Newest {}));
    missing.category = Some("nowhere".into());
    let answer = clients.storefront.search_products(missing).await.unwrap();
    assert!(answer.into_inner().page.is_none());
    let mut bad = search("", proto::sort::Sort::Newest(proto::Newest {}));
    bad.size = 0;
    let error = clients.storefront.search_products(bad).await.unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
    let empty = proto::FacetCountsRequest {
        tenant: "acme".into(),
        category: "roupas".into(),
        filters: vec![proto::Filter { filter: None }],
        facets: vec![],
        only_purchasable: false,
        at_least: vec![],
    };
    let error = clients.storefront.facet_counts(empty).await.unwrap_err();
    assert_eq!(error.code(), Code::InvalidArgument);
}

fn import_messages(
    mode: proto::ImportMode,
    chunks: Vec<Vec<Op>>,
    products: Option<u64>,
) -> Vec<proto::ImportRequest> {
    use proto::import_request::Message;
    let mut messages = vec![Message::Start(proto::ImportStart {
        tenant: "acme".into(),
        import_id: "erp-sync".into(),
        mode: mode as i32,
    })];
    messages.extend(chunks.into_iter().map(|ops| {
        Message::Chunk(proto::ImportChunk {
            ops: ops.into_iter().map(op).collect(),
        })
    }));
    messages.push(Message::Finish(proto::ImportFinish { products }));
    messages
        .into_iter()
        .map(|message| proto::ImportRequest {
            message: Some(message),
        })
        .collect()
}

/// Sends `messages` as one import and collects the answers, stopping at
/// the first error.
async fn run_import(
    clients: &mut Clients,
    messages: Vec<proto::ImportRequest>,
) -> (Vec<proto::import_response::Message>, Option<tonic::Status>) {
    let stream = tonic::codegen::tokio_stream::iter(messages);
    let mut responses = match clients.writes.import(stream).await {
        Ok(responses) => responses.into_inner(),
        Err(status) => return (Vec::new(), Some(status)),
    };
    let mut answers = Vec::new();
    loop {
        match responses.message().await {
            Ok(Some(response)) => answers.push(response.message.unwrap()),
            Ok(None) => return (answers, None),
            Err(status) => return (answers, Some(status)),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_acks_each_chunk_and_each_ack_reads_back() {
    use proto::import_response::Message;
    let (mut clients, version) = storefront().await;
    // Kept before the import.
    clients
        .storefront
        .get_product(get("p1", version))
        .await
        .unwrap();
    let messages = import_messages(
        proto::ImportMode::Merge,
        vec![vec![product("p1", 500)], vec![product("p3", 700)]],
        None,
    );
    let (answers, error) = run_import(&mut clients, messages).await;
    assert!(error.is_none(), "{error:?}");
    let [
        Message::Chunk(first),
        Message::Chunk(second),
        Message::Done(done),
    ] = &answers[..]
    else {
        panic!("{answers:?}");
    };
    assert_eq!((first.chunk, second.chunk), (1, 2));
    assert_eq!((done.chunks, done.deleted), (2, 0));
    // The first chunk's ack reads its own write, past the kept answer.
    let view = clients
        .storefront
        .get_product(get("p1", first.ack.clone().unwrap().version))
        .await
        .unwrap()
        .into_inner()
        .product
        .unwrap();
    assert_eq!(view.price_from.unwrap().amount_minor, 500);
    let p3 = clients
        .storefront
        .get_product(get("p3", done.version.clone()))
        .await
        .unwrap()
        .into_inner();
    assert!(p3.product.is_some());

    // Sent again, every chunk is a replay.
    let messages = import_messages(
        proto::ImportMode::Merge,
        vec![vec![product("p1", 500)], vec![product("p3", 700)]],
        None,
    );
    let (answers, _) = run_import(&mut clients, messages).await;
    for answer in &answers[..2] {
        let Message::Chunk(chunk) = answer else {
            panic!()
        };
        assert!(chunk.ack.as_ref().unwrap().replayed);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replace_that_did_not_see_every_product_deletes_nothing() {
    let (mut clients, _) = storefront().await;
    let messages = import_messages(
        proto::ImportMode::Replace,
        vec![vec![product("p1", 500)]],
        Some(2),
    );
    let (answers, error) = run_import(&mut clients, messages).await;
    assert_eq!(answers.len(), 1, "the chunk was applied");
    assert_eq!(error.unwrap().code(), Code::InvalidArgument);
    let p2 = clients
        .storefront
        .get_product(get("p2", Vec::new()))
        .await
        .unwrap()
        .into_inner();
    assert!(p2.product.is_some());

    // Saying the right count, the replace deletes p2.
    let messages = import_messages(
        proto::ImportMode::Replace,
        vec![vec![product("p1", 500)]],
        Some(1),
    );
    let (answers, error) = run_import(&mut clients, messages).await;
    assert!(error.is_none(), "{error:?}");
    let Some(proto::import_response::Message::Done(done)) = answers.last() else {
        panic!("{answers:?}");
    };
    assert_eq!(done.deleted, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_must_start_with_its_start() {
    let (mut clients, _) = storefront().await;
    let mut messages = import_messages(proto::ImportMode::Merge, vec![], None);
    messages.remove(0);
    let (answers, error) = run_import(&mut clients, messages).await;
    assert!(answers.is_empty());
    assert_eq!(error.unwrap().code(), Code::InvalidArgument);
}

// ---- Tenant settings ----------------------------------------------------------

fn settings(max_answers: Option<u64>) -> proto::SetTenantSettingsRequest {
    proto::SetTenantSettingsRequest {
        name: "acme".into(),
        settings: Some(proto::TenantSettings {
            max_answers,
            ..Default::default()
        }),
    }
}

fn status(status: proto::TenantStatus) -> proto::SetTenantStatusRequest {
    proto::SetTenantStatusRequest {
        name: "acme".into(),
        status: status as i32,
    }
}

async fn tenant_stats(clients: &mut Clients) -> proto::TenantStats {
    clients
        .inspection
        .get_stats(proto::GetStatsRequest {
            tenant: "acme".into(),
        })
        .await
        .unwrap()
        .into_inner()
        .tenant
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_settings_apply_at_once_and_take_config_versions() {
    let (mut clients, _) = storefront().await;
    let created = clients
        .admin
        .get_tenant(proto::GetTenantRequest {
            name: "acme".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(created.status(), proto::TenantStatus::Active);
    assert_eq!(created.settings.unwrap().max_answers, None);
    assert_eq!(created.in_effect.unwrap().max_answers, Some(10_000));
    assert_eq!((created.changed_at, created.config_version), (1, 1));

    // Two answers kept, then a budget of one: the older goes at once.
    for product in ["p1", "p2"] {
        clients
            .storefront
            .get_product(get(product, Vec::new()))
            .await
            .unwrap();
    }
    assert_eq!(tenant_stats(&mut clients).await.kept, 2);
    let changed = clients
        .admin
        .set_tenant_settings(settings(Some(1)))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(changed.settings.unwrap().max_answers, Some(1));
    assert_eq!((changed.changed_at, changed.config_version), (2, 2));
    let stats = tenant_stats(&mut clients).await;
    assert_eq!((stats.kept, stats.budget), (1, 1));

    // The same settings again: nothing changes, no new version.
    let again = clients
        .admin
        .set_tenant_settings(settings(Some(1)))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(again, changed);

    // Unset goes back to the default.
    let reset = clients
        .admin
        .set_tenant_settings(settings(None))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(reset.in_effect.unwrap().max_answers, Some(10_000));
    assert_eq!(tenant_stats(&mut clients).await.budget, 10_000);
    let engine = clients
        .inspection
        .get_stats(proto::GetStatsRequest::default())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(engine.config_version, 3);

    let too_many = clients
        .admin
        .set_tenant_settings(settings(Some(1_000_001)))
        .await
        .unwrap_err();
    assert_eq!(too_many.code(), Code::InvalidArgument);
    let unknown = clients
        .admin
        .get_tenant(proto::GetTenantRequest {
            name: "nobody".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), Code::NotFound);
    let no_status = clients
        .admin
        .set_tenant_status(status(proto::TenantStatus::Unspecified))
        .await
        .unwrap_err();
    assert_eq!(no_status.code(), Code::InvalidArgument);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_suspended_tenant_is_refused_and_keeps_its_data() {
    let (mut clients, _) = storefront().await;
    clients
        .storefront
        .get_product(get("p1", Vec::new()))
        .await
        .unwrap();
    let suspended = clients
        .admin
        .set_tenant_status(status(proto::TenantStatus::Suspended))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(suspended.status(), proto::TenantStatus::Suspended);

    let refused = |status: tonic::Status| {
        assert_eq!(status.code(), Code::FailedPrecondition, "{status:?}");
        let detail = server::error_detail(&status).unwrap();
        assert_eq!(
            detail.reason,
            Some(proto::error_detail::Reason::TenantSuspended(
                proto::TenantSuspended {
                    tenant: "acme".into()
                }
            ))
        );
    };
    refused(
        clients
            .storefront
            .get_product(get("p1", Vec::new()))
            .await
            .unwrap_err(),
    );
    refused(
        clients
            .writes
            .apply(apply("while-suspended", vec![product("p3", 100)]))
            .await
            .unwrap_err(),
    );
    let (answers, error) = run_import(
        &mut clients,
        import_messages(
            proto::ImportMode::Merge,
            vec![vec![product("p3", 100)]],
            None,
        ),
    )
    .await;
    assert!(answers.is_empty());
    refused(error.unwrap());

    // Inspection still sees it, and its kept answers are gone.
    let stats = tenant_stats(&mut clients).await;
    assert_eq!((stats.kept, stats.budget), (0, 0));
    let record = clients
        .inspection
        .get_record(proto::GetRecordRequest {
            tenant: "acme".into(),
            kind: proto::RecordKind::Product as i32,
            id: "p1".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(record.record.is_some());

    // Active again: served, with its data and its budget back.
    clients
        .admin
        .set_tenant_status(status(proto::TenantStatus::Active))
        .await
        .unwrap();
    let page = clients
        .storefront
        .get_product(get("p1", Vec::new()))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(page.product.unwrap().id, "p1");
    assert_eq!(tenant_stats(&mut clients).await.budget, 10_000);
    clients
        .writes
        .apply(apply("after", vec![product("p3", 100)]))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_stops_when_its_tenant_is_suspended() {
    use proto::import_request::Message;
    let (mut clients, _) = storefront().await;
    let (to_server, from_test) = tokio::sync::mpsc::channel(4);
    let stream = tonic::codegen::tokio_stream::wrappers::ReceiverStream::new(from_test);
    let mut messages = import_messages(
        proto::ImportMode::Merge,
        vec![vec![product("p3", 100)], vec![product("p4", 100)]],
        None,
    )
    .into_iter();
    let mut writes = clients.writes.clone();
    let call = tokio::spawn(async move { writes.import(stream).await });
    to_server.send(messages.next().unwrap()).await.unwrap(); // start
    to_server.send(messages.next().unwrap()).await.unwrap(); // chunk 1
    let mut responses = call.await.unwrap().unwrap().into_inner();
    let first = responses.message().await.unwrap().unwrap().message.unwrap();
    assert!(matches!(first, proto::import_response::Message::Chunk(_)));

    clients
        .admin
        .set_tenant_status(status(proto::TenantStatus::Suspended))
        .await
        .unwrap();
    let chunk = messages.next().unwrap();
    assert!(matches!(chunk.message, Some(Message::Chunk(_))));
    to_server.send(chunk).await.unwrap();
    let error = responses.message().await.unwrap_err();
    assert_eq!(error.code(), Code::FailedPrecondition);
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_settings_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let serve = |dir: &std::path::Path| {
        let storage = storage::LsmStorage::open(dir).unwrap();
        let service = Service::on(storage);
        service.bootstrap(Some(ADMIN)).unwrap();
        service
    };
    use server::proto::admin_server::Admin;
    use server::proto::storefront_server::Storefront;
    {
        let service = serve(dir.path());
        service
            .create_tenant(authed(proto::CreateTenantRequest {
                name: "acme".into(),
            }))
            .await
            .unwrap();
        service
            .set_tenant_settings(authed(settings(Some(5))))
            .await
            .unwrap();
        service
            .set_tenant_status(authed(status(proto::TenantStatus::Suspended)))
            .await
            .unwrap();
    }
    let service = serve(dir.path());
    let info = service
        .get_tenant(authed(proto::GetTenantRequest {
            name: "acme".into(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(info.status(), proto::TenantStatus::Suspended);
    assert_eq!(info.settings.unwrap().max_answers, Some(5));
    assert_eq!(info.config_version, 3);
    let refused = service
        .get_product(authed(get("p1", Vec::new())))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::FailedPrecondition);
}

// ---- Versions per tenant ------------------------------------------------------

fn price_of(tenant: &str, key: &str, sku: &str, amount: u64) -> proto::ApplyRequest {
    proto::ApplyRequest {
        tenant: tenant.into(),
        idempotency_key: key.into(),
        ops: vec![op(Op::SetPrice(proto::SetPrice {
            sku: sku.into(),
            price: Some(brl(amount)),
        }))],
    }
}

fn seq(token: &[u8]) -> u64 {
    // Field 1, a varint: what the SDKs read to keep the newest version.
    assert_eq!(token[0], 0x08);
    let mut value = 0;
    for (i, byte) in token[1..].iter().enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            break;
        }
    }
    value
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tenants_versions_move_only_with_its_own_writes() {
    let (mut clients, _) = storefront().await;
    clients
        .admin
        .create_tenant(proto::CreateTenantRequest {
            name: "globex".into(),
        })
        .await
        .unwrap();
    let mut setup = apply(
        "g-setup",
        vec![
            Op::DefineAttribute(proto::DefineAttribute {
                name: "size".into(),
                kind: proto::AttributeKind::Enum as i32,
                scale: 0,
            }),
            Op::AddEnumValue(proto::AddEnumValue {
                attribute: "size".into(),
                value: "M".into(),
            }),
            product("g1", 100),
        ],
    );
    setup.tenant = "globex".into();
    clients.writes.apply(setup).await.unwrap();

    let first = clients
        .writes
        .apply(price_of("acme", "a1", "p1-M", 1000))
        .await
        .unwrap()
        .into_inner()
        .version;
    for i in 0..50 {
        clients
            .writes
            .apply(price_of("globex", &format!("g{i}"), "g1-M", 100 + i))
            .await
            .unwrap();
    }
    let second = clients
        .writes
        .apply(price_of("acme", "a2", "p1-M", 1100))
        .await
        .unwrap()
        .into_inner()
        .version;
    assert_eq!(seq(&second), seq(&first) + 1);
    // A read of acme reports acme's count, whatever globex did.
    let page = clients
        .storefront
        .get_product(get("p2", Vec::new()))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(page.version, second);

    // acme's version shown to globex is not a version there.
    let mut foreign = get("g1", second.clone());
    foreign.tenant = "globex".into();
    let refused = clients.storefront.get_product(foreign).await.unwrap_err();
    assert_eq!(refused.code(), Code::InvalidArgument, "{refused:?}");
    // A version not yet reached is still worth waiting for.
    let mut ahead = second.clone();
    ahead[1] += 5;
    let later = clients
        .storefront
        .get_product(get("p1", ahead))
        .await
        .unwrap_err();
    assert_eq!(later.code(), Code::Unavailable);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_from_another_database_is_refused() {
    let (mut old, _) = storefront().await;
    let version = old
        .writes
        .apply(price_of("acme", "a1", "p1-M", 1000))
        .await
        .unwrap()
        .into_inner()
        .version;
    // The same tenant, set up the same way, on a new in-memory server: the
    // demo store seeded again with a tab still open.
    let (mut new, _) = storefront().await;
    let refused = new
        .storefront
        .get_product(get("p1", version))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::InvalidArgument, "{refused:?}");
}

// ---- Credentials and roles ----------------------------------------------------

/// What a call needs.
#[derive(Debug, Clone, Copy)]
enum Rule {
    /// The role, for the tenant the request names.
    Tenant(proto::Role),
    /// The role, over every tenant.
    Everything(proto::Role),
    /// The role; the answer lists only the tenants the credential covers.
    Listing(proto::Role),
}

/// Every call of the contract, and what it needs. GetStats appears twice:
/// for one tenant, and for the engine as a whole.
fn rules() -> Vec<(&'static str, Rule)> {
    use Rule::*;
    use proto::Role::*;
    vec![
        ("Storefront/GetProduct", Tenant(Read)),
        ("Storefront/ListCategoryPage", Tenant(Read)),
        ("Storefront/RelatedBlock", Tenant(Read)),
        ("Storefront/FacetCounts", Tenant(Read)),
        ("Storefront/SearchProducts", Tenant(Read)),
        ("Storefront/Call", Tenant(Read)),
        ("Writes/Apply", Tenant(Write)),
        ("Writes/Import", Tenant(Import)),
        ("Invalidations/Subscribe", Tenant(Read)),
        ("Inspection/ListTenants", Listing(Inspect)),
        ("Inspection/ListRecords", Tenant(Inspect)),
        ("Inspection/GetRecord", Tenant(Inspect)),
        ("Inspection/ExplainAnswer", Tenant(Inspect)),
        ("Inspection/RecentClosures", Tenant(Inspect)),
        ("Inspection/GetStats", Tenant(Inspect)),
        ("Inspection/GetStats", Everything(Inspect)),
        ("Admin/CreateTenant", Everything(Admin)),
        ("Admin/GetTenant", Tenant(Admin)),
        ("Admin/SetTenantSettings", Tenant(Admin)),
        ("Admin/SetTenantStatus", Tenant(Admin)),
        ("Admin/CreateCredential", Everything(Admin)),
        ("Admin/ListCredentials", Everything(Admin)),
        ("Admin/RevokeCredential", Everything(Admin)),
        ("Shapes/ListShapes", Tenant(Read)),
        ("Shapes/GetSchema", Tenant(Read)),
        ("Shapes/ValidateShape", Tenant(Validate)),
        ("Shapes/RegisterShape", Tenant(Register)),
        ("Shapes/DropShape", Tenant(Register)),
    ]
}

/// Makes the call `rpc` for `tenant` — a valid request where that is easy;
/// what matters is whether the server lets it through.
async fn call(
    clients: &mut Clients,
    rpc: &str,
    rule: Rule,
    tenant: &str,
    n: usize,
) -> Result<(), tonic::Status> {
    let t = || tenant.to_owned();
    match (rpc, rule) {
        ("Storefront/GetProduct", _) => {
            let mut request = get("p1", Vec::new());
            request.tenant = t();
            clients.storefront.get_product(request).await.map(drop)
        }
        ("Storefront/ListCategoryPage", _) => clients
            .storefront
            .list_category_page(proto::ListCategoryPageRequest {
                tenant: t(),
                category: "camisetas".into(),
                page: 0,
                size: 10,
                at_least: Vec::new(),
            })
            .await
            .map(drop),
        ("Storefront/RelatedBlock", _) => clients
            .storefront
            .related_block(proto::RelatedBlockRequest {
                tenant: t(),
                product: "p1".into(),
                limit: 5,
                at_least: Vec::new(),
            })
            .await
            .map(drop),
        ("Storefront/FacetCounts", _) => clients
            .storefront
            .facet_counts(proto::FacetCountsRequest {
                tenant: t(),
                category: "camisetas".into(),
                facets: Vec::new(),
                ..Default::default()
            })
            .await
            .map(drop),
        ("Storefront/SearchProducts", _) => clients
            .storefront
            .search_products(proto::SearchProductsRequest {
                tenant: t(),
                text: "shirt".into(),
                size: 10,
                ..Default::default()
            })
            .await
            .map(drop),
        ("Storefront/Call", _) => match clients
            .storefront
            .call(proto::CallRequest {
                tenant: t(),
                shape: "never_registered".into(),
                ..Default::default()
            })
            .await
        {
            // Allowed, and nothing to call.
            Err(status) if status.code() == Code::NotFound => Ok(()),
            result => result.map(drop),
        },
        ("Writes/Apply", _) => {
            let mut request = apply(&format!("auth-{n}"), vec![product("p1", 1990)]);
            request.tenant = t();
            clients.writes.apply(request).await.map(drop)
        }
        ("Writes/Import", _) => {
            let start = proto::ImportRequest {
                message: Some(proto::import_request::Message::Start(proto::ImportStart {
                    tenant: t(),
                    import_id: format!("auth-{n}"),
                    mode: proto::ImportMode::Merge as i32,
                })),
            };
            let stream = tonic::codegen::tokio_stream::iter(vec![start]);
            let mut responses = clients.writes.import(stream).await?.into_inner();
            responses.message().await.map(drop)
        }
        ("Invalidations/Subscribe", _) => clients
            .invalidations
            .subscribe(proto::SubscribeRequest {
                tenant: t(),
                after: Vec::new(),
            })
            .await
            .map(drop),
        ("Inspection/ListTenants", _) => clients
            .inspection
            .list_tenants(proto::ListTenantsRequest {})
            .await
            .map(drop),
        ("Inspection/ListRecords", _) => clients
            .inspection
            .list_records(proto::ListRecordsRequest {
                tenant: t(),
                kind: proto::RecordKind::Product as i32,
                after: String::new(),
                limit: 10,
            })
            .await
            .map(drop),
        ("Inspection/GetRecord", _) => clients
            .inspection
            .get_record(proto::GetRecordRequest {
                tenant: t(),
                kind: proto::RecordKind::Product as i32,
                id: "p1".into(),
            })
            .await
            .map(drop),
        ("Inspection/ExplainAnswer", _) => clients
            .inspection
            .explain_answer(proto::ExplainAnswerRequest {
                tenant: t(),
                shape: Some(proto::explain_answer_request::Shape::GetProduct(get(
                    "p1",
                    Vec::new(),
                ))),
            })
            .await
            .map(drop),
        ("Inspection/RecentClosures", _) => clients
            .inspection
            .recent_closures(proto::RecentClosuresRequest {
                tenant: t(),
                limit: 5,
            })
            .await
            .map(drop),
        ("Inspection/GetStats", Rule::Tenant(_)) => clients
            .inspection
            .get_stats(proto::GetStatsRequest { tenant: t() })
            .await
            .map(drop),
        ("Inspection/GetStats", _) => clients
            .inspection
            .get_stats(proto::GetStatsRequest::default())
            .await
            .map(drop),
        ("Admin/CreateTenant", _) => clients
            .admin
            .create_tenant(proto::CreateTenantRequest {
                name: format!("made-{n}"),
            })
            .await
            .map(drop),
        ("Admin/GetTenant", _) => clients
            .admin
            .get_tenant(proto::GetTenantRequest { name: t() })
            .await
            .map(drop),
        ("Admin/SetTenantSettings", _) => clients
            .admin
            .set_tenant_settings(proto::SetTenantSettingsRequest {
                name: t(),
                settings: Some(proto::TenantSettings::default()),
            })
            .await
            .map(drop),
        ("Admin/SetTenantStatus", _) => clients
            .admin
            .set_tenant_status(proto::SetTenantStatusRequest {
                name: t(),
                status: proto::TenantStatus::Active as i32,
            })
            .await
            .map(drop),
        ("Admin/CreateCredential", _) => clients
            .admin
            .create_credential(proto::CreateCredentialRequest {
                name: format!("made-{n}"),
                roles: vec![proto::Role::Read as i32],
                tenants: Vec::new(),
                all_tenants: false,
            })
            .await
            .map(drop),
        ("Admin/ListCredentials", _) => clients
            .admin
            .list_credentials(proto::ListCredentialsRequest {})
            .await
            .map(drop),
        ("Admin/RevokeCredential", _) => clients
            .admin
            .revoke_credential(proto::RevokeCredentialRequest {
                id: "999999".into(),
            })
            .await
            .map(drop),
        ("Shapes/ListShapes", _) => clients
            .shapes
            .list_shapes(proto::ListShapesRequest { tenant: t() })
            .await
            .map(drop),
        ("Shapes/GetSchema", _) => clients
            .shapes
            .get_schema(proto::GetSchemaRequest { tenant: t() })
            .await
            .map(drop),
        ("Shapes/ValidateShape", _) => clients
            .shapes
            .validate_shape(proto::ValidateShapeRequest {
                tenant: t(),
                text: "DEFINE SHAPE auth () AS SELECT * FROM product LIMIT 3".into(),
            })
            .await
            .map(drop),
        ("Shapes/RegisterShape", _) => clients
            .shapes
            .register_shape(proto::RegisterShapeRequest {
                tenant: t(),
                text: format!("DEFINE SHAPE auth_{n} () AS SELECT * FROM product LIMIT 3"),
            })
            .await
            .map(drop),
        ("Shapes/DropShape", _) => match clients
            .shapes
            .drop_shape(proto::DropShapeRequest {
                tenant: t(),
                name: "never_registered".into(),
            })
            .await
        {
            // Allowed, and nothing to drop.
            Err(status) if status.code() == Code::NotFound => Ok(()),
            result => result.map(drop),
        },
        _ => panic!("no call for {rpc}"),
    }
}

fn is_auth(code: Code) -> bool {
    matches!(code, Code::Unauthenticated | Code::PermissionDenied)
}

#[test]
fn every_call_of_the_contract_has_a_rule() {
    let descriptors = protox::compile(["proto/commerce/v1/commerce.proto"], ["proto"]).unwrap();
    let mut contract: Vec<String> = descriptors
        .file
        .iter()
        .flat_map(|file| &file.service)
        .flat_map(|service| {
            service
                .method
                .iter()
                .map(move |method| format!("{}/{}", service.name(), method.name()))
        })
        .collect();
    contract.sort();
    let mut ruled: Vec<String> = rules().into_iter().map(|(rpc, _)| rpc.to_owned()).collect();
    ruled.sort();
    ruled.dedup();
    assert_eq!(
        ruled, contract,
        "a call without a rule, or a rule without a call"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_call_succeeds_exactly_when_its_credential_allows_it() {
    let audit = Arc::new(Recorded::default());
    let (mut admin, _) = storefront_audited(audit.clone()).await;
    // "inside" is acme, set up by storefront(); "outside" exists but no
    // narrow credential covers it; "ghost" does not exist.
    admin
        .admin
        .create_tenant(proto::CreateTenantRequest {
            name: "outside".into(),
        })
        .await
        .unwrap();
    let channel = admin.channel.clone();
    let mut credentials = Vec::new();
    for role in 1..=7 {
        let role = proto::Role::try_from(role).unwrap();
        for all in [false, true] {
            let made = admin
                .admin
                .create_credential(proto::CreateCredentialRequest {
                    name: format!("{role:?}-{all}"),
                    roles: vec![role as i32],
                    tenants: if all { Vec::new() } else { vec!["acme".into()] },
                    all_tenants: all,
                })
                .await
                .unwrap()
                .into_inner();
            credentials.push((role, all, Clients::on(channel.clone(), &made.token)));
        }
    }

    let mut n = 0;
    let mut checked = 0;
    for (rpc, rule) in rules() {
        for (role, all, clients) in &mut credentials {
            let tenants: &[&str] = match rule {
                Rule::Tenant(_) => &["acme", "outside", "ghost"],
                Rule::Everything(_) | Rule::Listing(_) => &["acme"],
            };
            for &tenant in tenants {
                n += 1;
                let (needed, allowed_scope) = match rule {
                    Rule::Tenant(needed) => (needed, *all || tenant == "acme"),
                    Rule::Everything(needed) => (needed, *all),
                    Rule::Listing(needed) => (needed, true),
                };
                let allowed = *role == needed && allowed_scope;
                audit.take();
                let result = call(clients, rpc, rule, tenant, n).await;
                let code = result.as_ref().err().map(tonic::Status::code);
                // Every Inspection call, and only those, leaves one entry
                // naming its credential and how it ended.
                let entries = audit.take();
                if rpc.starts_with("Inspection/") {
                    assert_eq!(entries.len(), 1, "{rpc} by {role:?}: {entries:?}");
                    let entry = &entries[0];
                    assert_eq!(
                        entry.caller.as_ref().map(|(_, name)| name.as_str()),
                        Some(format!("{role:?}-{all}").as_str()),
                        "{rpc}: {entry:?}"
                    );
                    assert_eq!(entry.outcome, code.unwrap_or(Code::Ok), "{rpc}: {entry:?}");
                    if matches!(rule, Rule::Tenant(_)) {
                        assert_eq!(entry.tenant, tenant, "{rpc}: {entry:?}");
                    }
                } else {
                    assert!(entries.is_empty(), "{rpc}: {entries:?}");
                }
                if allowed {
                    assert!(
                        !code.is_some_and(is_auth),
                        "{rpc} ({rule:?}) by {role:?} all={all} on {tenant}: refused {result:?}"
                    );
                } else {
                    assert_eq!(
                        code,
                        Some(Code::PermissionDenied),
                        "{rpc} ({rule:?}) by {role:?} all={all} on {tenant}: {result:?}"
                    );
                }
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 1008, "every rule × credential × tenant");

    // Without a credential, or with an unknown one, nothing goes through.
    for token in [None, Some("not-a-token-this-server-ever-made-0000")] {
        let mut clients = Clients::with(channel.clone(), token);
        for (rpc, rule) in rules() {
            n += 1;
            audit.take();
            let result = call(&mut clients, rpc, rule, "acme", n).await;
            assert_eq!(
                result.as_ref().err().map(tonic::Status::code),
                Some(Code::Unauthenticated),
                "{rpc} with {token:?}: {result:?}"
            );
            // Refused before anyone is known, and audited all the same.
            let entries = audit.take();
            if rpc.starts_with("Inspection/") {
                assert_eq!(entries.len(), 1, "{rpc}: {entries:?}");
                assert_eq!(entries[0].caller, None);
                assert_eq!(entries[0].outcome, Code::Unauthenticated);
            }
        }
    }
}

async fn credential(
    admin: &mut Clients,
    name: &str,
    roles: &[proto::Role],
    tenants: &[&str],
) -> proto::CreateCredentialResponse {
    admin
        .admin
        .create_credential(proto::CreateCredentialRequest {
            name: name.into(),
            roles: roles.iter().map(|&role| role as i32).collect(),
            tenants: tenants.iter().map(|&t| t.to_owned()).collect(),
            all_tenants: tenants.is_empty(),
        })
        .await
        .unwrap()
        .into_inner()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_narrow_inspector_sees_only_its_tenants() {
    let (mut admin, _) = storefront().await;
    admin
        .admin
        .create_tenant(proto::CreateTenantRequest {
            name: "outside".into(),
        })
        .await
        .unwrap();
    let made = credential(&mut admin, "support", &[proto::Role::Inspect], &["acme"]).await;
    let mut support = Clients::on(admin.channel.clone(), &made.token);
    let listed = support
        .inspection
        .list_tenants(proto::ListTenantsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(listed.names, vec!["acme".to_owned()]);
    let all = admin
        .inspection
        .list_tenants(proto::ListTenantsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(all.names.len(), 2);

    // Its tenant's share, and nothing of the engine's totals.
    admin
        .storefront
        .get_product(get("p1", Vec::new()))
        .await
        .unwrap();
    let stats = support
        .inspection
        .get_stats(proto::GetStatsRequest {
            tenant: "acme".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(stats.tenant.is_some());
    assert_eq!((stats.hits, stats.misses, stats.config_version), (0, 0, 0));
    let full = admin
        .inspection
        .get_stats(proto::GetStatsRequest {
            tenant: "acme".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(full.misses > 0 && full.config_version > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_is_rotated_and_a_revoked_one_stops_at_once() {
    let (mut admin, _) = storefront().await;
    let old = credential(&mut admin, "storefront", &[proto::Role::Read], &["acme"]).await;
    let new = credential(&mut admin, "storefront", &[proto::Role::Read], &["acme"]).await;
    assert_ne!(old.token, new.token);
    let mut with_old = Clients::on(admin.channel.clone(), &old.token);
    let mut with_new = Clients::on(admin.channel.clone(), &new.token);
    // Both work while the service moves.
    with_old
        .storefront
        .get_product(get("p1", Vec::new()))
        .await
        .unwrap();
    with_new
        .storefront
        .get_product(get("p1", Vec::new()))
        .await
        .unwrap();

    // The list shows both, and no token.
    let listed = admin
        .admin
        .list_credentials(proto::ListCredentialsRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(listed.credentials.len(), 3);
    let storefront = listed
        .credentials
        .iter()
        .find(|c| c.id == old.credential.as_ref().unwrap().id);
    assert_eq!(storefront.unwrap().tenants, vec!["acme".to_owned()]);
    assert!(!format!("{listed:?}").contains(&old.token[4..]));

    admin
        .admin
        .revoke_credential(proto::RevokeCredentialRequest {
            id: old.credential.unwrap().id,
        })
        .await
        .unwrap();
    let refused = with_old
        .storefront
        .get_product(get("p1", Vec::new()))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::Unauthenticated);
    with_new
        .storefront
        .get_product(get("p1", Vec::new()))
        .await
        .unwrap();

    // The first admin is the last over every tenant: it stays.
    let first = listed
        .credentials
        .iter()
        .find(|c| c.all_tenants)
        .unwrap()
        .id
        .clone();
    let last = admin
        .admin
        .revoke_credential(proto::RevokeCredentialRequest { id: first })
        .await
        .unwrap_err();
    assert_eq!(last.code(), Code::InvalidArgument);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_stops_when_its_credential_is_revoked() {
    let (mut admin, _) = storefront().await;
    let made = credential(&mut admin, "erp-sync", &[proto::Role::Import], &["acme"]).await;
    let mut erp = Clients::on(admin.channel.clone(), &made.token);
    let (to_server, from_test) = tokio::sync::mpsc::channel(4);
    let stream = tonic::codegen::tokio_stream::wrappers::ReceiverStream::new(from_test);
    let mut messages = import_messages(
        proto::ImportMode::Merge,
        vec![vec![product("p3", 100)], vec![product("p4", 100)]],
        None,
    )
    .into_iter();
    let call = tokio::spawn(async move { erp.writes.import(stream).await });
    to_server.send(messages.next().unwrap()).await.unwrap();
    to_server.send(messages.next().unwrap()).await.unwrap();
    let mut responses = call.await.unwrap().unwrap().into_inner();
    responses.message().await.unwrap().unwrap();
    admin
        .admin
        .revoke_credential(proto::RevokeCredentialRequest {
            id: made.credential.unwrap().id,
        })
        .await
        .unwrap();
    to_server.send(messages.next().unwrap()).await.unwrap();
    let error = responses.message().await.unwrap_err();
    assert_eq!(error.code(), Code::Unauthenticated);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_credential_is_made_once() {
    let service = Service::on(MemoryStorage::new());
    let server::Bootstrap::Made(token) = service.bootstrap(None).unwrap() else {
        panic!("no first credential");
    };
    assert!(token.starts_with("cdb_"));
    assert_eq!(
        service.bootstrap(None).unwrap(),
        server::Bootstrap::Existing
    );
    assert_eq!(
        service.bootstrap(Some(ADMIN)).unwrap(),
        server::Bootstrap::Existing
    );
    // The given token was not taken: only the made one works.
    use server::proto::admin_server::Admin;
    let mut call = tonic::Request::new(proto::ListCredentialsRequest {});
    call.metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    assert_eq!(
        service
            .list_credentials(call)
            .await
            .unwrap()
            .into_inner()
            .credentials
            .len(),
        1
    );
    let refused = service
        .list_credentials(authed(proto::ListCredentialsRequest {}))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::Unauthenticated);
    // A token too short to be given is refused.
    assert!(
        Service::on(MemoryStorage::new())
            .bootstrap(Some("short"))
            .is_err()
    );
}

/// The issue's own words (#84): the storefront's credential is refused,
/// and the audit names it.
#[tokio::test(flavor = "multi_thread")]
async fn the_storefronts_credential_may_not_inspect_and_the_audit_says_who_tried() {
    let audit = Arc::new(Recorded::default());
    let (mut admin, _) = storefront_audited(audit.clone()).await;
    let made = credential(&mut admin, "storefront", &[proto::Role::Read], &["acme"]).await;
    let mut storefront = Clients::on(admin.channel.clone(), &made.token);
    let support = credential(&mut admin, "support-console", &[proto::Role::Inspect], &[]).await;
    let mut support = Clients::on(admin.channel.clone(), &support.token);
    audit.take();

    let refused = storefront
        .inspection
        .get_record(proto::GetRecordRequest {
            tenant: "acme".into(),
            kind: proto::RecordKind::Product as i32,
            id: "p1".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::PermissionDenied);
    support
        .inspection
        .get_record(proto::GetRecordRequest {
            tenant: "acme".into(),
            kind: proto::RecordKind::Product as i32,
            id: "p1".into(),
        })
        .await
        .unwrap();

    let entries = audit.take();
    assert_eq!(entries.len(), 2, "{entries:?}");
    let id = made.credential.as_ref().unwrap().id.parse().unwrap();
    assert_eq!(entries[0].caller, Some((id, "storefront".into())));
    assert_eq!(entries[0].outcome, Code::PermissionDenied);
    assert_eq!(entries[1].caller.as_ref().unwrap().1, "support-console");
    assert_eq!(entries[1].outcome, Code::Ok);
    for entry in &entries {
        assert_eq!(entry.call, "get_record");
        assert_eq!(entry.tenant, "acme");
        assert_eq!(entry.what, r#"kind=Product id="p1""#);
        // The token is never written down.
        assert!(!entry.to_string().contains(&made.token), "{entry}");
    }
}

/// Write-to-visible per tenant, as Inspection reports it: counted for
/// Apply, from when it arrived, and only for its own tenant.
#[tokio::test(flavor = "multi_thread")]
async fn inspection_reports_each_tenants_write_to_visible() {
    let (mut clients, _) = storefront().await;
    let before = tenant_stats(&mut clients)
        .await
        .write_to_visible
        .map_or(0, |latency| latency.count);
    for i in 0..5 {
        clients
            .writes
            .apply(price_of("acme", &format!("visible-{i}"), "p1-M", 1_000 + i))
            .await
            .unwrap();
    }
    let latency = tenant_stats(&mut clients).await.write_to_visible.unwrap();
    assert_eq!(latency.count, before + 5);
    assert!(latency.p50_ns > 0 && latency.p50_ns <= latency.p99_ns);
    assert!(latency.p99_ns <= latency.max_ns);
    assert_eq!(
        latency.buckets.iter().map(|b| b.count).sum::<u64>(),
        latency.count
    );
    assert!(latency.buckets.windows(2).all(|w| w[0].le_ns < w[1].le_ns));
}

/// Sets acme's quotas, every other setting at its default.
async fn quotas(clients: &mut Clients, rate: Option<u64>, bytes: Option<u64>) {
    clients
        .admin
        .set_tenant_settings(proto::SetTenantSettingsRequest {
            name: "acme".into(),
            settings: Some(proto::TenantSettings {
                max_write_rate: rate,
                max_stored_bytes: bytes,
                ..Default::default()
            }),
        })
        .await
        .unwrap();
}

/// The quota a refusal names, and how long it says to wait.
fn quota_of(status: &tonic::Status) -> (proto::Quota, u64) {
    assert_eq!(status.code(), Code::ResourceExhausted, "{status:?}");
    match server::error_detail(status).and_then(|d| d.reason) {
        Some(proto::error_detail::Reason::QuotaExceeded(q)) => {
            assert_eq!(q.tenant, "acme");
            (q.quota(), q.retry_after_ms)
        }
        other => panic!("{other:?}"),
    }
}

async fn usage(clients: &mut Clients) -> proto::TenantUsage {
    tenant_stats(clients).await.usage.unwrap()
}

/// A second tenant, "zeta", with no quota.
async fn neighbour(clients: &mut Clients) {
    clients
        .admin
        .create_tenant(proto::CreateTenantRequest {
            name: "zeta".into(),
        })
        .await
        .unwrap();
}

fn zeta_category(key: &str) -> proto::ApplyRequest {
    proto::ApplyRequest {
        tenant: "zeta".into(),
        idempotency_key: key.into(),
        ops: vec![op(Op::PutCategory(proto::CategoryInput {
            external_id: key.into(),
            name: key.to_uppercase(),
            slug: key.into(),
            parent: None,
            rank: 0,
        }))],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tenant_over_its_write_rate_is_refused_and_its_neighbour_is_not() {
    let (mut clients, _) = storefront().await;
    neighbour(&mut clients).await;
    quotas(&mut clients, Some(5), None).await;
    for i in 0..5 {
        clients
            .writes
            .apply(price_of("acme", &format!("rate-{i}"), "p1-M", 100 + i))
            .await
            .unwrap();
    }
    let refused = clients
        .writes
        .apply(price_of("acme", "rate-5", "p1-M", 105))
        .await
        .unwrap_err();
    let (quota, wait) = quota_of(&refused);
    assert_eq!(quota, proto::Quota::WriteRate);
    assert!((1..=200).contains(&wait), "{wait} ms");
    // The neighbour has no quota, and writes on.
    for i in 0..20 {
        clients
            .writes
            .apply(zeta_category(&format!("z{i}")))
            .await
            .unwrap();
    }
    // Waiting as told lets the write through.
    tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
    clients
        .writes
        .apply(price_of("acme", "rate-5", "p1-M", 105))
        .await
        .unwrap();
    let usage = usage(&mut clients).await;
    assert_eq!(usage.refused_for_rate, 1);
    assert_eq!(usage.max_write_rate, Some(5));
    assert!(usage.write_tokens <= 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_tenant_may_change_prices_and_delete_but_not_add() {
    let (mut clients, _) = storefront().await;
    neighbour(&mut clients).await;
    let stored = usage(&mut clients).await.stored_bytes;
    assert!(stored > 0);
    quotas(&mut clients, None, Some(stored)).await;

    let refused = clients
        .writes
        .apply(apply("full-1", vec![product("p9", 100)]))
        .await
        .unwrap_err();
    assert_eq!(quota_of(&refused), (proto::Quota::StoredBytes, 0));
    // One operation that adds data refuses the whole request.
    let mixed = apply(
        "full-2",
        vec![
            Op::SetPrice(proto::SetPrice {
                sku: "p1-M".into(),
                price: Some(brl(1)),
            }),
            product("p9", 100),
        ],
    );
    quota_of(&clients.writes.apply(mixed).await.unwrap_err());
    // Imports add data: refused at the first chunk.
    let (_, status) = run_import(
        &mut clients,
        import_messages(
            proto::ImportMode::Merge,
            vec![vec![product("p9", 100)]],
            None,
        ),
    )
    .await;
    quota_of(&status.unwrap());

    // Changing a price and deleting still go.
    clients
        .writes
        .apply(price_of("acme", "full-3", "p1-M", 990))
        .await
        .unwrap();
    clients
        .writes
        .apply(apply(
            "full-4",
            vec![Op::DeleteProduct(proto::DeleteProduct {
                product: "p2".into(),
            })],
        ))
        .await
        .unwrap();
    // The neighbour adds freely.
    clients.writes.apply(zeta_category("z1")).await.unwrap();

    // More room, and it adds again.
    quotas(&mut clients, None, Some(stored * 10)).await;
    clients
        .writes
        .apply(apply("full-5", vec![product("p9", 100)]))
        .await
        .unwrap();
    let usage = usage(&mut clients).await;
    assert_eq!(usage.refused_for_bytes, 3);
    assert_eq!(usage.max_stored_bytes, Some(stored * 10));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_waits_for_its_write_rate_instead_of_failing() {
    let (mut clients, _) = storefront().await;
    quotas(&mut clients, Some(50), None).await;
    let chunk = |from: usize| {
        (from..from + 50)
            .map(|i| product(&format!("i{i}"), 100))
            .collect()
    };
    let started = std::time::Instant::now();
    let (answers, status) = run_import(
        &mut clients,
        import_messages(proto::ImportMode::Merge, vec![chunk(0), chunk(50)], None),
    )
    .await;
    assert!(status.is_none(), "{status:?}");
    assert_eq!(answers.len(), 3);
    // The first chunk takes the full bucket; the second waits a second.
    let took = started.elapsed();
    assert!(took >= std::time::Duration::from_millis(900), "{took:?}");
    let usage = usage(&mut clients).await;
    assert!(usage.import_waited_ms >= 900, "{usage:?}");
    assert_eq!(usage.refused_for_rate, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tenants_answers_are_budgeted_in_bytes_too() {
    let (mut clients, _) = storefront().await;
    for product in ["p1", "p2"] {
        clients
            .storefront
            .get_product(get(product, Vec::new()))
            .await
            .unwrap();
    }
    let both = tenant_stats(&mut clients).await;
    assert_eq!(both.kept, 2);
    assert!(both.kept_bytes > 0 && both.budget_bytes == 64 << 20);
    // Room for about one of the two: the least recently read goes.
    let one = both.kept_bytes / 2 + both.kept_bytes / 4;
    let set = clients
        .admin
        .set_tenant_settings(proto::SetTenantSettingsRequest {
            name: "acme".into(),
            settings: Some(proto::TenantSettings {
                max_answer_bytes: Some(one),
                ..Default::default()
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(set.in_effect.unwrap().max_answer_bytes, Some(one));
    let after = tenant_stats(&mut clients).await;
    assert_eq!((after.kept, after.budget_bytes), (1, one));
    assert!(after.kept_bytes <= one);
    let engine = clients
        .inspection
        .get_stats(proto::GetStatsRequest::default())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(engine.answer_bytes, after.kept_bytes);
    assert_eq!(engine.answer_bytes_cap, 1 << 30);
}

// ---- Shapes (#104) -------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn shapes_are_validated_registered_and_dropped() {
    let (mut clients, _) = storefront().await;
    let text = "DEFINE SHAPE medium (category, n) DESCRIPTION 'Size M' AS
  SELECT product.id, product.price FROM product
  WHERE product IN CATEGORY $category AND product.size = 'M'
  LIMIT $n";
    let validated = clients
        .shapes
        .validate_shape(proto::ValidateShapeRequest {
            tenant: "acme".into(),
            text: text.into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(validated.name, "medium");
    assert_eq!(validated.version, 0);
    assert_eq!(validated.description, "Size M");
    assert!(validated.kept);
    let params: Vec<_> = validated
        .params
        .iter()
        .map(|p| (p.name.as_str(), p.r#type()))
        .collect();
    assert_eq!(
        params,
        [
            ("category", proto::ParamType::Text),
            ("n", proto::ParamType::Integer)
        ]
    );
    let columns: Vec<_> = validated
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.r#type()))
        .collect();
    assert_eq!(
        columns,
        [
            ("id", proto::ColumnType::Text),
            ("price", proto::ColumnType::Money)
        ]
    );
    assert_eq!(validated.attributes, ["size"]);
    let cost = validated.cost.as_ref().unwrap();
    assert!(cost.kept);
    // 2 categories × 100 limits; a product is in 1 category.
    assert_eq!(cost.answers, Some(200));
    assert_eq!(cost.fan_out, Some(100));
    assert!(cost.bytes_per_answer > 0);
    assert!(cost.depends_on.iter().any(|d| d.contains("member list")));

    let registered = clients
        .shapes
        .register_shape(proto::RegisterShapeRequest {
            tenant: "acme".into(),
            text: text.into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert!(registered.version > 0 && registered.registered_at > 0);
    assert_eq!(registered.text, validated.text);

    // The value it names can't be renamed while it is registered.
    let refused = clients
        .writes
        .apply(apply(
            "rename-m",
            vec![Op::RenameEnumValue(proto::RenameEnumValue {
                attribute: "size".into(),
                from: "M".into(),
                to: "Medium".into(),
            })],
        ))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::FailedPrecondition, "{refused:?}");
    assert!(
        refused.message().contains("shape \"medium\""),
        "{refused:?}"
    );

    clients
        .shapes
        .drop_shape(proto::DropShapeRequest {
            tenant: "acme".into(),
            name: "medium".into(),
        })
        .await
        .unwrap();
    let again = clients
        .shapes
        .drop_shape(proto::DropShapeRequest {
            tenant: "acme".into(),
            name: "medium".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(again.code(), Code::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_shape_says_where_why_and_instead() {
    let (mut clients, _) = storefront().await;
    let text = "DEFINE SHAPE bad () AS
  SELECT * FROM product
  WHERE product.size = 'XL' OR PURCHASABLE";
    let refused = clients
        .shapes
        .register_shape(proto::RegisterShapeRequest {
            tenant: "acme".into(),
            text: text.into(),
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Code::InvalidArgument);
    assert!(refused.message().contains("^^^^"), "{}", refused.message());
    let Some(proto::error_detail::Reason::ShapeRefused(detail)) =
        server::error_detail(&refused).and_then(|d| d.reason)
    else {
        panic!("{refused:?}")
    };
    let problems: Vec<_> = detail
        .problems
        .iter()
        .map(|p| (p.message.as_str(), p.line, p.column))
        .collect();
    assert_eq!(
        problems,
        [
            ("'XL' is not a value of size", 3, 24),
            ("shapes can't combine conditions with OR", 3, 29),
            ("a shape's answer must be bounded", 3, 43),
        ]
    );
    assert!(detail.problems[1].why.contains("index"));
    assert!(detail.problems[1].instead.contains("IN"));
}

fn text(value: &str) -> proto::Value {
    proto::Value {
        kind: Some(proto::value::Kind::Text(value.into())),
    }
}

fn integer(value: i64) -> proto::Value {
    proto::Value {
        kind: Some(proto::value::Kind::Integer(value)),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_registered_shape_is_called_with_typed_values() {
    let (mut clients, _) = storefront().await;
    clients
        .shapes
        .register_shape(proto::RegisterShapeRequest {
            tenant: "acme".into(),
            text: "DEFINE SHAPE listing (category, page) AS
                     SELECT product.id, product.price, product.purchasable FROM product
                     WHERE product IN CATEGORY $category
                     PAGE $page SIZE 1"
                .into(),
        })
        .await
        .unwrap();
    let call = |params: Vec<(&str, proto::Value)>| proto::CallRequest {
        tenant: "acme".into(),
        shape: "listing".into(),
        params: params
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
        at_least: Vec::new(),
    };
    let answer = clients
        .storefront
        .call(call(vec![
            ("category", text("camisetas")),
            ("page", integer(0)),
        ]))
        .await
        .unwrap()
        .into_inner();
    assert!(answer.found && answer.has_next);
    assert!(answer.shape_version > 0);
    let names: Vec<_> = answer.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "price", "purchasable"]);
    assert_eq!(
        answer.rows[0].cells,
        [
            proto::Cell {
                value: Some(proto::cell::Value::Text("p1".into()))
            },
            proto::Cell {
                value: Some(proto::cell::Value::Money(proto::Price {
                    amount_minor: 1990,
                    currency: "BRL".into()
                }))
            },
            proto::Cell {
                value: Some(proto::cell::Value::Boolean(true))
            },
        ]
    );

    // A missing category is not an error: nothing found.
    let missing = clients
        .storefront
        .call(call(vec![("category", text("nope")), ("page", integer(0))]))
        .await
        .unwrap()
        .into_inner();
    assert!(!missing.found && missing.rows.is_empty());

    // Values are checked by name and type.
    for (params, expected) in [
        (
            vec![("category", text("camisetas"))],
            "parameter page is missing",
        ),
        (
            vec![("category", integer(1)), ("page", integer(0))],
            "parameter category: expected text, got integer",
        ),
        (
            vec![
                ("category", text("camisetas")),
                ("page", integer(0)),
                ("size", integer(3)),
            ],
            "shape listing has no parameter size",
        ),
        (
            vec![("category", text("camisetas")), ("page", integer(-1))],
            "the page must be 0 or more",
        ),
    ] {
        let refused = clients.storefront.call(call(params)).await.unwrap_err();
        assert_eq!(refused.code(), Code::InvalidArgument, "{refused:?}");
        assert!(refused.message().contains(expected), "{refused:?}");
    }

    // Read-your-writes: a call at the ack's version sees the write.
    let ack = clients
        .writes
        .apply(apply(
            "hide-p1",
            vec![Op::SetPrice(proto::SetPrice {
                sku: "p1-M".into(),
                price: Some(proto::Price {
                    amount_minor: 990,
                    currency: "BRL".into(),
                }),
            })],
        ))
        .await
        .unwrap()
        .into_inner();
    let mut request = call(vec![("category", text("camisetas")), ("page", integer(0))]);
    request.at_least = ack.version;
    let after = clients.storefront.call(request).await.unwrap().into_inner();
    assert_eq!(
        after.rows[0].cells[1].value,
        Some(proto::cell::Value::Money(proto::Price {
            amount_minor: 990,
            currency: "BRL".into()
        }))
    );

    let unknown = clients
        .storefront
        .call(proto::CallRequest {
            tenant: "acme".into(),
            shape: "nope".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), Code::NotFound);
}

#[tokio::test(flavor = "multi_thread")]
async fn shapes_and_the_schema_are_introspected() {
    let (mut clients, _) = storefront().await;
    let schema = clients
        .shapes
        .get_schema(proto::GetSchemaRequest {
            tenant: "acme".into(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        schema.attributes,
        [proto::AttributeRecord {
            name: "size".into(),
            kind: proto::AttributeKind::Enum as i32,
            scale: 0,
            values: vec!["M".into()],
        }]
    );

    clients
        .shapes
        .register_shape(proto::RegisterShapeRequest {
            tenant: "acme".into(),
            text: "DEFINE SHAPE medium (n) DESCRIPTION 'Size M' AS
                     SELECT * FROM product WHERE product.size = 'M' LIMIT $n"
                .into(),
        })
        .await
        .unwrap();
    let shapes = clients
        .shapes
        .list_shapes(proto::ListShapesRequest {
            tenant: "acme".into(),
        })
        .await
        .unwrap()
        .into_inner()
        .shapes;
    let listed: Vec<_> = shapes
        .iter()
        .map(|s| (s.name.as_str(), s.method.as_str(), s.built_in))
        .collect();
    assert_eq!(
        listed,
        [
            ("get_product", "Storefront.GetProduct", true),
            ("list_category_page", "Storefront.ListCategoryPage", true),
            ("related_block", "Storefront.RelatedBlock", true),
            ("facet_counts", "Storefront.FacetCounts", true),
            ("search_products", "Storefront.SearchProducts", true),
            ("medium", "Storefront.Call", false),
        ]
    );
    let medium = &shapes[5];
    assert_eq!(medium.description, "Size M");
    assert!(
        !medium.kept,
        "a search over the catalog is computed per call"
    );
    assert!(medium.version > 0 && medium.cost.is_none());
    assert_eq!(medium.columns.len(), 4);
    let search = &shapes[4];
    assert!(
        search
            .params
            .iter()
            .any(|p| p.r#type() == proto::ParamType::Sort)
    );
}
