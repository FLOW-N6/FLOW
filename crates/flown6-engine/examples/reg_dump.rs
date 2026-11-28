// Development tool: hive as JSON lines {path, lw, values: [[name, type, hex]]}.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let d = std::fs::read(&a[1]).expect("read");
    let h = flown6_engine::registry::Hive::open(&d).expect("regf");
    eprintln!("dirty: {}", h.dirty);
    h.walk(&mut |k| {
        let v: Vec<serde_json::Value> = k
            .values
            .iter()
            .map(|v| {
                serde_json::json!([
                    v.name,
                    v.ty,
                    v.raw.iter().map(|x| format!("{x:02x}")).collect::<String>()
                ])
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({"path": k.path, "lw": k.last_written, "values": v})
        );
    });
}
