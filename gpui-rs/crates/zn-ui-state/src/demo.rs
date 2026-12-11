use serde_json::json;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::{
    collections::{CreateCollectionOptions, add_items_to_collection, create_collection},
    items::{CreateItemOptions, create_item},
    tags::{add_tags, set_tag_colors},
};
use zn_search::search::fts::rebuild_search_index;

/// Seeds a throwaway `:memory:` library with rich realistic academic items, collections,
/// tags, tag colors, notes, and a sample PDF attachment (never touches `data/library.sqlite`).
pub fn seed_demo_library(db: &dyn SqlBackend, sample_pdf_path: Option<&str>) {
    if db
        .query_rows("SELECT 1 FROM items LIMIT 1", &[])
        .is_ok_and(|rows| !rows.is_empty())
    {
        return;
    }
    let col_ml = create_collection(db, "Clinical AI & Imaging", None, Some(1), CreateCollectionOptions { key: Some("COL00001".into()) }).ok();
    let col_sub = create_collection(db, "Diagnostic Meta-Analyses", Some("COL00001"), Some(1), CreateCollectionOptions { key: Some("COL00002".into()) }).ok();
    let col_sys = create_collection(db, "Systems & Compilers", None, Some(1), CreateCollectionOptions { key: Some("COL00003".into()) }).ok();
    let col_read = create_collection(db, "To Read", None, Some(1), CreateCollectionOptions { key: Some("COL00004".into()) }).ok();

    let _ = set_tag_colors(
        db,
        &json!([
            { "name": "Key Paper", "color": "#2B5FA8", "position": 0 },
            { "name": "Methodology", "color": "#1F7A62", "position": 1 },
            { "name": "Review", "color": "#B76A12", "position": 2 },
            { "name": "GPU", "color": "#6A4FC8", "position": 3 }
        ]),
    );

    let seed_items = [
        (
            "ITEM0001",
            json!({
                "itemType": "journalArticle",
                "title": "Diagnostic accuracy of foundation models in multi-centre radiology workflows: a systematic review and meta-analysis",
                "creators": [
                    { "creatorType": "author", "firstName": "David", "lastName": "Patel" },
                    { "creatorType": "author", "firstName": "Elena", "lastName": "Vance" },
                    { "creatorType": "author", "firstName": "Marcus", "lastName": "Chen" },
                    { "creatorType": "author", "firstName": "Priya", "lastName": "Nair" }
                ],
                "publicationTitle": "The Lancet Digital Health",
                "volume": "8",
                "issue": "4",
                "pages": "e214-e228",
                "date": "2026-04-12",
                "DOI": "10.1016/S2589-7500(26)00042-1",
                "url": "https://doi.org/10.1016/S2589-7500(26)00042-1",
                "abstractNote": "Background: Vision-language foundation models are increasingly deployed across clinical radiology workflows, yet prospective multi-centre evidence remains fragmented. Methods: We searched MEDLINE, Embase, and Cochrane Central for prospective evaluations comparing foundation models against specialist readers across 42 hospitals. Findings: Pooled sensitivity was 0.93 (95% CI 0.90–0.95) and specificity 0.89 (0.86–0.92), with substantial heterogeneity across external sites. Interpretation: Site-level calibration and structured human-in-the-loop oversight remain essential prior to autonomous deployment.",
                "language": "en",
                "extra": "Citation Key: patel2026foundation"
            }),
            vec!["Starred", "Key Paper", "Methodology", "Review"],
            Some("COL00001"),
            true,
        ),
        (
            "ITEM0002",
            json!({
                "itemType": "journalArticle",
                "title": "Enhanced recovery after surgery protocols in hepatobiliary and liver transplantation: updated consensus guidelines",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "Alan B", "lastName": "Jones" },
                    { "creatorType": "author", "firstName": "Hannah", "lastName": "Lindqvist" }
                ],
                "publicationTitle": "New England Journal of Medicine",
                "volume": "394",
                "issue": "9",
                "pages": "812-826",
                "date": "2026-02-26",
                "DOI": "10.1056/NEJMoa2511092",
                "abstractNote": "Standardised perioperative pathways reduce length of stay and postoperative complications following major hepatic resection and orthotopic liver transplantation.",
                "language": "en",
                "extra": "Citation Key: smith2026enhanced"
            }),
            vec!["Key Paper", "Review"],
            Some("COL00002"),
            true,
        ),
        (
            "ITEM0003",
            json!({
                "itemType": "conferencePaper",
                "title": "Sub-millisecond retained-mode GPU layout and text shaping for high-density desktop applications",
                "creators": [
                    { "creatorType": "author", "firstName": "Nathan", "lastName": "Sobo" },
                    { "creatorType": "author", "firstName": "Antonio", "lastName": "Scandurra" }
                ],
                "proceedingsTitle": "Proceedings of the ACM Symposium on User Interface Software and Technology (UIST)",
                "pages": "142-156",
                "date": "2025-10-14",
                "DOI": "10.1145/3654777.3676388",
                "abstractNote": "We describe a hybrid immediate- and retained-mode GPU UI architecture that delivers deterministic 120 Hz frame pacing on commodity hardware without a browser engine.",
                "language": "en",
                "extra": "Citation Key: sobo2025gpu"
            }),
            vec!["Starred", "GPU"],
            Some("COL00003"),
            false,
        ),
        (
            "ITEM0004",
            json!({
                "itemType": "journalArticle",
                "title": "DocLayout-YOLO: Enhancing Document Layout Analysis through Diverse Synthetic Data and Global-to-Local Adaptive Perception",
                "creators": [
                    { "creatorType": "author", "firstName": "Zhiyuan", "lastName": "Zhao" },
                    { "creatorType": "author", "firstName": "Hengrui", "lastName": "Kang" },
                    { "creatorType": "author", "firstName": "Bin", "lastName": "Wang" }
                ],
                "publicationTitle": "IEEE Transactions on Pattern Analysis and Machine Intelligence",
                "volume": "47",
                "issue": "11",
                "pages": "4512-4528",
                "date": "2025-07-03",
                "DOI": "10.1109/TPAMI.2025.3519012",
                "abstractNote": "Document layout analysis is foundational to scholarly PDF reflow, table extraction, and mathematical formula parsing.",
                "language": "en",
                "extra": "Citation Key: zhao2025doclayout"
            }),
            vec!["Methodology", "GPU"],
            Some("COL00001"),
            true,
        ),
        (
            "ITEM0005",
            json!({
                "itemType": "book",
                "title": "Statistical Rethinking: A Bayesian Course with Examples in R and Stan",
                "creators": [
                    { "creatorType": "author", "firstName": "Richard", "lastName": "McElreath" }
                ],
                "publisher": "CRC Press",
                "place": "Boca Raton, FL",
                "edition": "3rd",
                "date": "2024-09-01",
                "ISBN": "978-0367139919",
                "abstractNote": "A hands-on introduction to Bayesian multilevel modeling, causal inference, and directed acyclic graphs for empirical scientists.",
                "language": "en",
                "extra": "Citation Key: mcelreath2024rethinking"
            }),
            vec!["Methodology"],
            Some("COL00004"),
            false,
        ),
        (
            "ITEM0006",
            json!({
                "itemType": "preprint",
                "title": "Hayagriva: Deterministic CSL 1.0.2 Citation Formatting in Safe Rust",
                "creators": [
                    { "creatorType": "author", "firstName": "Laurenz", "lastName": "Mädje" },
                    { "creatorType": "author", "firstName": "Martin", "lastName": "Haug" }
                ],
                "publicationTitle": "arXiv",
                "date": "2024-05-18",
                "url": "https://arxiv.org/abs/2405.11203",
                "abstractNote": "Evaluating a zero-JS Citation Style Language processor against citeproc-js on scholarly corpora of 5,000+ references.",
                "language": "en",
                "extra": "Citation Key: madje2024hayagriva"
            }),
            vec!["Key Paper"],
            Some("COL00003"),
            false,
        ),
    ];

    for (key, data, tags, col_opt, with_att) in seed_items {
        let map = data.as_object().cloned().unwrap_or_default();
        if create_item(db, &map, Some(1), CreateItemOptions { key: Some(key.into()), now_iso: None }).is_ok() {
            let tag_vec: Vec<String> = tags.iter().map(|s| (*s).to_owned()).collect();
            let _ = add_tags(db, key, &tag_vec);
            if let Some(ck) = col_opt {
                let _ = add_items_to_collection(db, ck, &[key.to_owned()]);
            }
            if with_att {
                let att_key = format!("ATT{}", &key[3..]);
                let att_data = json!({
                    "itemType": "attachment",
                    "parentItem": key,
                    "title": "Full Text PDF",
                    "linkMode": "imported_file",
                    "contentType": "application/pdf",
                });
                if let Some(amap) = att_data.as_object() {
                    if create_item(db, amap, Some(1), CreateItemOptions { key: Some(att_key.clone()), now_iso: None }).is_ok() {
                        // `create_item` already inserts the `attachments` row; only attach `path` if provided.
                        if let Some(pdf_path) = sample_pdf_path {
                            let _ = db.execute(
                                "UPDATE attachments SET path = ? WHERE item_key = ?",
                                &[SqlValue::Text(pdf_path.to_owned()), SqlValue::Text(att_key)],
                            );
                        }
                    }
                }
            }
            if key == "ITEM0001" {
                let note_data = json!({
                    "itemType": "note",
                    "parentItem": key,
                    "note": "<div data-schema-version=\"9\"><h2>Key Takeaways</h2><p>Pooled sensitivity reached <strong>0.93</strong> across 42 hospitals, though external calibration varied meaningfully by scanner vendor.</p><ul><li>Check subgroup analysis in Table 2</li><li>Compare calibration curves against local cohort</li></ul></div>"
                });
                if let Some(nmap) = note_data.as_object() {
                    let _ = create_item(db, nmap, Some(1), CreateItemOptions { key: Some("NOTE0001".into()), now_iso: None });
                }
            }
        }
    }

    let _ = (col_ml, col_sub, col_sys, col_read);
    let _ = rebuild_search_index(db);
}
