use laravel::model::{BelongsTo, Faker, IntoCreate, create, factory, model};
use laravel::time::Timestamp;

use crate::models::{Order, Product};

/// A product in an order, with the price in cents at the time of the order.
#[model]
pub struct OrderItem {
    pub id: i64,
    pub order_id: i64,
    pub product_id: i64,
    pub quantity: i64,
    pub price: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub order: BelongsTo<Order>,
    #[belongs_to]
    pub product: BelongsTo<Product>,
}

impl OrderItem {
    /// Returns the price of all the items of the line, in cents.
    pub fn subtotal(&self) -> i64 {
        self.price * self.quantity
    }
}

#[factory(OrderItem)]
pub struct OrderItemFactory;

impl OrderItemFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<OrderItem> {
        create!(OrderItem {
            order: Order::factory(),
            product: Product::factory(),
            quantity: fake.number(1..=3),
            price: fake.number(500..=9_900),
        })
    }
}
