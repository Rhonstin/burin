//! Prints what the flasher knows about an image, without writing anything.
//!
//! cargo run -p burin-core --example inspect -- <path-or-url>

use burin_core::source::{self, Origin};

fn main() {
    let Some(arg) = std::env::args().nth(1) else {
        eprintln!("usage: inspect <path-or-url>");
        std::process::exit(2);
    };
    let origin = if arg.contains("://") { Origin::Url(&arg) } else { Origin::File(arg.as_ref()) };
    match source::inspect(origin) {
        Ok(info) => println!("{}", serde_json::to_string_pretty(&info).unwrap()),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
