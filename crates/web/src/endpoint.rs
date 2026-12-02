use crate::app::WebApplication;
use crate::error::WebResult;

pub trait IEndpoint {
    fn map(&self, app: &mut WebApplication) -> WebResult<()>;
}

impl<T: IEndpoint + ?Sized> IEndpoint for &T {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        (**self).map(app)
    }
}

impl<T: IEndpoint + ?Sized> IEndpoint for Box<T> {
    fn map(&self, app: &mut WebApplication) -> WebResult<()> {
        (**self).map(app)
    }
}
