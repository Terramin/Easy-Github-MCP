//! The `tools_guide` tool: one readable summary of every tool - which part and provider serves
//! it, its category, tier, what it does and the arguments it takes.
//!
//! The same catalog feeds it as the MCP `tools/list`, so it can never drift from what is
//! actually callable. Filters (`part`, `category`, `tier`) narrow the answer; `detail: "brief"`
//! leaves the argument lists out.

use serde_json::{json, Value};

use crate::config::{Part, Provider, TOOLS};
use crate::providers::{self, ToolOutput};

/// The parts that serve the tool, as ids.
fn parts_of(name: &str) -> Vec<&'static str> {
    Part::ALL.into_iter().filter(|part| part.allows(name)).map(Part::id).collect()
}

/// The argument names of a tool, marking the required ones.
fn arguments(name: &str) -> (Vec<String>, Vec<String>) {
    let schema = providers::schema(name);
    let required: Vec<String> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let names: Vec<String> = schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default();
    (names, required)
}

pub fn overview(args: &Value) -> Result<ToolOutput, String> {
    let part_filter = args.get("part").and_then(Value::as_str);
    if let Some(part) = part_filter {
        if Part::from_id(part).is_none() {
            return Err(format!("unknown part '{part}' ({})", Part::ALL.iter().map(|part| part.id()).collect::<Vec<_>>().join(", ")));
        }
    }
    let category_filter = args.get("category").and_then(Value::as_str).map(|value| value.to_ascii_lowercase());
    let tier_filter = args.get("tier").and_then(Value::as_str).map(|value| value.to_ascii_lowercase());
    let brief = args.get("detail").and_then(Value::as_str) == Some("brief");

    let mut entries: Vec<Value> = Vec::new();
    for tool in TOOLS {
        let parts = parts_of(tool.name);
        if let Some(part) = part_filter {
            if !parts.contains(&part) {
                continue;
            }
        }
        if let Some(category) = &category_filter {
            if !tool.category.label().to_ascii_lowercase().contains(category.as_str()) {
                continue;
            }
        }
        if let Some(tier) = &tier_filter {
            if tool.tier.label() != tier {
                continue;
            }
        }
        let (names, required) = arguments(tool.name);
        entries.push(json!({
            "name": tool.name,
            "parts": parts,
            "provider": tool.provider().label(),
            "category": tool.category.label(),
            "tier": tool.tier.label(),
            "readOnly": tool.read_only,
            "destructive": tool.destructive,
            "summary": tool.summary,
            "arguments": names,
            "required": required,
        }));
    }
    if entries.is_empty() {
        return Err("no tool matched those filters".to_string());
    }

    // The text is grouped the way the permissions tree is: part, provider, category.
    let mut text = format!("# Easy MCP tools ({} shown)\n", entries.len());
    for part in Part::ALL {
        if let Some(filter) = part_filter {
            if filter != part.id() {
                continue;
            }
        }
        let in_part: Vec<&Value> = entries.iter().filter(|entry| entry["parts"].as_array().is_some_and(|parts| parts.iter().any(|value| value == part.id()))).collect();
        if in_part.is_empty() {
            continue;
        }
        text.push_str(&format!("\n## {} - {}\n", part.id(), part.summary()));
        for provider in Provider::ALL {
            let in_provider: Vec<&&Value> = in_part.iter().filter(|entry| entry["provider"] == provider.label()).collect();
            if in_provider.is_empty() {
                continue;
            }
            text.push_str(&format!("\n### {}\n", provider.label()));
            for category in provider.categories() {
                let in_category: Vec<&&&Value> = in_provider.iter().filter(|entry| entry["category"] == category.label()).collect();
                if in_category.is_empty() {
                    continue;
                }
                text.push_str(&format!("\n{}:\n", category.label()));
                for entry in in_category {
                    let tier = entry["tier"].as_str().unwrap_or("");
                    text.push_str(&format!("- {} [{tier}] - {}\n", entry["name"].as_str().unwrap_or(""), entry["summary"].as_str().unwrap_or("")));
                    if brief {
                        continue;
                    }
                    let required: Vec<&str> = entry["required"].as_array().map(|items| items.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                    let optional: Vec<&str> = entry["arguments"]
                        .as_array()
                        .map(|items| items.iter().filter_map(Value::as_str).filter(|name| !required.contains(name)).collect())
                        .unwrap_or_default();
                    if !required.is_empty() {
                        text.push_str(&format!("    required: {}\n", required.join(", ")));
                    }
                    if !optional.is_empty() {
                        text.push_str(&format!("    optional: {}\n", optional.join(", ")));
                    }
                }
            }
        }
    }

    let counts = json!({
        "tools": entries.len(),
        "byTier": {
            "read": entries.iter().filter(|entry| entry["tier"] == "read").count(),
            "write": entries.iter().filter(|entry| entry["tier"] == "write").count(),
            "admin": entries.iter().filter(|entry| entry["tier"] == "admin").count(),
        },
        "byPart": Part::ALL.iter().map(|part| (part.id().to_string(), Value::from(entries.iter().filter(|entry| entry["parts"].as_array().is_some_and(|parts| parts.iter().any(|value| value == part.id()))).count() as u64))).collect::<serde_json::Map<String, Value>>(),
    });
    Ok(ToolOutput::text(text).with_structured(json!({ "counts": counts, "tools": entries })))
}

/// The schema of the `tools_guide` tool itself - kept here so the catalog only names it.
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "part": { "type": "string", "enum": Part::ALL.iter().map(|part| part.id()).collect::<Vec<_>>(), "description": "Only tools served by this part." },
            "category": { "type": "string", "description": "Only tools whose category label contains this text (case-insensitive)." },
            "tier": { "type": "string", "enum": ["read", "write", "admin"], "description": "Only tools of this tier." },
            "detail": { "type": "string", "enum": ["full", "brief"], "description": "full (default) lists arguments, brief does not." }
        },
        "required": []
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_at_least_one_part() {
        for tool in TOOLS {
            assert!(!parts_of(tool.name).is_empty(), "{} is served by no part", tool.name);
        }
    }

    #[test]
    fn the_overview_lists_everything_and_filters() {
        let all = overview(&json!({})).expect("an overview");
        let structured = all.structured.expect("structured");
        assert_eq!(structured["counts"]["tools"], TOOLS.len());
        let media = overview(&json!({ "part": "3dmodel", "category": "uv" })).expect("a filtered overview");
        let structured = media.structured.expect("structured");
        assert!(structured["tools"].as_array().is_some_and(|tools| !tools.is_empty()));
        assert!(structured["tools"].as_array().unwrap().iter().all(|tool| tool["category"] == "UV & textures"));
        assert!(overview(&json!({ "part": "nope" })).is_err());
        assert!(overview(&json!({ "category": "no such category" })).is_err());
    }

    #[test]
    fn the_schema_is_an_object() {
        assert_eq!(schema()["type"], "object");
    }
}
