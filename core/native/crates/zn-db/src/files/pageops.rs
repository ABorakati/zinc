//! PDF page-operation validation and annotation shifting (`core/src/files/pageops.ts`).
//!
//! When pages are deleted from a PDF (`Zotero.PDFWorker.deletePages`), annotations on a deleted
//! page are removed, those on later pages shift up by the number of deleted pages before them
//! (`sortIndex` and a plain numeric `pageLabel` follow), and a highlight's `nextPageRects`
//! continuation onto a deleted next page is dropped. Rotation requires no annotation shift.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_base::error::{CoreError, CoreResult};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftResult {
    pub changed: Vec<Value>,
    pub removed: Vec<String>,
}

/// Validate `deletedPages` from a replace-attachment request: must be absent (`None`) or an array
/// of non-negative 0-based page indexes.
pub fn validate_deleted_pages(raw: Option<&Value>) -> CoreResult<Vec<u32>> {
    let Some(val) = raw else {
        return Ok(Vec::new());
    };
    let Some(arr) = val.as_array() else {
        return Err(CoreError::http(
            400,
            "deletedPages must be an array of 0-based page indexes",
        ));
    };
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        let ok = if let Some(u) = v.as_u64() {
            u32::try_from(u).ok()
        } else if let Some(f) = v.as_f64() {
            if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= u32::MAX as f64 {
                Some(f as u32)
            } else {
                None
            }
        } else {
            None
        };
        match ok {
            Some(p) => out.push(p),
            None => {
                return Err(CoreError::http(
                    400,
                    "deletedPages must be an array of 0-based page indexes",
                ));
            }
        }
    }
    Ok(out)
}

