use rustnx_data::{Entity, row};

#[derive(Clone, Entity)]
#[entity(table = "events")]
struct Event {
    #[key]
    id: i64,
    day: i64,
}

fn main() {
    let _ = row((Event::DAY, Event::ID)).lt((1_i64, "x"));
}
