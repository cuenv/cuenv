//! `WWW-Authenticate` challenges (Go `ociauth` `challengeFromResponse`).

use std::collections::HashMap;

/// A parsed challenge: lower-case scheme and parameters (keys lower-cased).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Challenge {
    pub(crate) scheme: String,
    pub(crate) params: HashMap<String, String>,
}

/// Picks the challenge to answer: Basic or Bearer only, preferring Basic.
pub(crate) fn from_headers<'a>(headers: impl IntoIterator<Item = &'a str>) -> Option<Challenge> {
    let mut chosen: Option<Challenge> = None;
    for challenge in headers.into_iter().filter_map(parse) {
        if challenge.scheme != "basic" && challenge.scheme != "bearer" {
            continue;
        }
        if chosen
            .as_ref()
            .is_none_or(|c| challenge.scheme == "basic" && c.scheme == "bearer")
        {
            chosen = Some(challenge);
        }
    }
    chosen
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii() && !b.is_ascii_control() && !b" \t\"(),/:;<=>?@[]\\{}".contains(&b)
}

fn skip_space(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', '\r', '\n'])
}

fn token(s: &str) -> (&str, &str) {
    let end = s.bytes().position(|b| !is_token_byte(b)).unwrap_or(s.len());
    s.split_at(end)
}

fn token_or_quoted(s: &str) -> Option<(String, &str)> {
    let Some(quoted) = s.strip_prefix('"') else {
        let (value, rest) = token(s);
        return Some((value.to_owned(), rest));
    };
    let mut value = String::new();
    let mut chars = quoted.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((value, &quoted[i + 1..])),
            '\\' => value.push(chars.next()?.1),
            c => value.push(c),
        }
    }
    None
}

fn parse(header: &str) -> Option<Challenge> {
    let (scheme, mut s) = token(header);
    if scheme.is_empty() {
        return None;
    }
    let mut params = HashMap::new();
    s = skip_space(s);
    while !s.is_empty() {
        let (key, rest) = token(skip_space(s));
        let rest = rest.strip_prefix('=')?;
        if key.is_empty() {
            return None;
        }
        let (value, rest) = token_or_quoted(rest)?;
        if value.is_empty() {
            return None;
        }
        params.insert(key.to_ascii_lowercase(), value);
        s = skip_space(rest);
        match s.strip_prefix(',') {
            Some(rest) => s = rest,
            None => break,
        }
    }
    s.is_empty().then(|| Challenge {
        scheme: scheme.to_ascii_lowercase(),
        params,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenges_parse_and_prefer_basic() {
        let bearer = r#"Bearer realm="https://auth.example/token",service="reg",scope="repository:a\"b:pull""#;
        let challenge = from_headers([bearer]).unwrap();
        assert_eq!(challenge.scheme, "bearer");
        assert_eq!(challenge.params["realm"], "https://auth.example/token");
        assert_eq!(challenge.params["scope"], "repository:a\"b:pull");

        let chosen = from_headers([bearer, "Basic realm=x", "Negotiate abc"]).unwrap();
        assert_eq!(chosen.scheme, "basic");
        assert_eq!(from_headers(["Negotiate"]), None);
        assert_eq!(from_headers(["Bearer realm"]), None);
    }
}
