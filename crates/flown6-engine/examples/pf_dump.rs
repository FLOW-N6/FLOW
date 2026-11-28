// Development tool: summarize prefetch files (name, version, counter, times, path).
fn main() {
    for p in std::env::args().skip(1) {
        let d = std::fs::read(&p).expect("read");
        match flown6_engine::prefetch::parse(&d) {
            Ok(x) => {
                let exe = x
                    .files
                    .iter()
                    .find(|f| {
                        f.to_uppercase()
                            .ends_with(&format!("\\{}", x.executable.to_uppercase()))
                    })
                    .cloned()
                    .unwrap_or_default();
                println!(
                    "{}\t{}\tv{}\t{}\t{}\t{}\t{}\t{}",
                    p.rsplit('/').next().unwrap_or(""),
                    x.executable,
                    x.version,
                    x.run_count,
                    x.run_times
                        .first()
                        .map(|t| flown6_engine::evtx::filetime_iso(*t))
                        .unwrap_or_default(),
                    x.run_times.len(),
                    x.files.len(),
                    exe
                );
            }
            Err(e) => println!("{}\tERROR {e}", p),
        }
    }
}
