// Development tool: print tables and rows of an ESE database (`--json`: all tables
// as JSON lines `{table, row}` for comparison with other readers).
use flown6_engine::ese::{Ese, EseValue};
use serde_json::{Value, json};

fn j(v: &EseValue) -> Value {
    match v {
        EseValue::Null => Value::Null,
        EseValue::Bool(b) => json!(b),
        EseValue::Int(i) => json!(i),
        EseValue::UInt(u) => json!(u),
        EseValue::Float(f) | EseValue::DateTime(f) => json!(f),
        EseValue::Text(s) | EseValue::Guid(s) => json!(s),
        EseValue::Binary(b) => json!(b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
        EseValue::Multi(m) => Value::Array(m.iter().map(j).collect()),
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let f = std::fs::File::open(&a[1]).expect("open");
    let mut db = Ese::open(std::io::BufReader::new(f)).expect("ese");
    if a.get(2).map(String::as_str) == Some("--json") {
        let names: Vec<String> = db.tables().iter().map(|t| t.name.clone()).collect();
        for t in names {
            let r = db.rows(&t, &mut |r| {
                let o: serde_json::Map<String, Value> =
                    r.iter().map(|(k, v)| (k.clone(), j(v))).collect();
                println!("{}", json!({"table": t, "row": o}));
            });
            if let Err(e) = r {
                eprintln!("{t}: {e}");
            }
        }
        return;
    }
    if a.len() < 3 {
        for t in db.tables() {
            println!(
                "{} fdp={} lv={} cols={}",
                t.name,
                t.fdp,
                t.lv_fdp,
                t.columns
                    .iter()
                    .map(|c| format!("{}:{}:{:?}", c.id, c.name, c.typ))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        return;
    }
    let max: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(5);
    let mut n = 0;
    db.rows(&a[2], &mut |r| {
        n += 1;
        if n <= max {
            println!("{r:?}");
        }
    })
    .expect("rows");
    println!("{n} rows");
}
