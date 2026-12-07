//! The Shapes service: registered shapes validated, registered and
//! dropped (`docs/design.md` §14, *Registering shapes*).

use std::collections::HashMap;
use std::sync::Arc;

use catalog::{Role, TenantId};
use shapes::registered::{self, Cell, Definition, Input, ParamKind, Registered};
use storage::Storage;
use tonic::{Request as Call, Response, Status};

use crate::proto::shapes_server::Shapes;
use crate::{Inner, Service, auth, convert, failure, proto};

#[tonic::async_trait]
impl<S: Storage + 'static> Shapes for Service<S> {
    async fn list_shapes(
        &self,
        call: Call<proto::ListShapesRequest>,
    ) -> Result<Response<proto::ListShapesResponse>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            let tenant = service.managed(caller, Role::Read, &request.tenant)?;
            let mut shapes = built_in();
            for registered in service
                .engine
                .shapes(tenant)
                .map_err(failure::from_shapes)?
            {
                shapes.push(match registered {
                    Registered::Ready {
                        definition,
                        version,
                        registered_at,
                    } => info(&definition, version, registered_at),
                    Registered::Broken {
                        name,
                        text,
                        version,
                        refused,
                    } => proto::ShapeInfo {
                        problems: failure::problems(&text, &refused),
                        method: "Storefront.Call".into(),
                        answer: "CallResponse".into(),
                        name,
                        text,
                        version,
                        ..Default::default()
                    },
                });
            }
            Ok(Response::new(proto::ListShapesResponse { shapes }))
        })
        .await
    }

    async fn get_schema(
        &self,
        call: Call<proto::GetSchemaRequest>,
    ) -> Result<Response<proto::GetSchemaResponse>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            let tenant = service.managed(caller, Role::Read, &request.tenant)?;
            let attributes = service
                .engine
                .catalog()
                .read(tenant)
                .and_then(|reader| reader.attributes())
                .map_err(failure::from_catalog)?;
            Ok(Response::new(proto::GetSchemaResponse {
                attributes: attributes.into_iter().map(convert::attribute_def).collect(),
            }))
        })
        .await
    }

    async fn validate_shape(
        &self,
        call: Call<proto::ValidateShapeRequest>,
    ) -> Result<Response<proto::ShapeInfo>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            let tenant = service.managed(caller, Role::Validate, &request.tenant)?;
            let definition = service
                .engine
                .validate_shape(tenant, &request.text)
                .map_err(|error| failure::from_shape_text(&request.text, error))?;
            let mut info = info(&definition, 0, 0);
            info.cost = Some(cost(service, tenant, &definition)?);
            Ok(Response::new(info))
        })
        .await
    }

    async fn register_shape(
        &self,
        call: Call<proto::RegisterShapeRequest>,
    ) -> Result<Response<proto::ShapeInfo>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            let tenant = service.managed(caller, Role::Register, &request.tenant)?;
            let (definition, version) = service
                .engine
                .register_shape(tenant, &request.text)
                .map_err(|error| failure::from_shape_text(&request.text, error))?;
            let registered_at = match service.engine.shape(tenant, &definition.name) {
                Ok(Some(shapes::registered::Registered::Ready { registered_at, .. })) => {
                    registered_at
                }
                _ => 0,
            };
            let mut info = info(&definition, version, registered_at);
            info.cost = Some(cost(service, tenant, &definition)?);
            Ok(Response::new(info))
        })
        .await
    }

    async fn drop_shape(
        &self,
        call: Call<proto::DropShapeRequest>,
    ) -> Result<Response<proto::DropShapeResponse>, Status> {
        let (token, request) = auth::split(call);
        self.blocking(token, move |service, caller| {
            let tenant = service.managed(caller, Role::Register, &request.tenant)?;
            service
                .engine
                .drop_shape(tenant, &request.name)
                .map_err(failure::from_shapes)?;
            Ok(Response::new(proto::DropShapeResponse {}))
        })
        .await
    }
}

