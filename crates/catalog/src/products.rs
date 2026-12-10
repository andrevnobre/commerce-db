//! Products, their variants, prices, stock and availability, and related
//! products.
//!
//! Each write is a function on a [`Tx`], so that a request can compose
//! several in one batch ([`crate::writes`]); the `Catalog` methods are
//! shortcuts that run one in a batch of its own.

use std::collections::{BTreeMap, HashMap, HashSet};

use keys::TenantId;
use storage::{Snapshot, Storage};

use crate::attributes::{AttributeNames, dangling};
use crate::catalog::{Reader, Tx, View, check_name};
use crate::layout::{self, ProductKey};
use crate::model::{
    MAX_RELATED, Membership, OpResult, Price, Product, ProductInput, ProductSummary, Status,
    Variant, VariantSummary,
};
use crate::record::RecordType;
use crate::{Catalog, Error, Result, stored};

impl<S: Storage> Catalog<S> {
    /// Creates or replaces a product and its variants.
    ///
    /// Variants are matched by external id: one in `input` that the product
    /// has keeps its id, its stock, its availability and, if `price` is
    /// `None`, its price; one the product has that `input` lacks is deleted.
    /// The product's categories and related products are kept. Returns
    /// [`OpResult::Created`] or [`OpResult::Updated`].
    pub fn put_product(&self, tenant: TenantId, input: &ProductInput) -> Result<OpResult> {
        self.write(tenant, |tx| put_product(tx, input))
    }

    /// Deletes a product with its variants and every edge to or from it.
    pub fn delete_product(&self, tenant: TenantId, external_id: &str) -> Result<()> {
        self.write(tenant, |tx| delete_product(tx, external_id))
    }

    /// Sets a variant's price.
    pub fn set_price(&self, tenant: TenantId, sku: &str, price: &Price) -> Result<()> {
        self.write(tenant, |tx| set_price(tx, sku, price))
    }

    /// Adds `delta` to a variant's stock and returns the new stock. Unless
    /// `allow_negative`, a decrease that would take it below zero fails with
    /// [`Error::InsufficientStock`]; increases always apply.
    pub fn adjust_stock(
        &self,
        tenant: TenantId,
        sku: &str,
        delta: i64,
        allow_negative: bool,
    ) -> Result<i64> {
        self.write(tenant, |tx| adjust_stock(tx, sku, delta, allow_negative))
    }

    /// Offers a variant for sale, or withdraws it, whatever its stock.
    pub fn set_availability(&self, tenant: TenantId, sku: &str, available: bool) -> Result<()> {
        self.write(tenant, |tx| set_availability(tx, sku, available))
    }

    /// Shows `shown` in `product`'s related block at `position`, or moves it
    /// there if it is already shown.
    pub fn link_related(
        &self,
        tenant: TenantId,
        product: &str,
        shown: &str,
        position: u64,
    ) -> Result<()> {
        self.write(tenant, |tx| link_related(tx, product, shown, position))
    }

    /// Removes `shown` from `product`'s related block. Returns whether it
    /// was there.
    pub fn unlink_related(&self, tenant: TenantId, product: &str, shown: &str) -> Result<bool> {
        self.write(tenant, |tx| unlink_related(tx, product, shown))
    }

    /// Reads a product with its variants, categories and related products,
    /// from one scan of its keys.
    pub fn product(&self, tenant: TenantId, external_id: &str) -> Result<Option<Product>> {
        self.read(tenant)?.product(external_id)
    }

    /// The products whose related block shows `shown`: what a change to
    /// `shown` invalidates.
    pub fn shown_by(&self, tenant: TenantId, shown: &str) -> Result<Vec<String>> {
        self.read(tenant)?.shown_by(shown)
    }
}

