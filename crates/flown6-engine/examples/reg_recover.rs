// Development tool: recover a hive with its logs and count the differences.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = std::fs::read(&a[1]).expect("hive");
    let logs: Vec<Vec<u8>> = a[2..]
        .iter()
        .map(|f| std::fs::read(f).expect("log"))
        .collect();
    let refs: Vec<&[u8]> = logs.iter().map(|l| l.as_slice()).collect();
    let rec = flown6_engine::registry::recover_checked(&p, &refs);
    for w in &rec.warnings {
        eprintln!("warning: {w}");
    }
    match rec.result {
        Some((r, n)) => {
            eprintln!("replayed: {n} entries, {} → {} bytes", p.len(), r.len());
            std::fs::write(format!("{}.recovered", a[1]), &r).expect("write");
        }
        None => eprintln!("nothing replayed"),
    }
}