/// A definition on the wire.
pub(crate) fn info(definition: &Definition, version: u64, registered_at: u64) -> proto::ShapeInfo {
    proto::ShapeInfo {
        name: definition.name.clone(),
        version,
        description: definition.description.clone().unwrap_or_default(),
        params: definition
            .params
            .iter()
            .map(|param| proto::ShapeParam {
                name: param.name.clone(),
                r#type: convert::param_type(param.kind) as i32,
            })
            .collect(),
        columns: definition
            .columns
            .iter()
            .map(|column| {
                let (kind, scale) = convert::column_type(&column.field);
                proto::ShapeColumn {
                    name: column.name.clone(),
                    r#type: kind as i32,
                    scale,
                }
            })
            .collect(),
        kept: definition.kept(),
        text: definition.text.clone(),
        attributes: definition.attributes.iter().cloned().collect(),
        registered_at,
        cost: None,
        method: "Storefront.Call".into(),
        built_in: false,
        answer: "CallResponse".into(),
        problems: Vec::new(),
    }
}

/// The built-in shapes, as introspection describes them: each answered by
/// a method of its own, with a typed message.
fn built_in() -> Vec<proto::ShapeInfo> {
    use proto::ParamType::{Bool, Facets, Filters, Integer, Sort, Text};
    let shape = |name: &str,
                 method: &str,
                 answer: &str,
                 description: &str,
                 params: &[(&str, proto::ParamType)]| {
        proto::ShapeInfo {
            name: name.into(),
            description: description.into(),
            params: params
                .iter()
                .map(|(name, kind)| proto::ShapeParam {
                    name: (*name).into(),
                    r#type: *kind as i32,
                })
                .collect(),
            kept: !matches!(name, "facet_counts" | "search_products"),
            method: format!("Storefront.{method}"),
            built_in: true,
            answer: answer.into(),
            ..Default::default()
        }
    };
    vec![
        shape(
            "get_product",
            "GetProduct",
            "GetProductResponse",
            "A product page: its attributes, variants with their prices and stock, and a breadcrumb per category.",
            &[("product", Text)],
        ),
        shape(
            "list_category_page",
            "ListCategoryPage",
            "ListCategoryPageResponse",
            "One page of the products directly in a category, by the merchant's rank, with the category's breadcrumb.",
            &[("category", Text), ("page", Integer), ("size", Integer)],
        ),
        shape(
            "related_block",
            "RelatedBlock",
            "RelatedBlockResponse",
            "The first products of a product's related block, in the merchant's order.",
            &[("product", Text), ("limit", Integer)],
        ),
        shape(
            "facet_counts",
            "FacetCounts",
            "FacetCountsResponse",
            "How many products of a category and its subcategories carry each value of each facet, under filters.",
            &[
                ("category", Text),
                ("filters", Filters),
                ("facets", Facets),
                ("only_purchasable", Bool),
            ],
        ),
        shape(
            "search_products",
            "SearchProducts",
            "SearchProductsResponse",
            "Products whose text has every word typed, narrowed by filters, in an order, a page at a time, with facet counts.",
            &[
                ("text", Text),
                ("category", Text),
                ("filters", Filters),
                ("facets", Facets),
                ("only_purchasable", Bool),
                ("sort", Sort),
                ("page", Integer),
                ("size", Integer),
            ],
        ),
    ]
}

/// What `definition` costs `tenant`, on the wire.
fn cost<S: Storage>(
    service: &Inner<S>,
    tenant: TenantId,
    definition: &Definition,
) -> Result<proto::ShapeCost, Status> {
    use shapes::registered::Bound;
    let cost = service
        .engine
        .estimate_shape(tenant, definition)
        .map_err(failure::from_shapes)?;
    let (answers, answers_unbounded) = match cost.answers {
        Bound::AtMost(n) => (Some(n), String::new()),
        Bound::Unbounded(why) => (None, why),
    };
    Ok(proto::ShapeCost {
        kept: cost.kept,
        depends_on: cost.depends_on,
        reads: cost.reads,
        answers,
        answers_unbounded,
        bytes_per_answer: cost.bytes_per_answer,
        fan_out: match cost.fan_out {
            Bound::AtMost(n) => Some(n),
            Bound::Unbounded(_) => None,
        },
        products_read: cost.products_read,
        warnings: cost.warnings,
    })
}