impl<Sn: Snapshot> Reader<Sn> {
    /// Reads a product with its variants, categories and related products,
    /// from one scan of its keys.
    pub fn product(&self, external_id: &str) -> Result<Option<Product>> {
        let view = &self.view;
        let tenant = view.tenant();
        let Some(product) = view.product_id(external_id)? else {
            return Ok(None);
        };
        let mut names = AttributeNames::default();
        let mut header = None;
        let mut variants: BTreeMap<u64, Variant> = BTreeMap::new();
        let mut categories = Vec::new();
        let mut related = Vec::new();
        for (key, value) in view.scan(&layout::product_family(tenant, product))? {
            match ProductKey::decode(tenant, product, &key)? {
                ProductKey::Header => {
                    header = Some(stored::decode::<stored::ProductHeader>(&value)?);
                }
                ProductKey::Variant(v) => {
                    let variant: stored::Variant = stored::decode(&value)?;
                    variants.insert(
                        v,
                        Variant {
                            external_id: variant.external_id,
                            attributes: names.names(view, &variant.attributes)?,
                            price: None,
                            stock: 0,
                            available: true,
                        },
                    );
                }
                ProductKey::Price(v) => {
                    let price: stored::Price = stored::decode(&value)?;
                    variant_mut(&mut variants, v, &key)?.price = Some(Price {
                        amount_minor: price.amount_minor,
                        currency: price.currency,
                    });
                }
                ProductKey::Stock(v) => {
                    let stock: stored::Stock = stored::decode(&value)?;
                    variant_mut(&mut variants, v, &key)?.stock = stock.quantity;
                }
                ProductKey::Availability(v) => {
                    let availability: stored::Availability = stored::decode(&value)?;
                    variant_mut(&mut variants, v, &key)?.available = availability.available;
                }
                ProductKey::Category(category) => {
                    let membership: stored::Membership = stored::decode(&value)?;
                    categories.push(Membership {
                        category: view.category_record(category)?.external_id,
                        rank: membership.rank,
                    });
                }
                ProductKey::Related(shown) => {
                    let position = stored::decode::<stored::Related>(&value)?.position;
                    related.push((position, view.header(shown)?.external_id));
                }
            }
        }
        let header = header.ok_or_else(|| dangling("product", external_id))?;
        related.sort();
        Ok(Some(Product {
            status: status(header.status())?,
            attributes: names.names(view, &header.attributes)?,
            external_id: header.external_id,
            title: header.title,
            description: header.description,
            variants: variants.into_values().collect(),
            categories,
            related: related.into_iter().map(|(_, id)| id).collect(),
        }))
    }

    /// Reads what a product card shows, from one scan of the product's
    /// keys: no attribute names, categories or related products are looked
    /// up.
    pub fn summary(&self, external_id: &str) -> Result<Option<ProductSummary>> {
        let view = &self.view;
        let tenant = view.tenant();
        let Some(product) = view.product_id(external_id)? else {
            return Ok(None);
        };
        let mut header = None;
        let mut variants: BTreeMap<u64, VariantSummary> = BTreeMap::new();
        let missing = |key: &[u8]| Error::Corruption(format!("key {key:02X?} has no variant"));
        for (key, value) in view.scan(&layout::product_family(tenant, product))? {
            match ProductKey::decode(tenant, product, &key)? {
                ProductKey::Header => {
                    header = Some(stored::decode::<stored::ProductHeader>(&value)?);
                }
                ProductKey::Variant(v) => {
                    variants.insert(
                        v,
                        VariantSummary {
                            price: None,
                            stock: 0,
                            available: true,
                        },
                    );
                }
                ProductKey::Price(v) => {
                    let price: stored::Price = stored::decode(&value)?;
                    variants.get_mut(&v).ok_or_else(|| missing(&key))?.price = Some(Price {
                        amount_minor: price.amount_minor,
                        currency: price.currency,
                    });
                }
                ProductKey::Stock(v) => {
                    let stock: stored::Stock = stored::decode(&value)?;
                    variants.get_mut(&v).ok_or_else(|| missing(&key))?.stock = stock.quantity;
                }
                ProductKey::Availability(v) => {
                    let availability: stored::Availability = stored::decode(&value)?;
                    variants.get_mut(&v).ok_or_else(|| missing(&key))?.available =
                        availability.available;
                }
                ProductKey::Category(_) | ProductKey::Related(_) => {}
            }
        }
        let header = header.ok_or_else(|| dangling("product", external_id))?;
        Ok(Some(ProductSummary {
            status: status(header.status())?,
            external_id: header.external_id,
            title: header.title,
            variants: variants.into_values().collect(),
        }))
    }

