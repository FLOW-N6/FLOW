//! Map: locations of the filtered records.

use super::*;

/// The map answer: points of the filtered records, column-wise ([`GeoColumns`]).
///
/// Up to [`UNPAGED_MAX`] points come all, in time order. Above that (G1) the answer says so with
/// the real `total`, and instead of a hard cut (formerly: the oldest points) it carries
/// - a time-stratified sample: every `sampleEvery`-th point in time order, from the first to the
///   last, so every period of the selection is on the map;
/// - grid cells over **all** points (`cells`, server-side clustering): count, centre, time span
///   and box per cell. The cell size follows `cell` (degrees, from the map's zoom), and `bbox`
///   (`west,south,east,north`) limits the answer to the shown area, so zooming in reaches the
///   single points.
pub fn locations_json(c: &Connection, st: &AppState, p: &Params) -> ApiResult<J> {
    let Some((inner, mut values)) = point_sql(st, p) else {
        return Ok(GeoColumns::new(vec![], Some(false)).with_total(0).to_json());
    };
    let mut filters = vec![
        "lat BETWEEN -90 AND 90".to_string(),
        "lon BETWEEN -180 AND 180".to_string(),
    ];
    if let Some([w, s, e, n]) = bbox(p) {
        filters.push("lat BETWEEN ? AND ?".into());
        values.push(Value::Real(s));
        values.push(Value::Real(n));
        // A box across the date line (west > east) takes both sides.
        filters.push(if w <= e {
            "lon BETWEEN ? AND ?".into()
        } else {
            "(lon >= ? OR lon <= ?)".into()
        });
        values.push(Value::Real(w));
        values.push(Value::Real(e));
    }
    let pts = format!(
        "SELECT id, lat, lon, t, label, d FROM ({inner}) WHERE {}",
        filters.join(" AND ")
    );
    let total = count(c, &format!("SELECT count(*) FROM ({pts})"), &values)?;
    let max = UNPAGED_MAX as i64;
    let order = "ORDER BY t IS NULL, t, id";
    let (mut points, every, cells) = if total <= max {
        let points = load(c, &format!("{pts} {order}"), &values, GeoPoint::from_row)?;
        (points, None, None)
    } else {
        let every = (total + max - 1) / max;
        let points = load(
            c,
            &format!(
                "SELECT id, lat, lon, t, label, d FROM (SELECT *, row_number() OVER ({order}) - 1 AS rn FROM ({pts})) \
                 WHERE rn % {every} = 0 {order}"
            ),
            &values,
            GeoPoint::from_row,
        )?;
        let cells = grid(c, &pts, &values, cell_size(p))?;
        (points, Some(every), Some(cells))
    };
    add_point_sources(c, &mut points)?;
    let mut cols = GeoColumns::new(points, Some(total > max)).with_total(total);
    cols.sample_every = every;
    cols.cells = cells;
    Ok(cols.to_json())
}

/// Most grid cells per answer; at the cell sizes the map asks for (about 48 px) a screen holds
/// far fewer.
const CELLS_MAX: usize = 20_000;

/// Points per grid cell of `cell` degrees, largest first.
fn grid(c: &Connection, pts: &str, values: &[Value], cell: f64) -> ApiResult<Vec<GeoCell>> {
    load(
        c,
        &format!(
            "SELECT count(*), avg(lat), avg(lon), min(t), max(t), min(lon), min(lat), max(lon), max(lat) FROM ({pts}) \
             GROUP BY CAST((lat + 90.0) / {cell} AS INTEGER), CAST((lon + 180.0) / {cell} AS INTEGER) \
             ORDER BY 1 DESC LIMIT {CELLS_MAX}"
        ),
        values,
        |r| {
            Ok(GeoCell {
                count: r.get(0)?,
                lat: r.get(1)?,
                lon: r.get(2)?,
                from: r.get(3)?,
                to: r.get(4)?,
                bounds: [r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?],
            })
        },
    )
}

