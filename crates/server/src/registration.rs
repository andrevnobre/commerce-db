//! The Shapes service: registered shapes validated, registered and
//! dropped (`docs/design.md` §14, *Registering shapes*).

use catalog::Role;
use shapes::registered::Definition;
use storage::Storage;
use tonic::{Request as Call, Response, Status};

use crate::proto::shapes_server::Shapes;
use crate::{Service, auth, convert, failure, proto};

#[tonic::async_trait]
impl<S: Storage + 'static> Shapes for Service<S> {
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
            Ok(Response::new(info(&definition, 0, 0)))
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
            Ok(Response::new(info(&definition, version, registered_at)))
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
    }
}
