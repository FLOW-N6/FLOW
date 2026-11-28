// Development tool: EVTX as JSON lines {record_id, system, data}.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let d = std::fs::read(&a[1]).expect("read");
    let bad = flown6_engine::evtx::events(&d, &mut |e| {
        let sys: serde_json::Map<String, serde_json::Value> = e
            .system
            .iter()
            .map(|(k, v)| (k.clone(), v.clone().into()))
            .collect();
        let data: serde_json::Map<String, serde_json::Value> = e
            .data
            .iter()
            .map(|(k, v)| (k.clone(), v.clone().into()))
            .collect();
        println!(
            "{}",
            serde_json::json!({"record_id": e.record_id, "system": sys, "data": data})
        );
    });
    eprintln!("broken: {bad}");
}