/// `bbox=west,south,east,north` in degrees; `None` if absent or invalid.
fn bbox(p: &Params) -> Option<[f64; 4]> {
    let v: Vec<f64> = p
        .get("bbox")?
        .split(',')
        .map(|x| x.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()?;
    let [w, s, e, n] = <[f64; 4]>::try_from(v).ok()?;
    let lon = |x: f64| (-180.0..=180.0).contains(&x);
    let lat = |x: f64| (-90.0..=90.0).contains(&x);
    (lon(w) && lon(e) && lat(s) && lat(n) && s <= n).then_some([w, s, e, n])
}

/// Grid cell size in degrees: `cell` (the map sends about 48 px at its zoom), otherwise a 64th
/// of the box or of the world.
fn cell_size(p: &Params) -> f64 {
    let asked = p.get("cell").and_then(|c| c.parse::<f64>().ok());
    let fallback = bbox(p).map_or(360.0 / 64.0, |[w, s, e, n]| {
        let width = if w <= e { e - w } else { 360.0 - (w - e) };
        width.max(n - s) / 64.0
    });
    asked
        .filter(|c| c.is_finite() && *c > 0.0)
        .unwrap_or(fallback)
        .clamp(1e-5, 45.0)
}

/// SQL of the map points of the filtered records (`id, lat, lon, t, label, d`), without order or
/// limit; `None` if no description of the scope has a map view.
fn point_sql(st: &AppState, p: &Params) -> Option<(String, Vec<Value>)> {
    if st.catalog.derived {
        return locations_derived(st, p);
    }

    let scope = query::scope_ids(p, &st.catalog);
    let w = query::artifact_where(
        p,
        &st.catalog,
        Opts {
            scope: false,
            range: true,
            columns: true,
            events: false,
        },
    );
    let mut parts = vec![];
    let mut values: Vec<Value> = vec![];
    for d in &st.catalog.descs {
        let Some(m) = d.map() else { continue };
        if scope.as_ref().is_some_and(|s| !s.contains(&d.id)) {
            continue;
        }
        let label = match &m.label {
            Some(l) => {
                values.push(Value::Text(jpath(&m.lat)));
                values.push(Value::Text(jpath(&m.lon)));
                values.push(Value::Text(jpath(l)));
                "CAST(json_extract(a.data, ?) AS TEXT)"
            }
            None => {
                values.push(Value::Text(jpath(&m.lat)));
                values.push(Value::Text(jpath(&m.lon)));
                "NULL"
            }
        };
        parts.push(format!(
            "SELECT a.id AS id, CAST(json_extract(a.data, ?) AS REAL) AS lat, CAST(json_extract(a.data, ?) AS REAL) AS lon, a.ts / 1000000 AS t, {label} AS label, a.description_id AS d \
             FROM {FROM} WHERE a.description_id = ? AND {} AND json_type(a.data, ?) IN ('integer', 'real') AND json_type(a.data, ?) IN ('integer', 'real')",
            w.sql()
        ));
        values.push(Value::Text(d.id.clone()));
        values.extend(w.values.iter().cloned());
        values.push(Value::Text(jpath(&m.lat)));
        values.push(Value::Text(jpath(&m.lon)));
    }
    // Only numeric coordinates in the valid range (filtered by the caller); text or outliers do
    // not end up on the map.
    (!parts.is_empty()).then(|| (parts.join(" UNION ALL "), values))
}

/// Map points from `locations` (schema 5); filter on artifacts only if set.
fn locations_derived(st: &AppState, p: &Params) -> Option<(String, Vec<Value>)> {
    let w = query::artifact_where(
        p,
        &st.catalog,
        Opts {
            scope: false,
            range: true,
            columns: true,
            events: false,
        },
    );
    let mut clauses = vec![];
    let mut values = vec![];
    let scope = query::scope_ids(p, &st.catalog);
    let maps: Vec<String> = st
        .catalog
        .ids_where(|d| d.map().is_some() && scope.as_ref().is_none_or(|s| s.contains(&d.id)));
    if maps.is_empty() {
        return None;
    }
    if scope.is_some() {
        clauses.push(format!(
            "g.description_id IN ({})",
            query::placeholders(maps.len())
        ));
        values.extend(maps.into_iter().map(Value::Text));
    }
    // `CROSS JOIN`: the map points drive the join. Otherwise a time range lets SQLite start from the
    // timestamp index of `artifacts` and visit every record in the range (millions) instead of the
    // map points – which bound the answer anyway.
    let from = if w.clauses.is_empty() {
        "locations g"
    } else {
        clauses.push(w.sql());
        values.extend(w.values.iter().cloned());
        if query::refs(&w.sql(), "s") {
            "locations g CROSS JOIN artifacts a ON a.id = g.artifact_id JOIN source_files s ON s.id = a.source_file_id"
        } else {
            "locations g CROSS JOIN artifacts a ON a.id = g.artifact_id"
        }
    };
    let wsql = if clauses.is_empty() {
        "1=1".to_string()
    } else {
        clauses.join(" AND ")
    };
    Some((
        format!(
            "SELECT g.artifact_id AS id, g.lat AS lat, g.lon AS lon, g.t AS t, g.label AS label, g.description_id AS d \
             FROM {from} WHERE {wsql}"
        ),
        values,
    ))
}

pub(crate) async fn artifact_position(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.position(&p)?))).await
}

