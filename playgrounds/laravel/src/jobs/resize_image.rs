use laravel::queue::job;
use laravel::time::ToSpan;

/// Makes the thumbnails of an image. The job always succeeds.
#[derive(Debug, laravel::queue::Queueable)]
pub struct ResizeImage {
    /// The id of the image.
    pub image: i64,
}

#[job]
impl ResizeImage {
    async fn handle(self) -> laravel::Result<()> {
        // Resizing takes 30 to 80 milliseconds.
        laravel::task::sleep((30 + self.image * 13 % 51).milliseconds()).await;
        tracing::info!(image = self.image, "resized the image");

        Ok(())
    }
}
