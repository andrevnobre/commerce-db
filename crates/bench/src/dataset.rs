//! The data: a generated catalog written through the `catalog` crate, with
//! every batch it sends to the storage recorded.
//!
//! Recording keeps the keys and batches real — product records, category
//! members, posting blocks, term lists, idempotency records — while the
//! replay times only the storage: the catalog's reads and encoding happen
//! once, here, and not in the measured loop.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use catalog::{
    AttributeKind, AttributeValue, Catalog, CategoryInput, Clock, ImportMode, Link, Price,
    ProductInput, Request, Status, TenantId, VariantInput, WriteOp,
};
use measure::{Rng, Zipf};
use storage::{
    Bytes, Direction, KeyRange, MemorySnapshot, MemoryStorage, Op, SeqNo, Snapshot as _, Storage,
    WriteBatch,
};

use crate::{Config, Result};

/// Operations per request while loading, as an import would send them.
const LOAD_OPS: usize = 64;

/// Leaf categories per root.
const CHILDREN: usize = 5;

const COLORS: [&str; 12] = [
    "black", "white", "red", "blue", "green", "yellow", "grey", "navy", "pink", "brown", "beige",
    "orange",
];
const SIZES: [&str; 6] = ["PP", "P", "M", "G", "GG", "XG"];
const MATERIALS: [&str; 8] = [
    "cotton",
    "linen",
    "wool",
    "silk",
    "polyester",
    "denim",
    "leather",
    "viscose",
];
const WORDS: [&str; 48] = [
    "camiseta",
    "shirt",
    "calça",
    "trousers",
    "vestido",
    "dress",
    "jaqueta",
    "jacket",
    "tênis",
    "sneakers",
    "bolsa",
    "bag",
    "básica",
    "basic",
    "clássica",
    "classic",
    "slim",
    "regular",
    "oversized",
    "listrada",
    "striped",
    "estampada",
    "printed",
    "algodão",
    "cotton",
    "linho",
    "linen",
    "verão",
    "summer",
    "inverno",
    "winter",
    "esportiva",
    "sport",
    "casual",
    "social",
    "formal",
    "infantil",
    "kids",
    "feminina",
    "women",
    "masculina",
    "men",
    "confortável",
    "comfortable",
    "leve",
    "light",
    "premium",
    "essential",
];

/// The batches a catalog sent to its storage, and the state they left.
#[derive(Debug, Clone)]
pub struct Recording {
    /// Creating the tenant, declaring attributes, and importing the catalog,
    /// [`LOAD_OPS`] operations per request.
    pub load: Vec<WriteBatch>,
    /// Storefront-sized writes after the load, one request each: price
    /// changes, stock decrements and rank changes in a category.
    pub updates: Vec<WriteBatch>,
    /// Every live key and value after the last batch, in key order.
    pub live: Vec<(Bytes, Bytes)>,
    /// The operations behind the load: the schema, then the catalog, for
    /// measuring an import through the catalog itself.
    pub schema_ops: Vec<WriteOp>,
    /// The same.
    pub catalog_ops: Vec<WriteOp>,
}

impl Recording {
    /// Generates the catalog `config` describes and records its batches.
    pub fn generate(config: &Config) -> Result<Recording> {
        let catalog = Catalog::with_clock(Recorder::default(), Ticking::default());
        let mut generator = Generator::new(config);
        let tenant = catalog.create_tenant("bench")?;
        let schema_ops = generator.schema();
        for (n, op) in schema_ops.iter().enumerate() {
            catalog.apply(tenant, &request("schema", n, vec![op.clone()]))?;
        }
        let ops = generator.catalog();
        let catalog_ops = ops.clone();
        for (n, chunk) in ops.chunks(LOAD_OPS).enumerate() {
            catalog.apply(tenant, &request("load", n, chunk.to_vec()))?;
        }
        let load = catalog.storage().take();
        generator.updates(&catalog, tenant, config.updates)?;
        let updates = catalog.storage().take();
        let live = catalog
            .storage()
            .inner
            .snapshot()?
            .scan(&KeyRange::all(), Direction::Forward)
            .collect::<storage::Result<_>>()?;
        Ok(Recording {
            load,
            updates,
            live,
            schema_ops,
            catalog_ops,
        })
    }

    /// Bytes the caller asked to write: each put's key and value, each
    /// deletion's key, over every batch. The base of write amplification.
    pub fn logical_bytes(&self) -> u64 {
        self.load
            .iter()
            .chain(&self.updates)
            .flat_map(|batch| batch.ops())
            .map(|op| match op {
                Op::Put { key, value } => key.len() + value.len(),
                Op::Delete { key } => key.len(),
            } as u64)
            .sum()
    }

