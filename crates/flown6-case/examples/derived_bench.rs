//! Measurement aid: recomputes the derived structures of a copy of a case file
//! (`rebuild_after_salvage`), with `FLOWN6_TIMING=1` step by step.
//!
//!     FLOWN6_TIMING=1 cargo run --release -p flown6-case --example derived_bench -- <copy of case.db>
//!
//! With `--dup` as second argument only the duplicate groups are recomputed (also for older
//! case files, which get the table).

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("path of a COPY of a case file");
    let conn = rusqlite::Connection::open(&path).expect("open");
    conn.execute_batch(
        "PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF; PRAGMA cache_size = -262144; \
         PRAGMA temp_store = MEMORY; PRAGMA threads = 8; PRAGMA foreign_keys = OFF;",
    )
    .expect("pragmas");
    let t = std::time::Instant::now();
    if std::env::args().nth(2).as_deref() == Some("--dup") {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS dup_groups (artifact_id INTEGER PRIMARY KEY, rep INTEGER NOT NULL, \
             ord INTEGER NOT NULL, n INTEGER NOT NULL, by_hash INTEGER NOT NULL); DELETE FROM dup_groups;",
        )
        .expect("table");
        let parsed: Vec<flown6_catalog::Description> = conn
            .prepare("SELECT yaml FROM descriptions ORDER BY id")
            .expect("descriptions")
            .query_map([], |r| r.get::<_, String>(0))
            .expect("descriptions")
            .filter_map(|y| y.ok().and_then(|y| flown6_catalog::parse_yaml(&y).ok()))
            .collect();
        let refs: Vec<&flown6_catalog::Description> = parsed.iter().collect();
        let files: Vec<String> = flown6_case::derived::file_ranks(&refs)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        flown6_case::derived::dup_groups(&conn, "main", &files, 0, None).expect("dup_groups");
    } else {
        flown6_case::derived::rebuild_after_salvage(&conn).expect("rebuild");
    }
    eprintln!("total: {:.2} s", t.elapsed().as_secs_f64());
}
