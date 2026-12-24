use crate::tasks::SourceLocation;
use serde_json::{Map, Value};

use super::SourceMap;

const AUTHORED_TASK_SOURCE_FIELDS: &[&str] = &[
    "command",
    "script",
    "description",
    "scriptShell",
    "shellOptions",
    "hermetic",
    "dir",
    "args",
    "env",
    "dependsOn",
    "cleanup",
    "inputs",
    "outputs",
    "cache",
    "labels",
    "params",
    "timeout",
    "retry",
    "continueOnError",
    "outputStyle",
    "captures",
    "runtime",
];

pub(super) struct TaskSourceMaps<'source> {
    pub definitions: &'source SourceMap,
    pub callers: Option<&'source SourceMap>,
}

pub(super) fn enrich_task_sources(
    value: &mut Value,
    instance_path: &str,
    maps: TaskSourceMaps<'_>,
) {
    TaskSourceContext {
        instance_path,
        maps,
    }
    .enrich(value, "");
}

struct TaskSourceContext<'source> {
    instance_path: &'source str,
    maps: TaskSourceMaps<'source>,
}

impl TaskSourceContext<'_> {
    fn enrich(&self, value: &mut Value, field_path: &str) {
        match value {
            Value::Object(obj) => {
                self.enrich_object(obj, field_path);
                self.enrich_children(obj, field_path);
            }
            Value::Array(items) => {
                for (i, child) in items.iter_mut().enumerate() {
                    self.enrich(child, &format!("{field_path}[{i}]"));
                }
            }
            _ => {}
        }
    }

    fn enrich_object(&self, obj: &mut Map<String, Value>, field_path: &str) {
        // The maps that hold named nodes, and a group, hold tasks, services
        // and images under names of their own: one called `command` makes
        // the map look like a task.
        if NODE_MAPS.contains(&field_path)
            || obj.get("type").and_then(Value::as_str) == Some("group")
            || !is_executable_task_object(obj)
        {
            return;
        }

        if !obj.contains_key("_source")
            && let Some(source) = self.definition_source(field_path, obj)
            && let Some(value) = source_value(source)
        {
            obj.insert("_source".to_string(), value);
        }

        if !obj.contains_key("_callerSource")
            && let Some(callers) = self.maps.callers
            && let Some(source) = self.source_for_field(field_path, obj, callers)
            && let Some(value) = source_value(source)
        {
            obj.insert("_callerSource".to_string(), value);
        }
    }

    fn enrich_children(&self, obj: &mut Map<String, Value>, field_path: &str) {
        for (key, child) in obj.iter_mut() {
            if key.starts_with('_') {
                continue;
            }
            // A task filter has a `command` like a task does; `contexts`
            // holds no tasks.
            if field_path.is_empty() && key == "contexts" {
                continue;
            }

            let child_path = if field_path.is_empty() {
                key.clone()
            } else {
                format!("{field_path}.{key}")
            };
            self.enrich(child, &child_path);
        }
    }

    fn definition_source(
        &self,
        field_path: &str,
        obj: &Map<String, Value>,
    ) -> Option<&SourceLocation> {
        let exact = self.meta_key(field_path);
        Self::executable_body_source(&exact, obj, self.maps.definitions)
            .or_else(|| Self::authored_task_field_source(&exact, obj, self.maps.definitions))
            .or_else(|| self.maps.definitions.get(&exact))
            .or_else(|| self.source_for_nearest_ancestor(field_path, self.maps.definitions))
    }

    fn source_for_field<'a>(
        &self,
        field_path: &str,
        obj: &Map<String, Value>,
        sources: &'a SourceMap,
    ) -> Option<&'a SourceLocation> {
        let exact = self.meta_key(field_path);
        sources
            .get(&exact)
            .or_else(|| Self::executable_body_source(&exact, obj, sources))
            .or_else(|| Self::authored_task_field_source(&exact, obj, sources))
            .or_else(|| self.source_for_nearest_ancestor(field_path, sources))
    }

    fn executable_body_source<'a>(
        exact: &str,
        obj: &Map<String, Value>,
        sources: &'a SourceMap,
    ) -> Option<&'a SourceLocation> {
        ["command", "script"]
            .iter()
            .filter(|field| obj.contains_key(**field))
            .find_map(|field| sources.get(&format!("{exact}.{field}")))
    }

    fn authored_task_field_source<'a>(
        exact: &str,
        obj: &Map<String, Value>,
        sources: &'a SourceMap,
    ) -> Option<&'a SourceLocation> {
        AUTHORED_TASK_SOURCE_FIELDS
            .iter()
            .filter(|field| obj.contains_key(**field))
            .find_map(|field| Self::source_for_task_field(exact, field, sources))
    }

    fn source_for_task_field<'a>(
        exact: &str,
        field: &str,
        sources: &'a SourceMap,
    ) -> Option<&'a SourceLocation> {
        let field_key = format!("{exact}.{field}");
        sources
            .get(&field_key)
            .or_else(|| Self::source_for_field_descendant(&field_key, sources))
    }

    fn source_for_field_descendant<'a>(
        field_key: &str,
        sources: &'a SourceMap,
    ) -> Option<&'a SourceLocation> {
        sources
            .iter()
            .filter(|(key, _)| {
                key.strip_prefix(field_key)
                    .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
            })
            .min_by_key(|(key, _)| *key)
            .map(|(_, source)| source)
    }

    fn source_for_nearest_ancestor<'a>(
        &self,
        field_path: &str,
        sources: &'a SourceMap,
    ) -> Option<&'a SourceLocation> {
        let mut candidate = field_path;
        while let Some((parent, _)) = candidate.rsplit_once(['.', '[']) {
            candidate = parent;
            if let Some(source) = sources.get(&self.meta_key(candidate)) {
                return Some(source);
            }
        }
        None
    }

    fn meta_key(&self, field_path: &str) -> String {
        format!("{}/{}", self.instance_path, field_path)
    }
}

