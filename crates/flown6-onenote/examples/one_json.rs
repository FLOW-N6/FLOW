//! The plain model of a OneNote file as JSON.
fn main() {
    let d = std::fs::read(std::env::args().nth(1).expect("path")).expect("read");
    match flown6_onenote::parse(&d) {
        Ok(doc) => println!("{}", serde_json::to_string_pretty(&doc).expect("json")),
        Err(e) => eprintln!("{e}"),
    }
}
