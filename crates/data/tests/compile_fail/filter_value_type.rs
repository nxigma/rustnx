use rustnx_data::{DbContext, Entity};

#[derive(Clone, Entity)]
#[entity(table = "orders")]
struct Order {
    #[key]
    id: i64,
    status: String,
}

fn query(db: &DbContext) {
    let _ = db.set::<Order>().query().filter(Order::ID.eq("10"));
}

fn main() {}