    /// Bytes of the live keys and values: the base of space amplification.
    pub fn live_bytes(&self) -> u64 {
        self.live
            .iter()
            .map(|(key, value)| (key.len() + value.len()) as u64)
            .sum()
    }
}

fn request(phase: &str, n: usize, ops: Vec<WriteOp>) -> Request {
    let idempotency_key = format!("{phase}-{n}");
    Request {
        idempotency_key,
        ops,
    }
}

/// The schema and catalog of `recording` imported into a new catalog on
/// `storage`, in chunks of `chunk` operations, then imported again
/// unchanged, as a nightly re-sync would: how long each took.
pub fn import<S: Storage>(
    recording: &Recording,
    storage: S,
    chunk: usize,
) -> Result<(Duration, Duration, u64)> {
    let catalog = Catalog::with_clock(storage, Ticking::default());
    let tenant = catalog.create_tenant("bench")?;
    for (n, op) in recording.schema_ops.iter().enumerate() {
        catalog.apply(tenant, &request("schema", n, vec![op.clone()]))?;
    }
    let mut times = Vec::new();
    let mut chunks = 0;
    for id in ["first", "resync"] {
        let start = std::time::Instant::now();
        let mut import = catalog.begin_import(tenant, id, ImportMode::Merge)?;
        for ops in recording.catalog_ops.chunks(chunk) {
            catalog.import_chunk(&mut import, ops.to_vec())?;
        }
        chunks = import.chunks();
        catalog.finish_import(import, None)?;
        times.push(start.elapsed());
    }
    Ok((times[0], times[1], chunks))
}

/// A clock that starts at a fixed instant and moves 1 ms each time it is
/// read. The catalog puts times in some keys (products sort by newest), so
/// the system clock would make every recording's keys different.
#[derive(Debug, Default)]
struct Ticking(AtomicU64);

impl Clock for Ticking {
    fn now(&self) -> SystemTime {
        /// 2026-01-01T00:00:00Z.
        const START: u64 = 1_767_225_600;
        let tick = self.0.fetch_add(1, Ordering::Relaxed);
        SystemTime::UNIX_EPOCH + Duration::from_secs(START) + Duration::from_millis(tick)
    }
}

/// A storage that keeps everything in memory and records each batch it is
/// given.
#[derive(Debug, Default)]
struct Recorder {
    inner: MemoryStorage,
    batches: Mutex<Vec<WriteBatch>>,
}

