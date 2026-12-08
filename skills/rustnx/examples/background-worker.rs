use rustnx::hosting::{
    BackgroundFuture, BackgroundService, CancellationToken, HostApplicationBuilder,
    HostServiceCollectionExt, Result,
};

struct Worker;

impl BackgroundService for Worker {
    fn execute(&self, stopping_token: CancellationToken) -> BackgroundFuture {
        Box::pin(async move {
            stopping_token.cancelled().await;
            Ok(())
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut builder = HostApplicationBuilder::new();
    builder.services.add_background_service(|_| Ok(Worker));

    let mut host = builder.build()?;
    host.run().await
}