    /// The products whose related block shows `shown`: what a change to
    /// `shown` invalidates.
    pub fn shown_by(&self, shown: &str) -> Result<Vec<String>> {
        let view = &self.view;
        let tenant = view.tenant();
        let product = view.require_product(shown)?;
        view.scan(&layout::related_rev_of(tenant, product))?
            .into_iter()
            .map(|(key, _)| {
                let shown_by = layout::decode_related_rev(tenant, &key)?;
                Ok(view.header(shown_by)?.external_id)
            })
            .collect()
    }
}

pub(crate) fn put_product<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    input: &ProductInput,
) -> Result<OpResult> {
    check_name("product id", &input.external_id)?;
    if input.variants.is_empty() {
        return Err(Error::Invalid(format!(
            "product {:?} has no variants; a product without options has one",
            input.external_id
        )));
    }
    let mut skus = HashSet::new();
    for variant in &input.variants {
        check_name("variant id", &variant.external_id)?;
        if !skus.insert(variant.external_id.as_str()) {
            return Err(Error::Invalid(format!(
                "variant {:?} appears twice",
                variant.external_id
            )));
        }
        if let Some(price) = &variant.price {
            check_price(price)?;
        }
    }

    let tenant = tx.view.tenant();
    let attributes = tx.view.resolve_attributes(&input.attributes)?;
    let variant_attributes = input
        .variants
        .iter()
        .map(|variant| tx.view.resolve_attributes(&variant.attributes))
        .collect::<Result<Vec<_>>>()?;

    // The product's id, and the variants it has now by external id.
    let (product, mut next_variant, mut existing, result) =
        match tx.view.product_id(&input.external_id)? {
            Some(product) => {
                let header = tx.view.header(product)?;
                let mut existing = HashMap::new();
                for (key, value) in tx.view.scan(&layout::product_family(tenant, product))? {
                    if let ProductKey::Variant(v) = ProductKey::decode(tenant, product, &key)? {
                        let variant: stored::Variant = stored::decode(&value)?;
                        existing.insert(variant.external_id, (v, variant.document));
                    }
                }
                (product, header.next_variant, existing, OpResult::Updated)
            }
            None => (
                tx.allocate(RecordType::Product)?,
                1,
                HashMap::new(),
                OpResult::Created,
            ),
        };

    for (variant, attributes) in input.variants.iter().zip(variant_attributes) {
        let (v, document) = match existing.remove(&variant.external_id) {
            Some(found) => found,
            None => {
                let sku_key = layout::variant_by_external_id(tenant, &variant.external_id);
                if tx.view.exists(&sku_key)? {
                    return Err(Error::AlreadyExists(format!(
                        "variant {:?} belongs to another product",
                        variant.external_id
                    )));
                }
                let v = next_variant;
                next_variant += 1;
                tx.put(
                    sku_key,
                    &stored::VariantRef {
                        product,
                        variant: v,
                    },
                )?;
                (v, tx.allocate(RecordType::Documents)?)
            }
        };
        tx.put(
            ProductKey::Variant(v).encode(tenant, product),
            &stored::Variant {
                external_id: variant.external_id.clone(),
                attributes,
                document,
            },
        )?;
        if let Some(price) = &variant.price {
            tx.put(
                ProductKey::Price(v).encode(tenant, product),
                &stored_price(price),
            )?;
        }
    }

    // What is left of `existing` was dropped from the product.
    for (sku, (v, _)) in existing {
        tx.delete(layout::variant_by_external_id(tenant, &sku))?;
        for key in [
            ProductKey::Variant(v),
            ProductKey::Price(v),
            ProductKey::Stock(v),
            ProductKey::Availability(v),
        ] {
            tx.delete(key.encode(tenant, product))?;
        }
    }

    tx.put(
        ProductKey::Header.encode(tenant, product),
        &stored::ProductHeader {
            external_id: input.external_id.clone(),
            status: stored_status(input.status).into(),
            title: input.title.clone(),
            description: input.description.clone(),
            attributes,
            next_variant,
        },
    )?;
    tx.put(
        layout::product_by_external_id(tenant, &input.external_id),
        &stored::IdRef { id: product },
    )?;
    Ok(result)
}

