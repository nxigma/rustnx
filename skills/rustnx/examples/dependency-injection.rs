use std::sync::Arc;

use http::StatusCode;
use rustnx::web::{FromServices, FromServicesArc, Results, WebApplication};

trait Clock: Send + Sync {
    fn label(&self) -> String;
}

struct SystemClock;

impl Clock for SystemClock {
    fn label(&self) -> String {
        "system".to_string()
    }
}

struct CatalogService {
    clock: Arc<dyn Clock>,
}

impl CatalogService {
    fn label(&self) -> String {
        self.clock.label()
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = WebApplication::builder();
    builder
        .services()
        .add_singleton_arc::<dyn Clock, _>(|_| Ok(Arc::new(SystemClock)));
    builder.services().add_singleton(|ctx| {
        let clock = ctx.get_arc::<dyn Clock>()?;
        Ok(CatalogService { clock })
    });

    let mut app = builder.build();

    app.map_get(
        "/catalog",
        |FromServices(service): FromServices<CatalogService>| async move {
            Results::text(StatusCode::OK, service.label())
        },
    )?;

    app.map_get(
        "/clock",
        |FromServicesArc(clock): FromServicesArc<dyn Clock>| async move {
            Results::text(StatusCode::OK, clock.label())
        },
    )?;

    app.run(([127, 0, 0, 1], 3000)).await?;
    Ok(())
}
