#[derive(Clone)]
struct Part;

#[derive(Clone, rustnx_data::Entity)]
#[entity(table = "widgets")]
struct Widget {
    #[key]
    id: i64,
    #[navigation]
    #[concurrency_token]
    parts: Vec<Part>,
}

fn main() {}
