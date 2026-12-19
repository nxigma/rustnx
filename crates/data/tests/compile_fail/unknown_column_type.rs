#[derive(Clone, rustnx_data::Entity)]
#[entity(table = "widgets")]
struct Widget {
    #[key]
    id: i64,
    amount: u128,
}

fn main() {}