pub(crate) fn delete_product<Sn: Snapshot>(tx: &mut Tx<'_, Sn>, external_id: &str) -> Result<()> {
    let tenant = tx.view.tenant();
    let product = tx.view.require_product(external_id)?;
    for (key, value) in tx.view.scan(&layout::product_family(tenant, product))? {
        match ProductKey::decode(tenant, product, &key)? {
            ProductKey::Variant(_) => {
                let variant: stored::Variant = stored::decode(&value)?;
                tx.delete(layout::variant_by_external_id(tenant, &variant.external_id))?;
            }
            ProductKey::Category(category) => {
                let membership: stored::Membership = stored::decode(&value)?;
                tx.delete(layout::category_member(
                    tenant,
                    category,
                    membership.rank,
                    product,
                ))?;
            }
            ProductKey::Related(shown) => {
                tx.delete(layout::related_rev(tenant, shown, product))?;
            }
            ProductKey::Header
            | ProductKey::Price(_)
            | ProductKey::Stock(_)
            | ProductKey::Availability(_) => {}
        }
        tx.delete(key.to_vec())?;
    }
    // Other products' related blocks that show this one.
    for (key, _) in tx.view.scan(&layout::related_rev_of(tenant, product))? {
        let shown_by = layout::decode_related_rev(tenant, &key)?;
        tx.delete(ProductKey::Related(product).encode(tenant, shown_by))?;
        tx.delete(key.to_vec())?;
    }
    tx.delete(layout::product_by_external_id(tenant, external_id))
}

pub(crate) fn set_price<Sn: Snapshot>(tx: &mut Tx<'_, Sn>, sku: &str, price: &Price) -> Result<()> {
    check_price(price)?;
    let variant = tx.view.require_variant(sku)?;
    tx.put(
        ProductKey::Price(variant.variant).encode(tx.view.tenant(), variant.product),
        &stored_price(price),
    )
}

pub(crate) fn adjust_stock<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    sku: &str,
    delta: i64,
    allow_negative: bool,
) -> Result<i64> {
    let variant = tx.view.require_variant(sku)?;
    let key = ProductKey::Stock(variant.variant).encode(tx.view.tenant(), variant.product);
    let stock = tx
        .view
        .get::<stored::Stock>(&key)?
        .map_or(0, |stock| stock.quantity);
    let quantity = stock
        .checked_add(delta)
        .ok_or_else(|| Error::Invalid(format!("stock of {sku:?} would overflow")))?;
    if delta < 0 && quantity < 0 && !allow_negative {
        return Err(Error::InsufficientStock {
            sku: sku.to_owned(),
            stock,
        });
    }
    tx.put(key, &stored::Stock { quantity })?;
    Ok(quantity)
}

pub(crate) fn set_availability<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    sku: &str,
    available: bool,
) -> Result<()> {
    let variant = tx.view.require_variant(sku)?;
    let key = ProductKey::Availability(variant.variant).encode(tx.view.tenant(), variant.product);
    // No key means available, so making a variant available removes it.
    if available {
        tx.delete(key)
    } else {
        tx.put(key, &stored::Availability { available })
    }
}

