use std::time::Duration;

use crate::app::App;
use crate::auth;
use crate::error::Result;
use crate::telemetry;

pub fn start(app: &App) {
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            if let Err(error) = app.run(sweep).await {
                telemetry::error("Removing expired items failed", format!("sweep: {error}"));
            }
            telemetry::sample();
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

pub fn sweep(app: &App) -> Result<()> {
    let media = app.sweep_media();
    auth::sweep(&app.conn(), app.now())?;
    // Reading them drops the old ones.
    drop(auth::refusals(app));
    media
}
