// Development tool: summarize LNK and jump list files.
fn main() {
    use flown6_engine::lnk;
    for p in std::env::args().skip(1) {
        let d = std::fs::read(&p).expect("read");
        if lnk::is_lnk(&d) {
            match lnk::parse(&d) {
                Ok(l) => println!(
                    "LNK {}\t{:?}\t{:?}\t{:?}\t{:?}",
                    p.rsplit('/').next().unwrap_or(""),
                    l.target_path,
                    l.arguments,
                    l.machine_id,
                    l.volume_serial
                ),
                Err(e) => println!("LNK {p} ERROR {e}"),
            }
            continue;
        }
        match lnk::cfb_streams(&d) {
            Ok(s) => {
                let dl = s
                    .iter()
                    .find(|x| x.name == "DestList")
                    .map(|x| lnk::destlist(&x.data))
                    .unwrap_or_default();
                println!(
                    "JL {} streams {} destlist {}",
                    p.rsplit('/').next().unwrap_or(""),
                    s.len(),
                    dl.len()
                );
                for e in dl.iter().take(5) {
                    let st = s.iter().find(|x| x.name == format!("{:x}", e.entry));
                    let tgt = st
                        .and_then(|x| lnk::parse(&x.data).ok())
                        .and_then(|l| l.target_path);
                    println!(
                        "   {} {} cnt={} {} | {:?}",
                        e.entry,
                        flown6_engine::evtx::filetime_iso(e.last_access),
                        e.access_count,
                        e.path,
                        tgt
                    );
                }
            }
            Err(e) => println!("? {p} {e}"),
        }
    }
}
