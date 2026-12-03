//! Lightweight JSON Schema checking for tool arguments: required fields and primitive types,
//! with the lossless coercions models commonly need ("5" -> 5, "true" -> true).

use serde_json::{Map, Value};

/// Validate `args` against `schema`, coercing in place. Returns a model-readable error.
pub fn validate_arguments(schema: &Value, args: &mut Value) -> Result<(), String> {
    let mut errors = Vec::new();
    check(schema, args, "", &mut errors);
    if errors.is_empty() { Ok(()) } else { Err(format!("Invalid arguments:\n- {}", errors.join("\n- "))) }
}

fn check(schema: &Value, value: &mut Value, path: &str, errors: &mut Vec<String>) {
    let label = if path.is_empty() { "arguments".to_string() } else { path.to_string() };
    let types = schema_types(schema);
    if !types.is_empty() && !types.iter().any(|t| matches_type(t, value)) {
        if let Some(coerced) = types.iter().find_map(|t| coerce(t, value)) {
            *value = coerced;
        } else {
            errors.push(format!("{label}: expected {}, got {}", types.join(" or "), describe(value)));
            return;
        }
    }
    // `10.0` is the integer 10, and tools read it as one (`as_u64` of a float is nothing at all).
    if let Some(whole) =
        value.as_f64().filter(|_| value.is_f64() && types.contains(&"integer") && !types.contains(&"number"))
    {
        *value = Value::from(whole as i64);
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        errors.push(format!("{label}: must be one of {}", Value::Array(allowed.clone())));
    }
    match value {
        Value::Object(object) => check_object(schema, object, path, errors),
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items") {
                for (i, item) in items.iter_mut().enumerate() {
                    check(item_schema, item, &format!("{label}[{i}]"), errors);
                }
            }
        }
        _ => {}
    }
}

fn check_object(schema: &Value, object: &mut Map<String, Value>, path: &str, errors: &mut Vec<String>) {
    let properties = schema.get("properties").and_then(Value::as_object);
    // Models often send null for omitted optional fields. It is taken out before `required` is
    // checked, so a null for a required field that does not allow null counts as missing rather
    // than passing the check and reaching the tool as an absent key.
    if let Some(properties) = properties {
        for (name, property_schema) in properties {
            if object.get(name).is_some_and(Value::is_null) && !schema_types(property_schema).contains(&"null") {
                object.remove(name);
            }
        }
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(name) {
                errors.push(format!("{}: missing required property", join(path, name)));
            }
        }
    }
    if let Some(properties) = properties {
        for (name, property_schema) in properties {
            if let Some(value) = object.get_mut(name) {
                check(property_schema, value, &join(path, name), errors);
            }
        }
    }
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() { name.to_string() } else { format!("{path}.{name}") }
}

fn schema_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    }
}

fn matches_type(expected: &str, value: &Value) -> bool {
    match expected {
        "string" => value.is_string(),
        "number" => value.is_number(),
        // A whole float is an integer only where one can hold it: a tool reads it as an `i64`, and
        // `1e30` would reach it as no number at all, or as the largest there is. `i64::MAX` itself
        // is no float, so the upper bound is the one above it, left out.
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value.as_f64().is_some_and(|f| f.fract() == 0.0 && (-(2f64.powi(63))..2f64.powi(63)).contains(&f))
        }
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn coerce(expected: &str, value: &Value) -> Option<Value> {
    let text = value.as_str()?.trim();
    match expected {
        "integer" => text.parse::<i64>().ok().map(Value::from),
        "number" => text.parse::<f64>().ok().and_then(|f| serde_json::Number::from_f64(f).map(Value::Number)),
        "boolean" => match text {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        // Some models send arrays and objects as JSON-encoded strings.
        "array" | "object" => serde_json::from_str::<Value>(text).ok().filter(|v| matches_type(expected, v)),
        _ => None,
    }
}

fn describe(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": { "type": "string" },
                "limit": { "type": "integer" },
                "edits": { "type": "array", "items": { "type": "object", "required": ["oldText"], "properties": { "oldText": { "type": "string" } } } }
            }
        })
    }

    #[test]
    fn coerces_numeric_strings_and_drops_null_optionals() {
        let mut args = json!({ "path": "a", "limit": "10", "edits": null });
        validate_arguments(&schema(), &mut args).unwrap();
        assert_eq!(args, json!({ "path": "a", "limit": 10 }));
    }

    #[test]
    fn reports_missing_and_nested_errors() {
        let mut args = json!({ "edits": "[{\"x\":1}]" });
        let error = validate_arguments(&schema(), &mut args).unwrap_err();
        assert!(error.contains("path: missing required property"), "{error}");
        assert!(error.contains("edits[0].oldText: missing required property"), "{error}");
    }

    #[test]
    fn null_for_a_required_field_is_missing() {
        let mut args = json!({ "path": null });
        let error = validate_arguments(&schema(), &mut args).unwrap_err();
        assert!(error.contains("path: missing required property"), "{error}");
    }

    #[test]
    fn null_stays_for_a_required_field_that_allows_it() {
        let schema =
            json!({ "type": "object", "required": ["note"], "properties": { "note": { "type": ["string", "null"] } } });
        let mut args = json!({ "note": null });
        validate_arguments(&schema, &mut args).unwrap();
        assert_eq!(args, json!({ "note": null }));
    }

    #[test]
    fn a_float_out_of_an_integers_range_is_refused() {
        for limit in [json!(1e30), json!(-1e30), json!(9.3e18), json!("1e30"), json!(1.5)] {
            let error = validate_arguments(&schema(), &mut json!({ "path": "a", "limit": limit })).unwrap_err();
            assert!(error.contains("limit: expected integer"), "{limit}: {error}");
        }
        for limit in [json!(10.0), json!(-9.0e18), json!(u64::MAX)] {
            let mut args = json!({ "path": "a", "limit": limit });
            validate_arguments(&schema(), &mut args).unwrap();
            assert!(!args["limit"].is_f64(), "a tool reads it as an integer");
        }
    }
}