/// Pure annotation shift for deleted 0-based PDF pages.
///
/// Mirrors `shiftAnnotations` in `core/src/files/pageops.ts`, preserving all arbitrary fields on
/// each annotation object.
pub fn shift_annotations(anns: &[Value], deleted: &[u32], now_iso: &str) -> ShiftResult {
    let del: Vec<u32> = deleted.iter().copied().collect::<BTreeSet<_>>().into_iter().collect();
    let gone: BTreeSet<u32> = del.iter().copied().collect();

    let count_before = |p: f64| -> u32 {
        let mut k = 0u32;
        for &d in &del {
            if (d as f64) < p {
                k += 1;
            } else {
                break;
            }
        }
        k
    };

    let mut changed = Vec::new();
    let mut removed = Vec::new();

    for item in anns {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(pos) = obj.get("position").and_then(Value::as_object) else {
            continue;
        };
        let Some(pi_val) = pos.get("pageIndex") else {
            continue;
        };
        let Some(pi_f64) = pi_val.as_f64() else {
            continue;
        };
        let pi_u32 = if pi_f64.is_finite()
            && pi_f64 >= 0.0
            && pi_f64.fract() == 0.0
            && pi_f64 <= u32::MAX as f64
        {
            Some(pi_f64 as u32)
        } else {
            None
        };

        if let Some(p) = pi_u32
            && gone.contains(&p)
        {
            removed.push(id.to_owned());
            continue;
        }

        let shift = count_before(pi_f64);
        let drop_next = pos.contains_key("nextPageRects")
            && pi_u32.is_some_and(|p| p.checked_add(1).is_some_and(|next| gone.contains(&next)));

        if shift == 0 && !drop_next {
            continue;
        }

        let mut np: Map<String, Value> = pos.clone();
        let new_pi_value = if let Some(p_i64) = pi_val.as_i64() {
            Value::from(p_i64 - i64::from(shift))
        } else {
            Value::from(pi_f64 - f64::from(shift))
        };
        np.insert("pageIndex".to_owned(), new_pi_value);
        if drop_next {
            np.remove("nextPageRects");
        }

        let mut b: Map<String, Value> = obj.clone();
        b.insert("position".to_owned(), Value::Object(np));
        b.insert("dateModified".to_owned(), Value::String(now_iso.to_owned()));

        if shift > 0 {
            if let Some(p_u32) = pi_u32 {
                let new_pi = p_u32 - shift;
                if let Some(si) = obj.get("sortIndex").and_then(Value::as_str)
                    && si.len() >= 6
                    && si.as_bytes()[..5].iter().all(u8::is_ascii_digit)
                    && si.as_bytes()[5] == b'|'
                {
                    b.insert(
                        "sortIndex".to_owned(),
                        Value::String(format!("{new_pi:05}{}", &si[5..])),
                    );
                }
                if let Some(label) = obj.get("pageLabel").and_then(Value::as_str)
                    && label == (p_u32 + 1).to_string()
                {
                    b.insert("pageLabel".to_owned(), Value::String((new_pi + 1).to_string()));
                }
            }
        }

        changed.push(Value::Object(b));
    }

    ShiftResult { changed, removed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shift_annotations_deletes_shifts_and_drops_next_page_rects() {
        let anns = vec![
            json!({
                "id": "A0",
                "sortIndex": "00000|000100|00200",
                "pageLabel": "1",
                "position": { "pageIndex": 0, "rects": [[1, 2, 3, 4]], "nextPageRects": [[5, 6, 7, 8]] },
                "dateModified": "2024-01-01T00:00:00Z"
            }),
            json!({
                "id": "A1",
                "sortIndex": "00001|000100|00200",
                "pageLabel": "2",
                "position": { "pageIndex": 1, "rects": [] },
                "dateModified": "2024-01-01T00:00:00Z"
            }),
            json!({
                "id": "A2",
                "sortIndex": "00002|000100|00200",
                "pageLabel": "iv",
                "position": { "pageIndex": 2, "rects": [] },
                "dateModified": "2024-01-01T00:00:00Z"
            }),
            json!({
                "id": "A3",
                "sortIndex": "00003|000100|00200",
                "pageLabel": "4",
                "position": { "pageIndex": 3, "rects": [] },
                "dateModified": "2024-01-01T00:00:00Z"
            }),
        ];

        let res = shift_annotations(&anns, &[1, 1], "2026-01-01T00:00:00Z");
        assert_eq!(res.removed, vec!["A1"]);
        assert_eq!(res.changed.len(), 3);

        // A0: pageIndex stays 0, nextPageRects dropped because page 1 was deleted
        assert_eq!(res.changed[0]["id"], "A0");
        assert_eq!(res.changed[0]["position"]["pageIndex"], 0);
        assert!(res.changed[0]["position"].get("nextPageRects").is_none());
        assert_eq!(res.changed[0]["dateModified"], "2026-01-01T00:00:00Z");

        // A2: pageIndex 2 -> 1, sortIndex updated, non-numeric pageLabel "iv" preserved
        assert_eq!(res.changed[1]["id"], "A2");
        assert_eq!(res.changed[1]["position"]["pageIndex"], 1);
        assert_eq!(res.changed[1]["sortIndex"], "00001|000100|00200");
        assert_eq!(res.changed[1]["pageLabel"], "iv");

        // A3: pageIndex 3 -> 2, sortIndex & numeric pageLabel "4" -> "3"
        assert_eq!(res.changed[2]["id"], "A3");
        assert_eq!(res.changed[2]["position"]["pageIndex"], 2);
        assert_eq!(res.changed[2]["sortIndex"], "00002|000100|00200");
        assert_eq!(res.changed[2]["pageLabel"], "3");
    }

    #[test]
    fn validate_deleted_pages_rejects_negative_or_non_array() {
        assert_eq!(validate_deleted_pages(None).unwrap(), Vec::<u32>::new());
        assert_eq!(validate_deleted_pages(Some(&json!([0, 2]))).unwrap(), vec![0, 2]);
        assert!(validate_deleted_pages(Some(&json!([-1]))).is_err());
        assert!(validate_deleted_pages(Some(&json!([1.5]))).is_err());
        assert!(validate_deleted_pages(Some(&json!("1"))).is_err());
        assert!(validate_deleted_pages(Some(&json!(null))).is_err());
    }
}
