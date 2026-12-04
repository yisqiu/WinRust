#[path = "../src/ime_state.rs"]
mod ime_state;

fn main() {
    if std::env::args().any(|arg| arg == "--ime-state") {
        ime_state::print_state();
    } else {
        ime_state::run_publisher();
    }
}
