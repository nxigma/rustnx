mod de;
mod json_path;

use std::any::Any;
use std::future::Future;
use std::ops::Deref;
use std::sync::Arc;

use http::header;
use serde::de::DeserializeOwned;

use crate::context::RequestContext;
use crate::error::{WebError, WebResult};
use crate::metadata::{
    AcceptsMetadata, ParameterSource, RequestBindingMetadata, RouteMetadata, SchemaMetadata,
};
use crate::response::IntoResponse;
use crate::router::Handler;

use self::de::{deserialize_headers, deserialize_query, deserialize_route};
use self::json_path::deserialize_json_with_path;

pub const JSON_CONTENT_TYPE: &str = "application/json";

pub trait FromRequest: Sized {
    fn from_request(context: &RequestContext) -> WebResult<Self>;

    fn describe_request(_metadata: &mut RouteMetadata) -> WebResult<()> {
        Ok(())
    }
}

impl FromRequest for RequestContext {
    fn from_request(context: &RequestContext) -> WebResult<Self> {
        Ok(context.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FromRoute<T>(pub T);

impl<T> Deref for FromRoute<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> FromRequest for FromRoute<T>
where
    T: DeserializeOwned + 'static,
{
    fn from_request(context: &RequestContext) -> WebResult<Self> {
        deserialize_route(context.ordered_params()).map(Self)
    }

    fn describe_request(metadata: &mut RouteMetadata) -> WebResult<()> {
        metadata.add_binding(RequestBindingMetadata {
            source: ParameterSource::Route,
            schema: SchemaMetadata::of::<T>(),
        });
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FromQuery<T>(pub T);

impl<T> Deref for FromQuery<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> FromRequest for FromQuery<T>
where
    T: DeserializeOwned + 'static,
{
    fn from_request(context: &RequestContext) -> WebResult<Self> {
        deserialize_query(context.query()).map(Self)
    }

    fn describe_request(metadata: &mut RouteMetadata) -> WebResult<()> {
        metadata.add_binding(RequestBindingMetadata {
            source: ParameterSource::Query,
            schema: SchemaMetadata::of::<T>(),
        });
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FromBody<T>(pub T);

impl<T> Deref for FromBody<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> FromRequest for FromBody<T>
where
    T: DeserializeOwned + 'static,
{
    fn from_request(context: &RequestContext) -> WebResult<Self> {
        let content_type = context.header(header::CONTENT_TYPE);
        if !is_json_content_type(content_type) {
            return Err(WebError::UnsupportedMediaType(format!(
                "unsupported media type: expected 'application/json' or 'application/*+json', received '{}'",
                content_type.unwrap_or_default()
            )));
        }

        deserialize_json_with_path::<T>(context.body())
            .map(Self)
            .map_err(|issue| WebError::Binding(vec![issue]))
    }

    fn describe_request(metadata: &mut RouteMetadata) -> WebResult<()> {
        metadata.set_body_binding(AcceptsMetadata {
            content_type: JSON_CONTENT_TYPE.to_string(),
            schema: SchemaMetadata::of::<T>(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FromHeader<T>(pub T);

impl<T> Deref for FromHeader<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> FromRequest for FromHeader<T>
where
    T: DeserializeOwned + 'static,
{
    fn from_request(context: &RequestContext) -> WebResult<Self> {
        deserialize_headers(context.headers()).map(Self)
    }

    fn describe_request(metadata: &mut RouteMetadata) -> WebResult<()> {
        metadata.add_binding(RequestBindingMetadata {
            source: ParameterSource::Header,
            schema: SchemaMetadata::of::<T>(),
        });
        Ok(())
    }
}

#[derive(Debug)]
pub struct FromServices<T>(pub Arc<T>);

impl<T> Clone for FromServices<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Deref for FromServices<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> FromRequest for FromServices<T>
where
    T: Any + Send + Sync + 'static,
{
    fn from_request(context: &RequestContext) -> WebResult<Self> {
        context.services().get::<T>().map(Self).map_err(Into::into)
    }
}

pub struct FromServicesArc<T: ?Sized>(pub Arc<T>);

impl<T: ?Sized> Clone for FromServicesArc<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: ?Sized> Deref for FromServicesArc<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> FromRequest for FromServicesArc<T>
where
    T: ?Sized + Send + Sync + 'static,
{
    fn from_request(context: &RequestContext) -> WebResult<Self> {
        context
            .services()
            .get_arc::<T>()
            .map(Self)
            .map_err(Into::into)
    }
}

pub trait EndpointHandler<Args>: Send + Sync + 'static {
    fn into_handler(self) -> Handler;

    fn describe_request(metadata: &mut RouteMetadata) -> WebResult<()>;
}

impl<F, Fut, Res> EndpointHandler<()> for F
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Res> + Send + 'static,
    Res: IntoResponse,
{
    fn into_handler(self) -> Handler {
        let handler = Arc::new(self);
        Arc::new(move |_context| {
            let handler = handler.clone();
            Box::pin(async move { handler().await.into_response() })
        })
    }

    fn describe_request(_metadata: &mut RouteMetadata) -> WebResult<()> {
        Ok(())
    }
}

macro_rules! impl_endpoint_handler {
    ($($ty:ident : $var:ident),+) => {
        impl<F, Fut, Res, $($ty),+> EndpointHandler<($($ty,)+)> for F
        where
            F: Fn($($ty),+) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Res> + Send + 'static,
            Res: IntoResponse,
            $($ty: FromRequest + Send + 'static),+
        {
            fn into_handler(self) -> Handler {
                let handler = Arc::new(self);
                Arc::new(move |context| {
                    let handler = handler.clone();
                    Box::pin(async move {
                        $(let $var = $ty::from_request(&context)?;)+
                        handler($($var),+).await.into_response()
                    })
                })
            }

            fn describe_request(metadata: &mut RouteMetadata) -> WebResult<()> {
                $($ty::describe_request(metadata)?;)+
                Ok(())
            }
        }
    };
}

impl_endpoint_handler!(T1: arg1);
impl_endpoint_handler!(T1: arg1, T2: arg2);
impl_endpoint_handler!(T1: arg1, T2: arg2, T3: arg3);
impl_endpoint_handler!(T1: arg1, T2: arg2, T3: arg3, T4: arg4);
impl_endpoint_handler!(T1: arg1, T2: arg2, T3: arg3, T4: arg4, T5: arg5);
impl_endpoint_handler!(T1: arg1, T2: arg2, T3: arg3, T4: arg4, T5: arg5, T6: arg6);
impl_endpoint_handler!(T1: arg1, T2: arg2, T3: arg3, T4: arg4, T5: arg5, T6: arg6, T7: arg7);
impl_endpoint_handler!(T1: arg1, T2: arg2, T3: arg3, T4: arg4, T5: arg5, T6: arg6, T7: arg7, T8: arg8);

fn is_json_content_type(content_type: Option<&str>) -> bool {
    let Some(raw) = content_type else {
        return false;
    };

    let media_type = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    media_type == "application/json"
        || (media_type.starts_with("application/") && media_type.ends_with("+json"))
}