/// An object that carries a task body. An exec secret (`{resolver: "exec",
/// command: ..., args: ...}`) is command-shaped too but is not a task: its
/// extra fields are part of the secret's identity, so it must not gain
/// source locations.
fn is_executable_task_object(obj: &Map<String, Value>) -> bool {
    !obj.contains_key("resolver") && (obj.contains_key("command") || obj.contains_key("script"))
}

/// The fields of a project that map names to nodes.
const NODE_MAPS: [&str; 4] = ["tasks", "services", "images", "scripts"];

/// The JSON form of `source` that task deserialization reads back. A source
/// location holds only a string and integers, so serializing it cannot fail
/// in practice; were it to, the task simply carries no source metadata.
fn source_value(source: &SourceLocation) -> Option<Value> {
    serde_json::to_value(source).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn location(line: u32) -> SourceLocation {
        SourceLocation {
            file: "env.cue".to_string(),
            line,
            column: 1,
        }
    }

    fn enriched(mut value: Value) -> Value {
        let definitions = SourceMap::from([
            ("./tasks.show".to_string(), location(3)),
            ("./tasks.command".to_string(), location(4)),
            ("./tasks.build.command".to_string(), location(5)),
            ("./env.B".to_string(), location(1)),
            ("./env".to_string(), location(1)),
        ]);
        let callers = definitions.clone();
        enrich_task_sources(
            &mut value,
            ".",
            TaskSourceMaps {
                definitions: &definitions,
                callers: Some(&callers),
            },
        );
        value
    }

    #[test]
    fn tasks_gain_source_locations() {
        let value = enriched(json!({"tasks": {"show": {"command": "sh"}}}));
        assert!(value["tasks"]["show"].get("_source").is_some());
        assert!(value["tasks"]["show"].get("_callerSource").is_some());
    }

    #[test]
    fn a_node_called_command_does_not_make_its_map_a_task() {
        let value = enriched(json!({
            "services": {
                "command": {"entrypoint": {"command": "sh"}},
                "web": {"entrypoint": {"command": "sh"}},
            },
            "tasks": {
                "command": {"command": "sh"},
                "build": {"type": "group", "command": {"command": "sh"}, "script": {"script": "x"}},
            },
        }));
        for map in ["services", "tasks"] {
            let keys: Vec<&String> = value[map].as_object().expect("a map").keys().collect();
            assert!(
                keys.iter().all(|key| !key.starts_with('_')),
                "{map} gained fields: {keys:?}"
            );
        }
        assert_eq!(value["tasks"]["build"].get("_source"), None);
        // The tasks themselves still gain them.
        assert!(value["tasks"]["command"].get("_source").is_some());
        assert!(value["tasks"]["build"]["command"].get("_source").is_some());
    }

    #[test]
    fn exec_secrets_are_not_tasks() {
        let secret = json!({"resolver": "exec", "command": "echo", "args": ["x"]});
        let value = enriched(json!({
            "env": {
                "A": secret,
                "B": {"value": secret, "policies": [{"allowTasks": ["show"]}]},
                "C": ["prefix-", secret],
            }
        }));
        for pointer in ["/env/A", "/env/B/value", "/env/C/1"] {
            let found = value.pointer(pointer).expect("secret present");
            assert_eq!(found, &secret, "{pointer} gained fields: {found}");
        }
    }
}
