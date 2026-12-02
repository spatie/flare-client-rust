use laravel::prelude::*;
use laravel::queue::{Queueable, job};
use laravel::task;

/// Makes the thumbnails of an image. The job always succeeds.
#[derive(Queueable)]
pub struct ResizeImage {
    pub image: i64,
}

#[job]
impl ResizeImage {
    async fn handle(self) -> laravel::Result<()> {
        // Resizing takes 30 to 80 milliseconds...
        task::sleep((30 + self.image * 13 % 51).milliseconds()).await;
        tracing::info!(image = self.image, "resized the image");

        Ok(())
    }
}
