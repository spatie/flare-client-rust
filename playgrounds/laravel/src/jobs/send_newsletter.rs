use laravel::queue::job;
use laravel::time::ToSpan;

use crate::shop;

/// Sends the newsletter to one customer.
#[derive(Debug, laravel::queue::Queueable)]
pub struct SendNewsletter {
    /// The id of the customer.
    pub customer: i64,
}

#[job]
impl SendNewsletter {
    async fn handle(self) -> laravel::Result<()> {
        let name = shop::customer_name(self.customer).await?;
        laravel::task::sleep(20.milliseconds()).await;
        tracing::info!(customer = self.customer, name = ?name, "sent the newsletter");

        Ok(())
    }
}
