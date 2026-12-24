//! Resolve source ids from a Fai editor answer to native document URIs.
//! Send each referenced snapshot once, even for many occurrences in one file.

use std::collections::BTreeSet;

use fai_db::SourceFile;
use fai_driver::candidate;
use fai_span::SourceId;
use lsp_types::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::Host;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind")]
pub(super) enum Query {
    Hover { offset: u32 },
    Definition { offset: u32 },
    References { offset: u32, declaration: bool },
    Prepare { offset: u32 },
    Rename { offset: u32, name: String },
    Complete { offset: u32 },
    Signature { offset: u32 },
    Actions { start: u32, end: u32 },
    Hints { start: u32, end: u32 },
    Format { hunks: bool },
    Tokens,
    Outline,
    Symbols { search: String },
}

fn source_ids(value: &Value, ids: &mut BTreeSet<u32>) {
    match value {
        Value::Object(row) => {
            if row.contains_key("byteStart")
                && let Some(raw) = row.get("source").and_then(Value::as_u64)
                && let Ok(id) = u32::try_from(raw)
            {
                ids.insert(id);
            }
            for child in row.values() {
                source_ids(child, ids);
            }
        }
        Value::Array(items) => {
            for child in items {
                source_ids(child, ids);
            }
        }
        _ => {}
    }
}

impl Host {
    fn snapshot(&self, id: u32) -> Option<Value> {
        let db = self.session.db();
        let file = db.source_file(SourceId::new(id))?;
        let uri = if file.is_std(db) {
            self.standard.uri(file.path(db)).cloned()?
        } else {
            Url::from_file_path(self.root.join(file.path(db))).ok()?
        };
        Some(json!({
            "source":id, "uri":uri, "text":file.text(db),
            "readOnly":self.session.is_read_only(file),
        }))
    }

    pub(super) fn inspect(&self, file: Option<SourceFile>, query: Query) -> Result<Value, String> {
        let value = if let Query::Format { hunks } = query {
            let Some(file) = file.filter(|&f| !self.session.is_read_only(f)) else {
                return Ok(Value::Null);
            };
            let formatted = self.session.format(&[file]);
            let Some(output) = formatted.files.first() else { return Ok(Value::Null) };
            if hunks {
                line_changes(file.text(self.session.db()), &output.formatted)
            } else {
                json!(output.formatted)
            }
        } else {
            candidate::editor_read(&self.session, file, &json!(query))?
        };
        let mut ids = BTreeSet::new();
        source_ids(&value, &mut ids);
        let files = ids.into_iter().filter_map(|id| self.snapshot(id)).collect();
        let mut packet = serde_json::Map::new();
        packet.insert("files".into(), Value::Array(files));
        packet.insert("value".into(), value);
        Ok(Value::Object(packet))
    }
}

fn line_changes(original: &str, formatted: &str) -> Value {
    use similar::{DiffTag, TextDiff};
    let diff = TextDiff::from_lines(original, formatted);
    let lines = diff.new_slices();
    let changes = diff.ops().iter().filter_map(|op| {
        let (tag, old, new) = op.as_tag_tuple();
        (tag != DiffTag::Equal).then(|| {
            json!({
                "start":old.start, "end":old.end,"text":lines[new].concat(),
            })
        })
    });
    Value::Array(changes.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nested_answer_requests_each_source_once() {
        let value = json!([
            {"span":{"source":9,"byteStart":0,"byteEnd":2},
             "children":[{"span":{"source":4,"byteStart":1,"byteEnd":3}}]},
            {"span":{"source":9,"byteStart":21,"byteEnd":23}}
        ]);
        let mut ids = BTreeSet::new();
        source_ids(&value, &mut ids);
        assert_eq!(ids, BTreeSet::from([4, 9]));
    }

    #[test]
    fn a_contract_source_is_text_not_a_snapshot_reference() {
        let mut ids = BTreeSet::new();
        source_ids(
            &json!({"source":"example: n = 3","span":{"file":"A.fai","byteStart":10}}),
            &mut ids,
        );
        assert!(ids.is_empty());
    }

    #[test]
    fn a_large_source_id_cannot_wrap_to_a_different_file() {
        let mut ids = BTreeSet::new();
        source_ids(&json!({"source":4294967296_u64, "byteStart":0, "byteEnd":1}), &mut ids);
        assert!(ids.is_empty());
    }
}
