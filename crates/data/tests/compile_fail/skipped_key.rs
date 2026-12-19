#[derive(Clone, rustnx_data::Entity)]
#[entity(table = "widgets")]
struct Widget {
    #[key]
    #[column(skip)]
    id: i64,
}

fn main() {}