pub(crate) fn link_related<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    product: &str,
    shown: &str,
    position: u64,
) -> Result<()> {
    let tenant = tx.view.tenant();
    let from = tx.view.require_product(product)?;
    let to = tx.view.require_product(shown)?;
    if from == to {
        return Err(Error::Invalid(format!(
            "product {product:?} cannot be related to itself"
        )));
    }
    let key = ProductKey::Related(to).encode(tenant, from);
    if !tx.view.exists(&key)? && tx.view.related_count(from)? >= MAX_RELATED {
        return Err(Error::Invalid(format!(
            "product {product:?} already shows {MAX_RELATED} related products"
        )));
    }
    tx.put(key, &stored::Related { position })?;
    tx.put_empty(layout::related_rev(tenant, to, from))
}

pub(crate) fn unlink_related<Sn: Snapshot>(
    tx: &mut Tx<'_, Sn>,
    product: &str,
    shown: &str,
) -> Result<bool> {
    let tenant = tx.view.tenant();
    let from = tx.view.require_product(product)?;
    let to = tx.view.require_product(shown)?;
    let key = ProductKey::Related(to).encode(tenant, from);
    if !tx.view.exists(&key)? {
        return Ok(false);
    }
    tx.delete(key)?;
    tx.delete(layout::related_rev(tenant, to, from))?;
    Ok(true)
}

fn variant_mut<'a>(
    variants: &'a mut BTreeMap<u64, Variant>,
    v: u64,
    key: &[u8],
) -> Result<&'a mut Variant> {
    // A variant's own key sorts before its price, stock and availability.
    variants
        .get_mut(&v)
        .ok_or_else(|| Error::Corruption(format!("key {key:02X?} has no variant")))
}

fn check_price(price: &Price) -> Result<()> {
    let currency = price.currency.as_bytes();
    if currency.len() != 3 || !currency.iter().all(u8::is_ascii_uppercase) {
        return Err(Error::Invalid(format!(
            "currency {:?} is not an ISO 4217 code",
            price.currency
        )));
    }
    Ok(())
}

fn stored_price(price: &Price) -> stored::Price {
    stored::Price {
        amount_minor: price.amount_minor,
        currency: price.currency.clone(),
    }
}

fn stored_status(status: Status) -> stored::Status {
    match status {
        Status::Draft => stored::Status::Draft,
        Status::Active => stored::Status::Active,
        Status::Archived => stored::Status::Archived,
    }
}

fn status(status: stored::Status) -> Result<Status> {
    match status {
        stored::Status::Draft => Ok(Status::Draft),
        stored::Status::Active => Ok(Status::Active),
        stored::Status::Archived => Ok(Status::Archived),
        stored::Status::Unknown => Err(Error::Corruption("product has unknown status".into())),
    }
}

impl<Sn: Snapshot> View<Sn> {
    pub(crate) fn product_id(&self, external_id: &str) -> Result<Option<u64>> {
        let key = layout::product_by_external_id(self.tenant(), external_id);
        Ok(self.get::<stored::IdRef>(&key)?.map(|found| found.id))
    }

    pub(crate) fn require_product(&self, external_id: &str) -> Result<u64> {
        self.product_id(external_id)?
            .ok_or_else(|| Error::NotFound(format!("product {external_id:?}")))
    }

    fn require_variant(&self, sku: &str) -> Result<stored::VariantRef> {
        self.get(&layout::variant_by_external_id(self.tenant(), sku))?
            .ok_or_else(|| Error::NotFound(format!("variant {sku:?}")))
    }

    pub(crate) fn header(&self, product: u64) -> Result<stored::ProductHeader> {
        self.get(&ProductKey::Header.encode(self.tenant(), product))?
            .ok_or_else(|| dangling("product id", &product.to_string()))
    }

    fn related_count(&self, product: u64) -> Result<usize> {
        let tenant = self.tenant();
        let mut count = 0;
        for (key, _) in self.scan(&layout::product_family(tenant, product))? {
            if let ProductKey::Related(_) = ProductKey::decode(tenant, product, &key)? {
                count += 1;
            }
        }
        Ok(count)
    }
}
