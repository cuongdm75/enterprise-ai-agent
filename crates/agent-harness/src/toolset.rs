use std::collections::{HashMap, HashSet};

use agent_types::ToolSpec;

#[derive(Debug, Clone)]
pub struct ToolsetSelection {
    pub tools: Vec<ToolSpec>,
    pub available: usize,
    pub dropped: Vec<String>,
}

pub fn select_toolset(all: Vec<ToolSpec>, preferred: &[String], cap: usize) -> ToolsetSelection {
    let available = all.len();
    let mut by_name: HashMap<String, ToolSpec> = HashMap::with_capacity(all.len());
    let mut order = Vec::with_capacity(all.len());
    for spec in all {
        if !by_name.contains_key(&spec.name) {
            order.push(spec.name.clone());
            by_name.insert(spec.name.clone(), spec);
        }
    }

    let mut ordered = Vec::with_capacity(by_name.len());
    let mut seen = HashSet::with_capacity(by_name.len());

    for name in preferred {
        if seen.insert(name.clone())
            && let Some(spec) = by_name.remove(name)
        {
            ordered.push(spec);
        }
    }

    for name in order {
        if let Some(spec) = by_name.remove(&name) {
            ordered.push(spec);
        }
    }

    if ordered.len() <= cap {
        return ToolsetSelection {
            tools: ordered,
            available,
            dropped: Vec::new(),
        };
    }

    let dropped = ordered[cap..].iter().map(|t| t.name.clone()).collect();
    ordered.truncate(cap);
    ToolsetSelection {
        tools: ordered,
        available,
        dropped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_string(),
            description: format!("Tool {name}"),
            input_schema: json!({ "type": "object" }),
        }
    }

    #[test]
    fn prioritizes_preferred_and_records_dropped() {
        let all = (1..=45).map(|i| spec(&format!("app__t{i}"))).collect();
        let preferred = vec![
            "app__t42".to_string(),
            "app__t45".to_string(),
            "app__t42".to_string(), // duplicate ignored
            "app__missing".to_string(),
        ];

        let sel = select_toolset(all, &preferred, 40);
        assert_eq!(sel.available, 45);
        assert_eq!(sel.tools.len(), 40);
        assert_eq!(sel.tools[0].name, "app__t42");
        assert_eq!(sel.tools[1].name, "app__t45");
        assert_eq!(sel.tools[2].name, "app__t1");
        assert_eq!(sel.dropped.len(), 5);
        assert!(sel.dropped.contains(&"app__t44".to_string()));
        assert!(!sel.dropped.contains(&"app__t42".to_string()));
    }
}
