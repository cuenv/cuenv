//! `WWW-Authenticate` challenges (Go `ociauth` `challengeFromResponse`).

use std::collections::HashMap;

/// A parsed challenge: lower-case scheme and parameters (keys lower-cased).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Challenge {
    pub(crate) scheme: String,
    pub(crate) params: HashMap<String, String>,
}

/// Picks the challenge to answer: Basic or Bearer only, preferring Basic.
pub fn from_headers<'a>(headers: impl IntoIterator<Item = &'a str>) -> Option<Challenge> {
    let mut chosen: Option<Challenge> = None;
    let parsed = headers.into_iter().flat_map(challenges).filter_map(parse);
    for challenge in parsed {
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

/// A comma outside quotes starts another challenge unless the following token is
/// a parameter name (followed by an equals sign).
fn challenges(mut header: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        header = skip_space(header);
        if header.is_empty() {
            return None;
        }
        let mut quoted = false;
        let mut chars = header.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => quoted = !quoted,
                '\\' if quoted => {
                    chars.next();
                }
                ',' if !quoted => {
                    let rest = skip_space(&header[i + 1..]);
                    let (_, after_token) = token(rest);
                    if !skip_space(after_token).starts_with('=') {
                        let challenge = &header[..i];
                        header = rest;
                        return Some(challenge);
                    }
                }
                _ => {}
            }
        }
        Some(std::mem::take(&mut header))
    })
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
        return (!value.is_empty()).then(|| (value.to_owned(), rest));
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
        let rest = skip_space(rest).strip_prefix('=')?;
        if key.is_empty() {
            return None;
        }
        let (value, rest) = token_or_quoted(skip_space(rest))?;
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

    #[test]
    fn empty_quoted_values_are_distinct_from_missing_or_unterminated_values() {
        let basic = from_headers([r#"Basic realm="""#]).unwrap();
        assert_eq!(basic.params["realm"], "");
        let bearer =
            from_headers([r#"Bearer realm="https://auth.example/token",service="",scope="""#])
                .unwrap();
        assert_eq!(bearer.params["service"], "");
        assert_eq!(bearer.params["scope"], "");
        for invalid in ["Basic realm=", "Basic realm=,foo=x", r#"Basic realm=""#] {
            assert_eq!(from_headers([invalid]), None);
        }
    }

    #[test]
    fn combined_challenges_prefer_basic_and_preserve_quoted_commas() {
        let header = r#"Bearer realm="https://auth.example/token",scope="repository:a:pull,push", Basic realm="a\",b""#;
        let basic = from_headers([header]).unwrap();
        assert_eq!(basic.scheme, "basic");
        assert_eq!(basic.params["realm"], "a\",b");

        let header =
            r#"Negotiate abc==, Bearer realm="a, Basic realm=x", scope = "repository:a:pull,push""#;
        let bearer = from_headers([header]).unwrap();
        assert_eq!(bearer.scheme, "bearer");
        assert_eq!(bearer.params["realm"], "a, Basic realm=x");
        assert_eq!(bearer.params["scope"], "repository:a:pull,push");
    }
}
