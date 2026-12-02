use crate::app::WebApplication;
use crate::error::WebResult;

pub trait Endpoint {
    fn map(&self, app: &mut WebApplication) -> WebResult<()>;
}

impl<T: Endpoint + ?Sized> Endpoint for &T {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        (**self).map(app)
    }
}

impl<T: Endpoint + ?Sized> Endpoint for Box<T> {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        (**self).map(app)
    }
}
