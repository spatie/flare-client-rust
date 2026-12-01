use laravel::prelude::*;
use laravel::queue::{Queueable, job};
use laravel::task;

use crate::models::User;

/// Sends the newsletter to one customer.
#[derive(Queueable)]
pub struct SendNewsletter {
    pub customer: User,
}

#[job]
impl SendNewsletter {
    async fn handle(self) -> laravel::Result<()> {
        task::sleep(20.milliseconds()).await;
        tracing::info!(customer = self.customer.id, name = %self.customer.name, "sent the newsletter");

        Ok(())
    }
}
