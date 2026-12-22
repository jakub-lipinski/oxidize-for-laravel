mod category;
mod product;
mod user;

pub use user::{User, UserFactory};

pub use category::Category;
pub use product::Product;

// Kept out of product.rs, which `oxidize:import` generates.
impl Product {
    /// `Product::netCentsFor()` in PHP: trade customers pay 15% less.
    pub fn net_cents_for(&self, buyer: Option<&User>) -> u64 {
        let net = u64::from(self.net_cents);

        if buyer.is_some_and(|buyer| buyer.is_b2b) {
            (net * 85 + 50) / 100
        } else {
            net
        }
    }
}
