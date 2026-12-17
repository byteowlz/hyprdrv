//! Keep model IDs only. Route and credential selection always come from
//! the user's profile, never from an advertised URL.
use serde_json::Value;

const INVALID: &str = "Expected an EAVS v1 serving catalog.";
const MAX_PROVIDERS: usize = 256;
const MAX_MODELS: usize = 4096;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Model {
    pub provider: String,
    pub model: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Catalog {
    pub planners: Vec<Model>,
    pub decisions: Vec<Model>,
}

// Match the subset of provider and model IDs supported by the gateway client.
fn provider(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 120
            && !matches!(*id, "v1" | "v2" | "v1alpha" | "v1beta")
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

fn model(provider: &str, row: &Value) -> Option<Model> {
    let id = row["id"].as_str()?;
    if id.is_empty()
        || id.len() > 120
        || id.trim() != id
        || id.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
    {
        return None;
    }
    if let Some(input) = row.get("input")
        && !input.as_array()?.iter().any(|kind| kind == "text")
    {
        return None;
    }
    Some(Model {
        provider: provider.into(),
        model: id.into(),
    })
}

// OpenAI-compatible servers generally list IDs without an operation or
// capability contract. Treat them as candidates and let the user probe one.
pub(crate) fn parse_openai(reply: &Value) -> Result<Catalog, &'static str> {
    const MALFORMED: &str = "Expected an OpenAI-compatible model list.";
    let rows = reply["data"].as_array().ok_or(MALFORMED)?;
    if rows.len() > MAX_MODELS || !reply["error"].is_null() {
        return Err(MALFORMED);
    }
    let mut planners: Vec<_> = rows.iter().filter_map(|row| model("openai", row)).collect();
    planners.sort_unstable();
    planners.dedup();
    Ok(Catalog {
        planners,
        decisions: Vec::new(),
    })
}

pub(crate) fn parse(reply: &Value) -> Result<Catalog, &'static str> {
    if reply["schema_version"] != 1
        || reply["scope"] != "key-filtered-chat-candidates"
        || !reply["error"].is_null()
    {
        return Err(INVALID);
    }
    let providers = reply["providers"].as_array().ok_or(INVALID)?;
    // EAVS omits the classifiers field when it has no rows for this key.
    let classifiers = match reply.get("classifiers") {
        Some(rows) => rows.as_array().ok_or(INVALID)?.as_slice(),
        None => &[],
    };
    if providers.len() > MAX_PROVIDERS || classifiers.len() > MAX_MODELS {
        return Err(INVALID);
    }
    let mut count = classifiers.len();
    let mut catalog = Catalog::default();
    for service in providers {
        let rows = service["models"].as_array().ok_or(INVALID)?;
        count += rows.len();
        if count > MAX_MODELS {
            return Err(INVALID);
        }
        let Some(id) = provider(&service["id"]) else {
            continue;
        };
        if service["operation"] != "chat" {
            continue;
        }
        let path = format!("/{id}/v1/chat/completions");
        for row in rows {
            // EAVS may specify a different native API for an individual model.
            // An incomplete override must not inherit half of the parent route.
            let route = if row.get("api").is_some() || row.get("request_path").is_some() {
                row
            } else {
                service
            };
            if route["api"] == "openai-completions"
                && route["request_path"] == path
                && let Some(candidate) = model(id, row)
            {
                catalog.planners.push(candidate);
            }
        }
    }
    for row in classifiers {
        let Some(id) = provider(&row["provider"]) else {
            continue;
        };
        if row["type"] == "classifier"
            && row["api"] == "typesafe-system-one"
            && row["request_path"] == format!("/{id}/v1/systemone")
            && let Some(candidate) = model(id, row)
        {
            catalog.decisions.push(candidate);
        }
    }
    for rows in [&mut catalog.planners, &mut catalog.decisions] {
        rows.sort_unstable();
        rows.dedup();
    }
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn direct_ids_are_deduplicated_and_never_redirect_the_connection() {
        let reply = json!({"data":[
            {"id":"org/model", "provider":"untrusted", "request_path":"https://other.invalid"},
            {"id":"a"}, {"id":"org/model"}, {"id":"bad\nid"}, {"id":"\u{202e}"},
            {"id":"images", "input":["image"]}, {"type":"classifier"}
        ]});
        let catalog = parse_openai(&reply).unwrap();
        assert_eq!(
            catalog.planners,
            ["a", "org/model"].map(|id| Model {
                provider: "openai".into(),
                model: id.into()
            })
        );
        assert!(catalog.decisions.is_empty());
        assert!(parse_openai(&json!({"models":[]})).is_err());
        assert!(parse_openai(&json!({"data":[],"error":{"message":"failed"}})).is_err());
        assert!(parse_openai(&json!({"data":vec![Value::Null;MAX_MODELS+1]})).is_err());
    }

    fn example() -> Value {
        json!({
            "schema_version": 1, "scope": "key-filtered-chat-candidates",
            "providers": [{
                "id":"a", "operation":"chat", "api":"openai-completions",
                "request_path":"/a/v1/chat/completions",
                "models":[{"id":"org/text","name":"Display label","input":["text","image"]}]
            }]
        })
    }

    #[test]
    fn omitted_classifiers_do_not_imply_a_decision_model() {
        let mut data = example();
        let expected = Catalog {
            planners: vec![Model {
                provider: "a".into(),
                model: "org/text".into(),
            }],
            decisions: vec![],
        };
        assert_eq!(parse(&data).unwrap(), expected);
        data["classifiers"] = json!([]);
        assert_eq!(parse(&data).unwrap(), expected);
    }

    #[test]
    fn only_direct_system_one_routes_are_decisions() {
        let mut data = example();
        let valid = json!({
            "type":"classifier", "api":"typesafe-system-one", "provider":"b", "id":"org/choice",
            "input":["text"], "request_path":"/b/v1/systemone"
        });
        let mut rows = vec![valid.clone(), valid.clone()];
        for (field, value) in [
            ("type", "chat"),
            ("api", "openai-completions"),
            ("provider", "../b"),
            ("request_path", "/a/v1/systemone"),
            ("request_path", "https://example.test/b/v1/systemone"),
            ("id", "bad\nname"),
        ] {
            let mut row = valid.clone();
            row["id"] = json!("unsupported");
            row[field] = json!(value);
            rows.push(row);
        }
        data["classifiers"] = Value::Array(rows);
        let parsed = parse(&data).unwrap();
        assert_eq!(
            parsed.decisions,
            [Model {
                provider: "b".into(),
                model: "org/choice".into()
            }]
        );
        assert_eq!(parsed.planners.len(), 1);
    }

    #[test]
    fn model_route_overrides_must_be_complete_and_text_capable() {
        let mut data = example();
        let service = &mut data["providers"][0];
        service["api"] = json!("anthropic-messages");
        service["request_path"] = json!("/a/v1/messages");
        service["models"] = json!([
            {"id":"inherited"},
            {"id":"text", "api":"openai-completions","request_path":"/a/v1/chat/completions"},
            {"id":"wrong", "api":"openai-completions","request_path":"/b/v1/chat/completions"},
            {"id":"partial", "api":"openai-completions"},
            {"id":"image", "api":"openai-completions","request_path":"/a/v1/chat/completions","input":["image"]}
        ]);
        let rows = parse(&data).unwrap().planners;
        assert_eq!(
            rows,
            [Model {
                provider: "a".into(),
                model: "text".into()
            }]
        );
    }

    #[test]
    fn malformed_or_oversized_envelopes_do_not_return_partial_results() {
        for (field, value) in [
            ("schema_version", json!(2)),
            ("scope", json!("global")),
            ("providers", json!(null)),
            ("classifiers", json!({})),
            ("error", json!("unavailable")),
            ("classifiers", Value::Array(vec![Value::Null; MAX_MODELS])),
        ] {
            let mut data = example();
            data[field] = value;
            assert_eq!(parse(&data), Err(INVALID));
        }
    }
}