/// Answers `request`'s registered shape for `tenant`.
pub(crate) fn call<S: Storage>(
    service: &Inner<S>,
    tenant: TenantId,
    request: proto::CallRequest,
) -> Result<proto::CallResponse, Status> {
    let history = service.history(tenant)?;
    let at_least = convert::at_least(&request.at_least, history)?;
    let shape = service
        .engine
        .shape(tenant, &request.shape)
        .map_err(failure::from_shapes)?;
    let (definition, version) = match shape {
        None => {
            return Err(Status::not_found(format!(
                "shape {:?} is not registered for this tenant",
                request.shape
            )));
        }
        Some(Registered::Broken { text, refused, .. }) => {
            let status = failure::from_shape_text(&text, shapes::Error::Refused(refused));
            return Err(Status::with_details(
                tonic::Code::FailedPrecondition,
                format!(
                    "shape {:?} no longer compiles: register it again\n{}",
                    request.shape,
                    status.message()
                ),
                status.details().to_vec().into(),
            ));
        }
        Some(Registered::Ready {
            definition,
            version,
            ..
        }) => (definition, version),
    };
    let args = inputs(&definition, request.params)?;
    let call = registered::Call::new(Arc::clone(&definition), version, args)
        .map_err(failure::from_shapes)?;
    let answer = service
        .engine
        .call(tenant, &call, at_least)
        .map_err(failure::from_shapes)?;
    let (found, rows, has_next) = match answer.output.as_ref() {
        Some(rows) => (true, rows.rows.as_slice(), rows.has_next),
        None => (false, &[][..], false),
    };
    Ok(proto::CallResponse {
        found,
        rows: rows
            .iter()
            .map(|row| proto::Row {
                cells: row.iter().map(cell).collect(),
            })
            .collect(),
        has_next,
        version: convert::version(answer.version, history),
        columns: info(&definition, version, 0).columns,
        shape_version: version,
    })
}

/// The values of a call, in the definition's order; each checked against
/// its parameter's type, with an error naming it.
fn inputs(
    definition: &Definition,
    mut params: HashMap<String, proto::Value>,
) -> Result<Vec<Input>, Status> {
    use proto::value::Kind;
    let mut inputs = Vec::with_capacity(definition.params.len());
    for param in &definition.params {
        let name = &param.name;
        let value = params
            .remove(name)
            .and_then(|value| value.kind)
            .ok_or_else(|| Status::invalid_argument(format!("parameter {name} is missing")))?;
        let given = match &value {
            Kind::Text(_) => "text",
            Kind::Integer(_) => "integer",
            Kind::Boolean(_) => "bool",
            Kind::TextList(_) => "list of text",
            Kind::Filters(_) => "filters",
        };
        let input = match (param.kind, value) {
            (ParamKind::Text, Kind::Text(text)) => Input::Text(text),
            (ParamKind::Integer, Kind::Integer(n)) => Input::Integer(n),
            (ParamKind::Bool, Kind::Boolean(b)) => Input::Bool(b),
            (ParamKind::TextList, Kind::TextList(list)) => Input::TextList(list.values),
            (ParamKind::Filters, Kind::Filters(list)) => Input::Filters(
                convert::filters(list.filters).map_err(|status| status.with_parameter(name))?,
            ),
            (kind, _) => {
                return Err(Status::invalid_argument(format!(
                    "parameter {name}: expected {kind}, got {given}"
                )));
            }
        };
        inputs.push(input);
    }
    if let Some(unknown) = params.keys().min() {
        return Err(Status::invalid_argument(format!(
            "shape {} has no parameter {unknown}",
            definition.name
        )));
    }
    Ok(inputs)
}

/// A status about one parameter's value.
trait WithParameter {
    fn with_parameter(self, name: &str) -> Status;
}

impl WithParameter for Status {
    fn with_parameter(self, name: &str) -> Status {
        Status::new(self.code(), format!("parameter {name}: {}", self.message()))
    }
}

fn cell(cell: &Cell) -> proto::Cell {
    use proto::cell::Value;
    proto::Cell {
        value: match cell {
            Cell::Absent => None,
            Cell::Text(text) => Some(Value::Text(text.clone())),
            Cell::TextList(values) => Some(Value::TextList(proto::TextList {
                values: values.clone(),
            })),
            Cell::Decimal { units, scale } => Some(Value::Decimal(proto::Decimal {
                units: *units,
                scale: *scale,
            })),
            Cell::Bool(b) => Some(Value::Boolean(*b)),
            Cell::Money(price) => Some(Value::Money(proto::Price {
                amount_minor: price.amount_minor,
                currency: price.currency.clone(),
            })),
        },
    }
}
