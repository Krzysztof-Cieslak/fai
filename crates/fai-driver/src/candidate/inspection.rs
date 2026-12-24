//! Pass the selected file and byte position into the installed workspace.
//! The same verified image serves command-line queries and editor reads.

use fai_db::SourceFile;
use fai_diagnostics::{Diagnostic, SCHEMA_VERSION};
use serde_json::{Value, json};

use super::transport::inspect;
use crate::{QueryRequest, QueryResult, Session};

pub(crate) fn query(session: &Session, request: &QueryRequest) -> QueryResult {
    let result = inspect(session, request).and_then(|mut reply| {
        let ok = reply.data["ok"].as_bool().ok_or("missing inspection status")?;
        let Value::String(json) = reply.data["rendered"].take() else {
            return Err("missing rendered query response".to_owned());
        };
        Ok(QueryResult { human: json.clone(), json, ok })
    });
    result.unwrap_or_else(|reason| {
        QueryResult::from_serializable(
            &json!({"schemaVersion": SCHEMA_VERSION, "error": reason}),
            false,
        )
    })
}

/// Collect checked diagnostics for the editor snapshot.
pub fn editor_diagnostics(session: &Session) -> Result<Vec<Diagnostic>, String> {
    inspect(session, &json!({"Diagnostics":{}}))?.diagnostics(session.db())
}

/// Read semantic information using source identities in this workspace.
pub fn editor_read(
    session: &Session,
    file: Option<SourceFile>,
    operation: &Value,
) -> Result<Value, String> {
    let db = session.db();
    let request = json!({"Editor":{
        "source":file.map(|f| f.source(db).raw()),
        "standard":file.is_some_and(|f| f.is_std(db)),
        "query":operation,
    }});
    editor_response(inspect(session, &request)?.data)
}

fn editor_response(mut response: Value) -> Result<Value, String> {
    match (
        response["ok"].as_bool(),
        response.get("problem").and_then(Value::as_str),
        response.get("value"),
    ) {
        (Some(true), None, Some(_)) if response.get("problem").is_none() => {
            Ok(response["value"].take())
        }
        (Some(false), Some(reason), None) => Err(reason.to_owned()),
        _ => Err("invalid editor response".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_null_answer_is_a_successful_read() {
        let response = json!({"ok":true, "value":null});
        assert_eq!(editor_response(response), Ok(Value::Null));
    }

    #[test]
    fn a_rejected_rename_keeps_its_explanation() {
        let response = json!({"ok":false, "problem":"name capture"});
        assert_eq!(editor_response(response), Err("name capture".to_owned()));
    }

    #[test]
    fn a_missing_answer_is_a_transport_error() {
        assert!(editor_response(json!({"ok":true})).is_err());
    }

    #[test]
    fn a_failed_read_cannot_publish_locations() {
        let response = json!({"ok":false, "value":[{"source":1}], "problem":"name capture"});
        assert_eq!(editor_response(response), Err("invalid editor response".to_owned()));
    }

    #[test]
    fn a_successful_read_cannot_carry_an_error() {
        assert!(editor_response(json!({"ok":true, "value":[], "problem":null})).is_err());
    }
}
