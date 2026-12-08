//! A built-in shape against the same shape registered in the shape
//! language, read through the server as a client reads them (#108): kept
//! answers, over gRPC on loopback, in alternating calls.
//!
//! ```text
//! cargo run --release -p server --example call_latency [-- CALLS]
//! ```

use std::time::Instant;

use catalog::{Catalog, CategoryInput, Price, ProductInput, Status, VariantInput};
use measure::{Histogram, short};
use server::proto::storefront_client::StorefrontClient;
use server::proto::{self, value::Kind};
use server::{Service, bind};
use storage::MemoryStorage;
use tonic::metadata::MetadataValue;

const TOKEN: &str = "call-latency-example-token-0123456789";

#[tokio::main]
async fn main() {
    let calls: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(20_000);
    let catalog = Catalog::new(MemoryStorage::new());
    let t = catalog.create_tenant("acme").unwrap();
    catalog
        .put_category(
            t,
            &CategoryInput {
                external_id: "c".into(),
                name: "C".into(),
                slug: "c".into(),
                parent: None,
                rank: 0,
            },
        )
        .unwrap();
    for i in 0..48u64 {
        let id = format!("p{i}");
        catalog
            .put_product(
                t,
                &ProductInput {
                    external_id: id.clone(),
                    status: Status::Active,
                    title: format!("Product number {i}"),
                    description: String::new(),
                    attributes: Default::default(),
                    variants: vec![VariantInput {
                        external_id: format!("{id}-v"),
                        attributes: Default::default(),
                        price: Some(Price {
                            amount_minor: 1000 + i,
                            currency: "BRL".into(),
                        }),
                    }],
                },
            )
            .unwrap();
        catalog.link_category(t, &id, "c", i).unwrap();
    }
    let engine = shapes::Engine::new(catalog);
    engine
        .register_shape(
            t,
            "DEFINE SHAPE listing (category, page, size) AS
               SELECT * FROM product WHERE product IN CATEGORY $category
               PAGE $page SIZE $size",
        )
        .unwrap();
    let service = Service::new(engine);
    service.bootstrap(Some(TOKEN)).unwrap();
    let (listener, addr) = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    tokio::spawn(service.serve(listener));
    let channel = tonic::transport::Channel::from_shared(format!("http://{addr}"))
        .unwrap()
        .connect()
        .await
        .unwrap();
    let bearer: MetadataValue<_> = format!("Bearer {TOKEN}").parse().unwrap();
    let mut client =
        StorefrontClient::with_interceptor(channel, move |mut request: tonic::Request<()>| {
            request
                .metadata_mut()
                .insert("authorization", bearer.clone());
            Ok(request)
        });
    let built_in = || proto::ListCategoryPageRequest {
        tenant: "acme".into(),
        category: "c".into(),
        page: 0,
        size: 24,
        at_least: Vec::new(),
    };
    let value = |kind| proto::Value { kind: Some(kind) };
    let registered = || proto::CallRequest {
        tenant: "acme".into(),
        shape: "listing".into(),
        params: [
            ("category".to_owned(), value(Kind::Text("c".into()))),
            ("page".to_owned(), value(Kind::Integer(0))),
            ("size".to_owned(), value(Kind::Integer(24))),
        ]
        .into(),
        at_least: Vec::new(),
    };
    // Warm: both answers kept, connections up.
    for _ in 0..1_000 {
        client.list_category_page(built_in()).await.unwrap();
        client.call(registered()).await.unwrap();
    }
    let (mut a, mut b) = (Histogram::default(), Histogram::default());
    for _ in 0..calls {
        let start = Instant::now();
        client.list_category_page(built_in()).await.unwrap();
        a.record(start.elapsed());
        let start = Instant::now();
        client.call(registered()).await.unwrap();
        b.record(start.elapsed());
    }
    println!("{calls} calls each, a page of 24 cards, kept:");
    println!("{:<28} {:>9} {:>9} {:>9}", "", "p50", "p90", "p99");
    for (name, h) in [("ListCategoryPage", &a), ("Call(listing)", &b)] {
        println!(
            "{:<28} {:>9} {:>9} {:>9}",
            name,
            short(h.quantile(0.5)),
            short(h.quantile(0.9)),
            short(h.quantile(0.99))
        );
    }
    println!(
        "Call ÷ ListCategoryPage: p50 {:.2}, p99 {:.2}",
        b.quantile(0.5).as_secs_f64() / a.quantile(0.5).as_secs_f64(),
        b.quantile(0.99).as_secs_f64() / a.quantile(0.99).as_secs_f64()
    );
}
