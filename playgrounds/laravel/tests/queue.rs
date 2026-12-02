use laravel::queue;
use laravel::testing::prelude::*;

use app::jobs::{ResizeImage, SyncInventory};

#[laravel::test]
async fn the_queue_routes_dispatch_jobs(app: Application) {
    let queue = queue::fake();

    app.get("/api/queue/job").await.assert_ok();
    app.get("/api/queue/failing").await.assert_ok();
    app.get("/api/queue/delayed").await.assert_ok();
    app.get("/api/queue/chain").await.assert_ok();
    app.get("/api/queue/batch").await.assert_ok();

    queue.assert_pushed_where::<ResizeImage>(|job| job.image == 1);
    queue.assert_pushed::<SyncInventory>();
    queue.assert_pushed_where::<ResizeImage>(|job| job.image == 2 && job.delay() == 5.seconds());
    queue.assert_chained::<(ResizeImage, ResizeImage, ResizeImage)>();
    queue.assert_batched(|batch| batch.name() == Some("thumbnails") && batch.jobs().len() == 5);
}
