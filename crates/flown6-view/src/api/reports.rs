//! Reports and the activity log.

use super::*;

pub(crate) async fn reports(State(st): State<AppRef>) -> ApiResult<Json<J>> {
    with_notes(&st, |n, _| Ok(Json(json!({ "reports": n.reports()? })))).await
}

#[derive(Deserialize)]
pub(crate) struct NewReport {
    #[serde(rename = "tagIds")]
    pub(crate) tag_ids: Vec<i64>,
    pub(crate) formats: Vec<String>,
    pub(crate) provenance: bool,
    /// Comments of the examiner on the reported assignments (default: included).
    #[serde(default)]
    pub(crate) comments: Option<bool>,
    /// Display per category: `list`, `chat`, `thumbs`.
    #[serde(default)]
    pub(crate) display: HashMap<String, String>,
    /// Maximum number of entries per section (default 500).
    #[serde(default)]
    pub(crate) limit: Option<usize>,
    /// Report texts in the UI language (English source → translation); empty: English.
    #[serde(default)]
    pub(crate) labels: HashMap<String, String>,
    /// Formerly English texts for the PDF (Helvetica could not show every script). Ignored since
    /// the PDF renders every script (ADR 0068); still accepted from older UIs.
    #[serde(default, rename = "labelsPdf")]
    #[allow(dead_code)]
    pub(crate) labels_pdf: Option<serde::de::IgnoredAny>,
    /// UI language of the report (`ja`, `ko`, `zh-Hant`, `ar`, …): plural rules and text
    /// direction of the labels, CJK fonts of the PDF.
    #[serde(default)]
    pub(crate) lang: Option<String>,
}

pub(crate) async fn create_report(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Json(body): Json<NewReport>,
) -> ApiResult<Json<J>> {
    if body.tag_ids.is_empty() {
        return Err(ApiError::bad("Select at least one tag"));
    }
    let want_pdf = body.formats.iter().any(|f| f == "pdf");
    let want_docx = body.formats.iter().any(|f| f == "docx");
    if !want_pdf && !want_docx {
        return Err(ApiError::bad("No format selected"));
    }
    let wanted = body.tag_ids.clone();
    with_notes(&st, move |n, _| {
        // Without counting the assignments of every tag (millions in a large case).
        for id in &wanted {
            if !n.tag_exists(*id)? {
                return Err(ApiError::bad(&format!("Unknown tag: {id}")));
            }
        }
        Ok(())
    })
    .await?;
    let s2 = st.clone();
    let tag_ids = body.tag_ids.clone();
    let opts = report::Options {
        provenance: body.provenance,
        display: body
            .display
            .iter()
            .map(|(k, v)| (k.clone(), report::Display::parse(v)))
            .collect(),
        limit: body.limit.unwrap_or(500).clamp(1, 20_000),
        labels: body.labels.clone(),
        comments: body.comments.unwrap_or(true),
        lang: body.lang.clone(),
    };
    // PDF and DOCX share one document in the UI language (ADR 0068).
    let author = actor.clone();
    let doc = with_conn(&st, move |c| {
        report::build(c, &s2, &author, &tag_ids, &opts).map_err(ApiError::internal)
    })
    .await?;
    let lang = body.lang.clone();
    // Rendering PDF/DOCX is CPU-heavy: not on an async worker.
    let (doc, pdf, docx) = crate::launcher::blocking(move || {
        let pdf = want_pdf.then(|| report::to_pdf_report(&doc, lang.as_deref()));
        let docx = if want_docx {
            Some(report::to_docx(&doc).map_err(ApiError::internal)?)
        } else {
            None
        };
        Ok((doc, pdf, docx))
    })
    .await?;
    // Characters without an installed font print as boxes in the PDF (ADR 0068 addendum): the
    // result says so, as does the header line of the PDF.
    let missing = pdf.as_ref().map(|p| p.1.clone()).unwrap_or_default();
    let pdf = pdf.map(|p| p.0);
    with_notes_mut(&st, move |n, _| {
        let id = n.add_report(
            &doc.title,
            &actor,
            &body.tag_ids,
            pdf.as_deref(),
            docx.as_deref(),
        )?;
        Ok(Json(report_result(id, &missing)))
    })
    .await
}

