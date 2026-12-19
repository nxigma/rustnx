#[derive(Clone, rustnx_data::Entity)]
#[entity(table = "widgets")]
struct Widget {
    #[key]
    id: i64,
    #[column(name = "id")]
    other: i64,
}

fn main() {}