pub(crate) async fn locations(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    with_store(&st, move |s| Ok(Json(s.locations(&p)?))).await
}

/// Merged case: per map point the source (first path component), for tracks per device and
/// meetings of two devices.
fn add_point_sources(c: &Connection, points: &mut [GeoPoint]) -> ApiResult<()> {
    if points.is_empty() || meta_value(c, "sources").is_none_or(|v| v == "[]") {
        return Ok(());
    }
    let ids: Vec<i64> = points.iter().map(|p| p.id).collect();
    let mut by_id: HashMap<i64, String> = HashMap::new();
    for chunk in ids.chunks(500) {
        let sql = format!(
            "SELECT a.id, s.path FROM artifacts a JOIN source_files s ON s.id = a.source_file_id WHERE a.id IN ({})",
            query::placeholders(chunk.len())
        );
        let mut st = c.prepare(&sql)?;
        let mut rows = st.query(params_from_iter(chunk.iter()))?;
        while let Some(r) = rows.next()? {
            let path: String = r.get(1)?;
            by_id.insert(
                r.get(0)?,
                path.split('/').next().unwrap_or_default().to_string(),
            );
        }
    }
    for p in points.iter_mut() {
        p.source = by_id.get(&p.id).cloned();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(id: i64, time: Option<i64>, label: Option<&str>, d: &str, src: Option<&str>) -> GeoPoint {
        GeoPoint {
            id,
            lat: 47.123456789012345,
            lon: -8.5,
            time,
            label: label.map(Into::into),
            description_id: d.into(),
            source: src.map(Into::into),
        }
    }

    #[test]
    fn columns_are_delta_coded_with_dictionaries() {
        let j = GeoColumns::json(
            vec![
                pt(10, Some(1_000), Some("a"), "x", None),
                pt(7, Some(1_500), None, "y", None),
                pt(12, Some(1_500), Some("a"), "x", None),
                pt(13, None, Some("b"), "x", None),
            ],
            UNPAGED_MAX,
        );
        assert_eq!(
            j,
            json!({
                "id": [10, -3, 5, 1],
                "lat": [47.123456789012345, 47.123456789012345, 47.123456789012345, 47.123456789012345],
                "lon": [-8.5, -8.5, -8.5, -8.5],
                "time": [1000, 500, 0, null],
                "label": [0, null, 0, 1],
                "labels": ["a", "b"],
                "descriptionId": [0, 1, 0, 0],
                "descriptionIds": ["x", "y"],
                "totalIsLowerBound": false,
            })
        );
        let j = GeoColumns::json(
            vec![
                pt(1, None, None, "x", Some("s")),
                pt(2, None, None, "x", None),
            ],
            2,
        );
        assert_eq!(j["source"], json!([0, null]));
        assert_eq!(j["sources"], json!(["s"]));
        assert_eq!(j["totalIsLowerBound"], true);
    }
}
