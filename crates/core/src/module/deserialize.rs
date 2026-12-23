use serde::de::DeserializeOwned;

const ENV_VALUE_HINT: &str = "Hint: `vars` values must be a string, int, bool, secret object (`{resolver: ...}`), interpolated array (`[\"prefix\", {resolver: ...}]`), or a scoped value (`schema.#Scoped & {default: ..., NAME: ...}`).";

pub(super) fn detailed_deserialize_error<T: DeserializeOwned>(
    value: &serde_json::Value,
    fallback: &serde_json::Error,
) -> String {
    let json = value.to_string();
    let mut deserializer = serde_json::Deserializer::from_str(&json);
    match serde_path_to_error::deserialize::<_, T>(&mut deserializer) {
        Ok(_) => fallback.to_string(),
        Err(error) => {
            let path = error.path().to_string();
            let inner_message = error.into_inner().to_string();
            let display_path = if should_include_env_value_hint(&inner_message)
                && let Some(env_path) = find_invalid_env_value_path(value)
            {
                Some(env_path)
            } else if path.is_empty() {
                None
            } else {
                Some(path)
            };

            let mut message = match display_path {
                Some(path) => format!("{inner_message} (at `{path}`)"),
                None => inner_message,
            };

            if should_include_env_value_hint(&message) {
                message.push_str(". ");
                message.push_str(ENV_VALUE_HINT);
            }

            message
        }
    }
}

fn should_include_env_value_hint(message: &str) -> bool {
    message.contains("untagged enum EnvValue")
        || message.contains("untagged enum EnvValueSimple")
        || message.contains("environment variable")
}

fn find_invalid_env_value_path(value: &serde_json::Value) -> Option<String> {
    let vars = value.get("vars")?.as_object()?;

    vars.iter()
        .find(|(_, raw_value)| {
            serde_json::from_value::<crate::environment::EnvValue>((*raw_value).clone()).is_err()
        })
        .map(|(key, _)| format!("vars.{key}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Project;
    use serde_json::json;

    fn error_for(vars: &serde_json::Value) -> String {
        let value = json!({"name": "api", "vars": vars});
        let fallback = serde_json::from_str::<Project>("{").unwrap_err();
        detailed_deserialize_error::<Project>(&value, &fallback)
    }

    fn assert_names_variable(message: &str, path: &str) {
        assert!(message.contains(&format!("(at `{path}`)")), "{message}");
        assert!(message.contains(ENV_VALUE_HINT), "{message}");
    }

    #[test]
    fn invalid_interpolated_value_keeps_its_variable_path_and_hint() {
        let message = error_for(&json!({"A": ["a", {"command": "echo"}]}));
        assert_names_variable(&message, "vars.A");
    }

    #[test]
    fn project_passthrough_is_explained_not_reported_as_a_secret() {
        let message = error_for(&json!({"A": {"cuenvPassthrough": true, "name": "USER"}}));
        assert_names_variable(&message, "vars.A");
        assert!(message.contains("task's `env`"), "{message}");
        assert!(!message.contains("missing field"), "{message}");
    }

    #[test]
    fn the_removed_policy_form_names_its_replacement() {
        let message = error_for(&json!({"A": {"value": "x", "policies": []}}));
        assert_names_variable(&message, "vars.A");
        assert!(message.contains("removed in 1.0"), "{message}");
    }
}