/// Result of `POST /api/reports`: the new report and, if any, the characters of its PDF that no
/// installed font covers (`uncoveredChars`: count, `uncoveredSample`: up to 12 distinct
/// characters, `uncoveredCodePoints`: the same as `U+…`).
pub(crate) fn report_result(id: i64, missing: &report::Uncovered) -> J {
    let mut out = json!({ "id": id });
    if missing.count > 0 {
        out["uncoveredChars"] = json!(missing.count);
        out["uncoveredSample"] = json!(missing.chars.iter().collect::<String>());
        out["uncoveredCodePoints"] = json!(missing.code_points());
    }
    out
}

/// `GET /api/reports/outline?tag=<id>`: records carrying the tag per description, counted as the
/// report counts them (its outline preview). Driven from the tag's assignments; cached until the
/// annotations change.
pub(crate) async fn report_outline(
    State(st): State<AppRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let tag: i64 = p
        .get("tag")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| ApiError::bad("Tag missing"))?;
    let s2 = st.clone();
    with_conn(&st, move |c| {
        // The text names `notes.`: the entry is renewed with every annotation change.
        let key = s2.cache_key(
            "report outline FROM notes.tag_links",
            &[Value::Integer(tag)],
        );
        let items = s2.cache.get_or_compute(&key, &request_cancelled, || {
            let rows = report::tag_outline(c, tag).map_err(ApiError::internal)?;
            Ok::<_, ApiError>(J::Array(
                rows.into_iter()
                    .map(|(d, n)| json!({ "descriptionId": d, "count": n }))
                    .collect(),
            ))
        })?;
        Ok(Json(json!({ "items": items })))
    })
    .await
}

pub(crate) async fn activity(
    State(st): State<StoreRef>,
    Query(p): Query<Params>,
) -> ApiResult<Json<J>> {
    let limit = p
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(200usize)
        .clamp(1, 5000);
    let before = p.get("before").and_then(|v| v.parse().ok());
    with_store(&st, move |s| Ok(Json(s.activity(limit, before)?))).await
}

pub(crate) async fn delete_report(
    State(st): State<AppRef>,
    Actor(actor): Actor,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    with_notes_mut(&st, move |n, _| {
        n.delete_report(id)?;
        n.log(&actor, "report.delete", Some(&format!("report:{id}")), None)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

pub(crate) async fn report_file(
    State(st): State<AppRef>,
    Path(id): Path<i64>,
    Query(p): Query<Params>,
) -> ApiResult<Response> {
    let docx = p.get("format").map(String::as_str) == Some("docx");
    let file = with_notes(&st, move |n, _| {
        Ok(n.report_file(id, if docx { "docx" } else { "pdf" })?)
    })
    .await?;
    let (_, data) =
        file.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Format not generated".into()))?;
    let created = with_notes(&st, move |n, _| {
        Ok(n.reports()?
            .into_iter()
            .find(|r| r.id == id)
            .map(|r| r.created_at)
            .unwrap_or(0))
    })
    .await?;
    {
        let st = st.clone();
        let actor = crate::api::request_user().unwrap_or_else(|| st.default_author.clone());
        let format = if docx { "docx" } else { "pdf" };
        drop(tokio::task::spawn_blocking(move || {
            crate::audit::exported(
                &st.notes,
                &actor,
                crate::audit::REPORT,
                Some(&format!("report:{id}")),
                Some(format),
            );
        }));
    }
    let stamp = time::iso_from_ms(created).replace([':', '.'], "-");
    let (mime, ext) = if docx {
        (
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "docx",
        )
    } else {
        ("application/pdf", "pdf")
    };
    let mut resp = data.into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"Report-{stamp}.{ext}\""))
    {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(resp)
}