impl Recorder {
    /// The batches recorded since the last call.
    fn take(&self) -> Vec<WriteBatch> {
        std::mem::take(&mut self.batches.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Storage for Recorder {
    type Snapshot = MemorySnapshot;

    fn write(&self, batch: WriteBatch) -> storage::Result<SeqNo> {
        let mut batches = self.batches.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = self.inner.write(batch.clone())?;
        if !batch.is_empty() {
            batches.push(batch);
        }
        Ok(seq)
    }

    fn snapshot(&self) -> storage::Result<MemorySnapshot> {
        self.inner.snapshot()
    }
}

/// What the generated catalog holds, so updates can name real records.
struct Generator {
    rng: Rng,
    products: usize,
    per_category: usize,
    /// Per product: its variants' SKUs.
    skus: Vec<Vec<String>>,
}

impl Generator {
    fn new(config: &Config) -> Generator {
        Generator {
            rng: Rng::new(config.seed),
            products: config.products,
            per_category: config.per_category,
            skus: Vec::new(),
        }
    }

    fn leaves(&self) -> usize {
        self.products.div_ceil(self.per_category)
    }

    fn category_of(&self, product: usize) -> String {
        leaf(product / self.per_category)
    }

    /// The attributes, each declared and given its values in its own
    /// request, as an admin would.
    fn schema(&self) -> Vec<WriteOp> {
        let mut ops = vec![
            define("color", AttributeKind::Enum),
            define("size", AttributeKind::Enum),
            define("material", AttributeKind::EnumSet),
            define("weight", AttributeKind::Integer { scale: 2 }),
            define("gift", AttributeKind::Bool),
            define("care", AttributeKind::Text),
        ];
        for (attribute, values) in [
            ("color", &COLORS[..]),
            ("size", &SIZES[..]),
            ("material", &MATERIALS[..]),
        ] {
            ops.extend(values.iter().map(|value| WriteOp::AddEnumValue {
                attribute: attribute.into(),
                value: (*value).into(),
            }));
        }
        ops
    }

    /// Categories two levels deep, then every product with its variants,
    /// stock, category and two related products.
    fn catalog(&mut self) -> Vec<WriteOp> {
        let mut ops = Vec::new();
        let leaves = self.leaves();
        for root in 0..leaves.div_ceil(CHILDREN) {
            ops.push(WriteOp::PutCategory(CategoryInput {
                external_id: format!("r{root}"),
                name: format!("Department {root}"),
                slug: format!("r{root}"),
                parent: None,
                rank: root as u64,
            }));
        }
        for c in 0..leaves {
            ops.push(WriteOp::PutCategory(CategoryInput {
                external_id: leaf(c),
                name: format!("Category {c}"),
                slug: leaf(c),
                parent: Some(format!("r{}", c / CHILDREN)),
                rank: (c % CHILDREN) as u64,
            }));
        }
        for i in 0..self.products {
            let product = self.product(i);
            let skus: Vec<String> = product
                .variants
                .iter()
                .map(|variant| variant.external_id.clone())
                .collect();
            ops.push(WriteOp::UpsertProduct(product));
            for sku in &skus {
                ops.push(WriteOp::AdjustStock {
                    sku: sku.clone(),
                    delta: 1 + self.rng.below(200) as i64,
                    allow_negative: false,
                });
            }
            self.skus.push(skus);
            ops.push(WriteOp::Link(Link::InCategory {
                product: product_id(i),
                category: self.category_of(i),
                rank: (i % self.per_category) as u64,
            }));
        }
        for i in 0..self.products {
            for position in 0..2 {
                let shown = self.rng.below(self.products);
                if shown != i {
                    ops.push(WriteOp::Link(Link::RelatedTo {
                        product: product_id(i),
                        shown: product_id(shown),
                        position,
                    }));
                }
            }
        }
        ops
    }

    fn product(&mut self, i: usize) -> ProductInput {
        let title_words = 3 + self.rng.below(3);
        let title = self.words(title_words);
        let description_words = 12 + self.rng.below(20);
        let description = self.words(description_words);
        let materials: BTreeSet<String> = (0..1 + self.rng.below(2))
            .map(|_| MATERIALS[self.rng.below(MATERIALS.len())].to_owned())
            .collect();
        let attributes = [
            (
                "color".to_owned(),
                AttributeValue::Enum(COLORS[self.rng.below(COLORS.len())].into()),
            ),
            ("material".to_owned(), AttributeValue::EnumSet(materials)),
            (
                "weight".to_owned(),
                AttributeValue::Integer(10 + self.rng.below(5_000) as i64),
            ),
            (
                "gift".to_owned(),
                AttributeValue::Bool(self.rng.below(4) == 0),
            ),
            ("care".to_owned(), AttributeValue::Text(self.words(6))),
        ]
        .into();
        let first = self.rng.below(SIZES.len());
        let count = (1 + self.rng.below(4)).min(SIZES.len() - first);
        let variants = SIZES[first..first + count]
            .iter()
            .map(|size| VariantInput {
                external_id: format!("{}-{size}", product_id(i)),
                attributes: [("size".to_owned(), AttributeValue::Enum((*size).into()))].into(),
                price: Some(brl(1_000 + self.rng.below(49_000) as u64)),
            })
            .collect();
        ProductInput {
            external_id: product_id(i),
            status: Status::Active,
            title,
            description,
            attributes,
            variants,
        }
    }

    fn words(&mut self, n: usize) -> String {
        (0..n)
            .map(|_| WORDS[self.rng.below(WORDS.len())])
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `count` storefront writes, one request each, on products picked with
    /// the skew of real traffic: 6 in 10 change a price, 3 sell one unit,
    /// and 1 moves a product to another rank in its category — the write
    /// that deletes one listing key and puts another (`docs/design.md` §15).
    fn updates(
        &mut self,
        catalog: &Catalog<Recorder>,
        tenant: TenantId,
        count: usize,
    ) -> Result<()> {
        let zipf = Zipf::new(self.products, 1.0, &mut self.rng);
        for n in 0..count {
            let i = zipf.sample(&mut self.rng);
            let skus = &self.skus[i];
            let sku = skus[self.rng.below(skus.len())].clone();
            let op = match self.rng.below(10) {
                0..6 => WriteOp::SetPrice {
                    sku,
                    price: brl(1_000 + self.rng.below(49_000) as u64),
                },
                6..9 => WriteOp::AdjustStock {
                    sku,
                    delta: -1,
                    allow_negative: true,
                },
                _ => WriteOp::Link(Link::InCategory {
                    product: product_id(i),
                    category: self.category_of(i),
                    rank: self.rng.below(self.per_category) as u64,
                }),
            };
            catalog.apply(tenant, &request("update", n, vec![op]))?;
        }
        Ok(())
    }
}

fn define(name: &str, kind: AttributeKind) -> WriteOp {
    WriteOp::DefineAttribute {
        name: name.into(),
        kind,
    }
}

fn leaf(c: usize) -> String {
    format!("c{c}")
}

fn product_id(i: usize) -> String {
    format!("p{i}")
}

fn brl(amount_minor: u64) -> Price {
    Price {
        amount_minor,
        currency: "BRL".into(),
    }
}
