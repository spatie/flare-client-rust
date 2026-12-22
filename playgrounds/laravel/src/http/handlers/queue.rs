//! The queue handlers, under `/api/queue`. Each handler dispatches jobs in another way. Run
//! `queue:work` to run the jobs. Laravel stores the trace of the request in each job, so the
//! attempts of the jobs are spans in the trace of the request.

use laravel::prelude::*;
use laravel::queue;

use crate::jobs::{ResizeImage, SyncInventory};

/// Dispatches one job that succeeds.
pub async fn job() -> laravel::Result<String> {
    let id = ResizeImage { image: 1 }.dispatch().await?;

    match id {
        Some(id) => Ok(format!("Dispatched job {id}")),
        None => Ok("Skipped duplicate job".into()),
    }
}

/// Dispatches a job that fails on each of its three attempts.
pub async fn failing() -> laravel::Result<String> {
    let id = SyncInventory.dispatch().await?;

    match id {
        Some(id) => Ok(format!("Dispatched job {id}, which fails three times")),
        None => Ok("Skipped duplicate job".into()),
    }
}

/// Dispatches a job that runs five seconds later.
pub async fn delayed() -> laravel::Result<String> {
    let id = ResizeImage { image: 2 }.dispatch().delay(5.seconds()).await?;

    match id {
        Some(id) => Ok(format!("Dispatched job {id}, which runs in five seconds")),
        None => Ok("Skipped duplicate job".into()),
    }
}

/// Dispatches a chain of three jobs. The worker dispatches the next job when a job succeeds, so
/// the next job continues the trace of that job.
pub async fn chain() -> laravel::Result<&'static str> {
    queue::chain((
        ResizeImage { image: 3 },
        ResizeImage { image: 4 },
        ResizeImage { image: 5 },
    ))
    .await?;

    Ok("Dispatched a chain of three jobs")
}

/// Dispatches a batch of five jobs at once.
pub async fn batch() -> laravel::Result<&'static str> {
    let images: Vec<ResizeImage> = (10..15).map(|image| ResizeImage { image }).collect();
    queue::batch(images).name("thumbnails").await?;

    Ok("Dispatched a batch of five jobs")
}
