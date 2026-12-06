//! The server end to end: generated clients against a server on a free
//! port.

use std::collections::HashMap;

use server::proto::admin_client::AdminClient;
use server::proto::inspection_client::InspectionClient;
use server::proto::invalidations_client::InvalidationsClient;
use server::proto::storefront_client::StorefrontClient;
use server::proto::writes_client::WritesClient;
use server::proto::{self, write_op::Op};
use server::{Service, bind};
use storage::MemoryStorage;
use tonic::Code;
use tonic::transport::Channel;

struct Clients {
    storefront: StorefrontClient<Channel>,
    writes: WritesClient<Channel>,
    admin: AdminClient<Channel>,
    invalidations: InvalidationsClient<Channel>,
    inspection: InspectionClient<Channel>,
}

/// A server on a free port, and clients connected to it.
async fn start() -> Clients {
    let (listener, addr) = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    tokio::spawn(Service::on(MemoryStorage::new()).serve(listener));
    let channel = Channel::from_shared(format!("http://{addr}"))
        .unwrap()
        .connect()
        .await
        .unwrap();
    Clients {
        storefront: StorefrontClient::new(channel.clone()),
        writes: WritesClient::new(channel.clone()),
        admin: AdminClient::new(channel.clone()),
        invalidations: InvalidationsClient::new(channel.clone()),
        inspection: InspectionClient::new(channel),
    }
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
    let mut clients = start().await;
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
        settings: Some(proto::TenantSettings { max_answers }),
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
        Service::on(storage)
    };
    use server::proto::admin_server::Admin;
    use server::proto::storefront_server::Storefront;
    {
        let service = serve(dir.path());
        service
            .create_tenant(tonic::Request::new(proto::CreateTenantRequest {
                name: "acme".into(),
            }))
            .await
            .unwrap();
        service
            .set_tenant_settings(tonic::Request::new(settings(Some(5))))
            .await
            .unwrap();
        service
            .set_tenant_status(tonic::Request::new(status(proto::TenantStatus::Suspended)))
            .await
            .unwrap();
    }
    let service = serve(dir.path());
    let info = service
        .get_tenant(tonic::Request::new(proto::GetTenantRequest {
            name: "acme".into(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(info.status(), proto::TenantStatus::Suspended);
    assert_eq!(info.settings.unwrap().max_answers, Some(5));
    assert_eq!(info.config_version, 3);
    let refused = service
        .get_product(tonic::Request::new(get("p1", Vec::new())))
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
