use rustnx_data::{DbContext, Entity};

#[derive(Clone, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
}

#[derive(Clone, Entity)]
#[entity(table = "customers")]
struct Customer {
    #[key]
    id: i64,
}

fn query(db: &DbContext) {
    let _ = db.set::<Order>().query().filter(Customer::ID.eq(1));
}

fn main() {}
