use serde::Serialize;

/// A task dependency, by the name the graph knows the task by.
///
/// In CUE a dependency is the task itself (`dependsOn: [build]`, or
/// `[content.tasks.build]` through an import); loading names it `_name`:
/// `build` in the same project, `#content:build` in another. The embedded
/// value is dropped once it is named.
///
/// What a dependency names, when the evaluation said: `tasks.prepare` and
/// `services.prepare` are two nodes called `prepare`, and only this tells
/// them apart. `None` (a bare string, or a value that came without a stamp)
/// leaves the name to be looked up where it is used.
///
/// Supports deserialization from:
/// - A string: `"taskName"` -> `TaskDependency { name: "taskName" }`
/// - An object with `_name`: `{ "_name": "taskName", ... }` -> `TaskDependency { name: "taskName" }`
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TaskDependency {
    /// The task name: `build`, `test.unit` or, for a task of another
    /// project, `#content:build`.
    #[serde(rename = "_name")]
    pub name: String,
    /// What the name is the name of, when known.
    #[serde(rename = "_kind", skip_serializing_if = "Option::is_none")]
    pub kind: Option<DependencyKind>,
}

/// The kind of node a dependency names.
#[derive(Debug, Clone, Copy, Serialize, serde::Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum DependencyKind {
    /// A task, or a group of tasks.
    Task,
    /// A service.
    Service,
    /// A container image.
    Image,
}

impl DependencyKind {
    /// The kind a `cuenvRef.kind` stamp or a reference path prefix names:
    /// `task` and `group` are tasks.
    #[must_use]
    pub fn from_stamp(kind: &str) -> Option<Self> {
        match kind {
            "task" | "group" => Some(Self::Task),
            "service" => Some(Self::Service),
            "image" => Some(Self::Image),
            _ => None,
        }
    }
}

impl<'de> serde::Deserialize<'de> for TaskDependency {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{self, Visitor};

        struct TaskDependencyVisitor;

        impl<'de> Visitor<'de> for TaskDependencyVisitor {
            type Value = TaskDependency;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a string or an object with _name field")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(TaskDependency::from_name(value))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(TaskDependency::from_name(value))
            }

            fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
            where
                M: de::MapAccess<'de>,
            {
                // Deserialize as a JSON object and extract _name
                let value: serde_json::Value =
                    serde::Deserialize::deserialize(de::value::MapAccessDeserializer::new(map))?;

                let name = value
                    .get("_name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| de::Error::missing_field("_name"))?
                    .to_string();

                // What it names comes from the reference metadata (`_kind`) or
                // from the value's own stamp. The rest of the embedded value
                // has served its purpose once the name is known: its stamp was
                // read when the project was loaded.
                let kind = value
                    .get("_kind")
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        value
                            .get("cuenvRef")
                            .and_then(|stamp| stamp.get("kind"))
                            .and_then(|v| v.as_str())
                    })
                    .and_then(DependencyKind::from_stamp);
                Ok(TaskDependency { name, kind })
            }
        }

        deserializer.deserialize_any(TaskDependencyVisitor)
    }
}

impl TaskDependency {
    /// Create a new TaskDependency from a task name
    #[must_use]
    pub fn from_name(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: None,
        }
    }

    /// A dependency on a node of a known kind.
    #[must_use]
    pub fn of_kind(name: impl Into<String>, kind: DependencyKind) -> Self {
        Self {
            name: name.into(),
            kind: Some(kind),
        }
    }

    /// What the name is the name of, when the evaluation said.
    #[must_use]
    pub const fn kind(&self) -> Option<DependencyKind> {
        self.kind
    }

    /// Whether this dependency can name a node of `kind`: it does unless it
    /// is stamped as something else.
    #[must_use]
    pub fn may_name(&self, kind: DependencyKind) -> bool {
        self.kind.is_none_or(|named| named == kind)
    }

    /// Get the task name
    #[must_use]
    pub fn task_name(&self) -> &str {
        &self.name
    }

    /// Check if this dependency matches a given task name
    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        self.name == name
    }
}
