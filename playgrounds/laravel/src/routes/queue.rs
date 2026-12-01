//! The queue routes, under `/api/queue`. Each route dispatches jobs in another
//! way. Run `queue:work` to run the jobs. Laravel stores the trace of the request
//! in each job, so the attempts of the jobs are spans in the trace of the request.

use laravel::queue;
use laravel::routing::Router;
use laravel::time::ToSpan;

use crate::jobs::{ResizeImage, SyncInventory};

/// Registers the queue routes.
pub fn routes(route: &mut Router) {
    route.get("/queue/job", job);
    route.get("/queue/failing", failing);
    route.get("/queue/delayed", delayed);
    route.get("/queue/chain", chain);
    route.get("/queue/batch", batch);
}

/// Dispatches one job that succeeds.
async fn job() -> laravel::Result<String> {
    let id = ResizeImage { image: 1 }.dispatch().await?;

    Ok(format!("Dispatched job {id}"))
}

/// Dispatches a job that fails on each of its three attempts.
async fn failing() -> laravel::Result<String> {
    let id = SyncInventory.dispatch().await?;

    Ok(format!("Dispatched job {id}, which fails three times"))
}

/// Dispatches a job that runs five seconds later.
async fn delayed() -> laravel::Result<String> {
    let id = ResizeImage { image: 2 }
        .dispatch()
        .delay(5.seconds())
        .await?;

    Ok(format!("Dispatched job {id}, which runs in five seconds"))
}

/// Dispatches a chain of three jobs. The worker dispatches each next job when the
/// job before it succeeds, so the next job continues the trace of that job.
async fn chain() -> laravel::Result<&'static str> {
    queue::chain((
        ResizeImage { image: 3 },
        ResizeImage { image: 4 },
        ResizeImage { image: 5 },
    ))
    .await?;

    Ok("Dispatched a chain of three jobs")
}

/// Dispatches a batch of five jobs at once.
async fn batch() -> laravel::Result<&'static str> {
    let images: Vec<ResizeImage> = (10..15).map(|image| ResizeImage { image }).collect();
    queue::batch(images).name("thumbnails").await?;

    Ok("Dispatched a batch of five jobs")
}
