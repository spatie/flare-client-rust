use laravel::db::Condition;
use laravel::model::{Faker, HasMany, IntoCreate, create, factory, model};
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::models::OrderItem;

/// A product of the shop, with the price in cents.
#[model]
pub struct Product {
    pub id: i64,
    pub name: String,
    pub price: i64,
    pub stock: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[has_many]
    pub order_items: HasMany<OrderItem>,
}

impl Product {
    pub const LIST_CACHE_KEY: &str = "shop:products";

    pub const TOP_SELLING_CACHE_KEY: &str = "shop:top-products";

    pub fn is_low_on_stock() -> Condition {
        Product::stock.lt(10)
    }

    /// Returns the five products that are in the most orders.
    pub async fn top_selling() -> laravel::Result<Vec<TopProduct>> {
        let products = Product::query()
            .with_sum(Product::order_items, OrderItem::quantity)
            .order_by(Product::order_items.count().desc())
            .order_by(Product::id)
            .limit(5)
            .get()
            .await?;

        Ok(products
            .iter()
            .map(|product| TopProduct {
                id: product.id,
                name: product.name.clone(),
                sold: product.order_items.sum(OrderItem::quantity),
            })
            .collect())
    }
}

/// A product in the cached product list. The cache needs a type that derives `Deserialize`.
/// `Product` cannot derive `Deserialize`, because the models that `Product` relates to do not.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ListedProduct {
    pub id: i64,
    pub name: String,
    pub price: i64,
    pub stock: i64,
}

impl From<Product> for ListedProduct {
    fn from(product: Product) -> Self {
        Self {
            id: product.id,
            name: product.name,
            price: product.price,
            stock: product.stock,
        }
    }
}

/// A best selling product, with the number of items that the shop sold.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TopProduct {
    pub id: i64,
    pub name: String,
    pub sold: i64,
}

#[factory(Product)]
pub struct ProductFactory;

impl ProductFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<Product> {
        let material = fake.pick(&["Oak", "Walnut", "Steel", "Linen", "Ceramic", "Copper"]);
        let thing = fake.pick(&["desk", "lamp", "chair", "shelf", "mug"]);

        create!(Product {
            name: format!("{material} {thing}"),
            price: fake.number(500..=9_900),
            stock: fake.number(40..=100),
        })
    }
}
