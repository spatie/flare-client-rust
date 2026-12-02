//! Hides the secrets of a request URL that only the route of the request can
//! name.
//!
//! A password reset link has the reset token in the path and the email address in
//! the query, like `/reset-password/4Fq...?email=taylor%40laravel.com`. The
//! token can change the password of the user for 60 minutes. The path alone does
//! not show which segment is the token. The route does: `/reset-password/{token}`
//! names it. Laravel records the route during the routing, after the global
//! middleware of this crate ran. So this module redacts the URL when the route
//! becomes known.
//!
//! Only route parameters named `token` count as secrets. The email verification
//! link `/verify-email/{id}/{hash}` has a user ID and a hash of the email
//! address in the path. Laravel signs the link with a query parameter, and the
//! redaction of signed URLs covers that parameter.
//!
//! The span of the request also has events. Laravel names the event of a log line
//! after the message, and the summary line of the request quotes the raw path. So
//! this module also redacts the path in the names of the events.

use flareapp_otlp::{AnyValue, Span};

/// The text that replaces a secret.
const REDACTED: &str = "REDACTED";

/// The name of the route parameter that holds a secret, like the password reset
/// token.
const SECRET_PARAMETER: &str = "token";

/// The name of the query parameter that holds the email address of a user. A
/// route with a secret parameter also hides this value.
const EMAIL_KEY: &str = "email";

/// Returns the text between the braces of the route parameter in `segment`, like
/// `token:slug?` for `t-{token:slug?}`. Returns `None` for a segment without a
/// parameter.
///
/// The rules follow the route patterns of Laravel. A segment has static text, and
/// then at most one parameter, which ends the segment. In the static text, `{{`
/// and `}}` are escaped braces.
fn placeholder(segment: &str) -> Option<&str> {
    let mut characters = segment.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        match character {
            '{' | '}' if characters.next_if(|&(_, next)| next == character).is_some() => {}
            '{' => return segment.get(index + 1..)?.strip_suffix('}'),
            _ => {}
        }
    }

    None
}

/// Returns the name of the route parameter in `segment`, and whether the
/// parameter is a wildcard. Returns `None` for a segment without a parameter.
///
/// The forms are `{x}`, `{x?}`, `{*x}`, `{x:slug}` and `{x:slug?}`, also after
/// static text, like `t-{x}`. Laravel reads a parameter in this order: the `?` at
/// the end, then the `*` at the start, then the field after the `:`.
fn parameter(segment: &str) -> Option<(&str, bool)> {
    let placeholder = placeholder(segment)?;
    let name = placeholder.strip_suffix('?').unwrap_or(placeholder);
    let (name, wildcard) = match name.strip_prefix('*') {
        Some(name) => (name, true),
        None => (name, false),
    };
    let name = name.split_once(':').map_or(name, |(name, _)| name);

    Some((name, wildcard))
}

/// Returns `true` when `route` has a parameter that holds a secret.
pub(crate) fn has_secret(route: &str) -> bool {
    route
        .split('/')
        .filter_map(parameter)
        .any(|(name, _)| name == SECRET_PARAMETER)
}

/// Returns `path` with the segments of the secret route parameters replaced by
/// `REDACTED`. The function matches the segments of `route` and `path` by
/// position. A wildcard parameter covers the rest of the path. A segment with
/// static text before the parameter, like `t-{token}`, becomes `REDACTED` as a
/// whole.
///
/// Returns `path` unchanged when `route` has no secret parameter.
pub(crate) fn redact_path(route: &str, path: &str) -> String {
    if path.is_empty() || !has_secret(route) {
        return path.to_owned();
    }

    let mut route_segments = route.trim_start_matches('/').split('/');
    let mut in_wildcard = false;
    let segments: Vec<&str> = path
        .trim_start_matches('/')
        .split('/')
        .map(|segment| {
            if in_wildcard {
                return REDACTED;
            }
            match route_segments.next().and_then(parameter) {
                Some((SECRET_PARAMETER, wildcard)) => {
                    in_wildcard = wildcard;
                    REDACTED
                }
                _ => segment,
            }
        })
        .collect();

    format!("/{}", segments.join("/"))
}

/// Returns `query`, a query string without the `?`, with the value of the
/// `email` parameter replaced by `REDACTED`. Returns `query` unchanged when
/// `route` has no secret parameter.
pub(crate) fn redact_query(route: &str, query: &str) -> String {
    if !has_secret(route) {
        return query.to_owned();
    }

    query
        .split('&')
        .map(|parameter| match parameter.split_once('=') {
            Some((EMAIL_KEY, _)) => format!("{EMAIL_KEY}={REDACTED}"),
            _ => parameter.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Returns `url`, a full URL or a path with a query, with the path and the query
/// redacted as [`redact_path`] and [`redact_query`] describe. The user info of the
/// URL and the fragment stay as they are.
pub(crate) fn redact_url(route: &str, url: &str) -> String {
    if !has_secret(route) {
        return url.to_owned();
    }

    let (without_fragment, fragment) = match url.split_once('#') {
        Some((start, fragment)) => (start, Some(fragment)),
        None => (url, None),
    };
    let (target, query) = match without_fragment.split_once('?') {
        Some((target, query)) => (target, Some(query)),
        None => (without_fragment, None),
    };
    let after_scheme = target.find("://").map_or(0, |index| index + 3);
    let path_start = target
        .get(after_scheme..)
        .and_then(|rest| rest.find('/'))
        .map_or(target.len(), |index| after_scheme + index);
    let (origin, path) = target.split_at_checked(path_start).unwrap_or((target, ""));

    let mut redacted = format!("{origin}{}", redact_path(route, path));
    if let Some(query) = query {
        redacted.push('?');
        redacted.push_str(&redact_query(route, query));
    }
    if let Some(fragment) = fragment {
        redacted.push('#');
        redacted.push_str(fragment);
    }

    redacted
}

/// Returns the text of the string attribute `key` of `span`.
fn string_attribute<'a>(span: &'a Span, key: &str) -> Option<&'a str> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .and_then(|attribute| attribute.value.as_str())
}

/// Redacts `url.path`, `path`, `url.full` and `url.query` on the span of a request that
/// ended. The function also redacts the path in the names of the events of the
/// span. The function reads the route from `http.route`, and does nothing when the
/// span has no route or the route has no secret parameter.
pub(crate) fn redact_request_span(span: &mut Span) {
    let Some(route) = string_attribute(span, "http.route")
        .filter(|route| has_secret(route))
        .map(str::to_owned)
    else {
        return;
    };
    let raw_path = string_attribute(span, "url.path")
        .or_else(|| string_attribute(span, "path"))
        .map(str::to_owned);
    if let Some(raw_path) = raw_path {
        redact_event_names(span, &raw_path, &redact_path(&route, &raw_path));
    }

    for attribute in &mut span.attributes {
        if let AnyValue::String(value) = &mut attribute.value {
            match attribute.key.as_ref() {
                "url.path" | "path" => *value = redact_path(&route, value),
                "url.full" => *value = redact_url(&route, value),
                "url.query" => *value = redact_query(&route, value),
                _ => {}
            }
        }
    }
}

/// Replaces `raw_path` with `redacted_path` in the names of the events of `span`.
/// Does nothing when the two paths are the same.
fn redact_event_names(span: &mut Span, raw_path: &str, redacted_path: &str) {
    if raw_path == redacted_path {
        return;
    }

    for event in &mut span.events {
        if event.name.contains(raw_path) {
            event.name = event.name.replace(raw_path, redacted_path).into();
        }
    }
}

#[cfg(test)]
mod tests {
    use flareapp_otlp::{Event, KeyValue, SpanId, SpanKind, TraceId};

    use super::*;

    #[test]
    fn a_token_parameter_is_a_secret_in_every_form() {
        for route in [
            "/reset-password/{token}",
            "/reset-password/{token?}",
            "/reset-password/{*token}",
            "/reset-password/{token:slug}",
            "/reset-password/{token:slug?}",
            "/reset-password/t-{token}",
            "/reset-password/{{a}}-{token}",
        ] {
            assert!(has_secret(route), "{route}");
        }
    }

    #[test]
    fn other_parameters_are_not_secrets() {
        for route in [
            "/users/{id}",
            "/verify-email/{id}/{hash}",
            "/blog/{*slug}",
            "/tokens/{name}",
            "/token",
            "/a/{token_id}",
            "/a/t-{token_id}",
            "/docs/{{token}}",
        ] {
            assert!(!has_secret(route), "{route}");
        }
    }

    #[test]
    fn the_token_segment_is_redacted() {
        assert_eq!(
            redact_path("/reset-password/{token}", "/reset-password/4Fq9"),
            "/reset-password/REDACTED"
        );
    }

    #[test]
    fn the_segments_are_matched_by_position() {
        assert_eq!(
            redact_path("/{locale}/reset/{token}/confirm", "/nl/reset/4Fq9/confirm"),
            "/nl/reset/REDACTED/confirm"
        );
    }

    #[test]
    fn an_optional_token_is_redacted_when_present() {
        let route = "/reset-password/{token?}";

        assert_eq!(
            redact_path(route, "/reset-password/4Fq9"),
            "/reset-password/REDACTED"
        );
        assert_eq!(redact_path(route, "/reset-password"), "/reset-password");
    }

    #[test]
    fn a_wildcard_token_covers_the_rest_of_the_path() {
        assert_eq!(
            redact_path("/reset/{*token}", "/reset/a/b/c"),
            "/reset/REDACTED/REDACTED/REDACTED"
        );
    }

    #[test]
    fn a_token_with_a_model_field_is_redacted() {
        assert_eq!(
            redact_path("/reset/{token:slug}", "/reset/4Fq9"),
            "/reset/REDACTED"
        );
    }

    #[test]
    fn a_token_after_static_text_redacts_the_whole_segment() {
        assert_eq!(
            redact_path("/reset/t-{token}/confirm", "/reset/t-4Fq9/confirm"),
            "/reset/REDACTED/confirm"
        );
    }

    #[test]
    fn a_trailing_slash_stays() {
        assert_eq!(
            redact_path("/reset/{token}", "/reset/4Fq9/"),
            "/reset/REDACTED/"
        );
    }

    #[test]
    fn a_path_shorter_than_the_route_stays() {
        assert_eq!(redact_path("/reset/{token}", "/reset"), "/reset");
    }

    #[test]
    fn a_route_without_a_secret_leaves_the_path_alone() {
        assert_eq!(redact_path("/users/{id}", "/users/7"), "/users/7");
    }

    #[test]
    fn the_email_value_is_redacted() {
        assert_eq!(
            redact_query(
                "/reset/{token}",
                "email=taylor%40laravel.com&page=2&emails=x&email"
            ),
            "email=REDACTED&page=2&emails=x&email"
        );
    }

    #[test]
    fn a_route_without_a_secret_keeps_the_email() {
        assert_eq!(redact_query("/users", "email=a%40b.c"), "email=a%40b.c");
    }

    #[test]
    fn a_full_url_is_redacted() {
        assert_eq!(
            redact_url(
                "/reset-password/{token}",
                "https://acme.test:8000/reset-password/4Fq9?email=t%40l.com&a=1#top"
            ),
            "https://acme.test:8000/reset-password/REDACTED?email=REDACTED&a=1#top"
        );
    }

    #[test]
    fn a_path_with_a_query_is_redacted() {
        assert_eq!(
            redact_url("/reset-password/{token}", "/reset-password/4Fq9?email=a"),
            "/reset-password/REDACTED?email=REDACTED"
        );
    }

    #[test]
    fn a_url_without_a_path_stays() {
        assert_eq!(
            redact_url("/{token}", "http://acme.test?email=a"),
            "http://acme.test?email=REDACTED"
        );
    }

    fn request_span(route: &str) -> Span {
        Span {
            attributes: vec![
                KeyValue::new("http.route", route.to_owned()),
                KeyValue::new("url.path", "/reset/4Fq9".to_owned()),
                KeyValue::new("path", "/reset/4Fq9".to_owned()),
                KeyValue::new("url.full", "http://a.test/reset/4Fq9?email=x".to_owned()),
                KeyValue::new("url.query", "email=x".to_owned()),
            ],
            events: vec![
                Event::new(1, "GET /reset/4Fq9 500 3ms", Vec::new()),
                Event::new(2, "the reset page broke", Vec::new()),
            ],
            ..Span::new(TraceId::random(), SpanId::random(), "GET", SpanKind::Server)
        }
    }

    fn event_names(span: &Span) -> Vec<&str> {
        span.events
            .iter()
            .map(|event| event.name.as_ref())
            .collect()
    }

    fn texts(span: &Span) -> Vec<&str> {
        span.attributes
            .iter()
            .filter_map(|attribute| attribute.value.as_str())
            .collect()
    }

    #[test]
    fn the_span_of_a_token_route_is_redacted() {
        let mut span = request_span("/reset/{token}");

        redact_request_span(&mut span);

        assert_eq!(
            texts(&span),
            [
                "/reset/{token}",
                "/reset/REDACTED",
                "/reset/REDACTED",
                "http://a.test/reset/REDACTED?email=REDACTED",
                "email=REDACTED"
            ]
        );
    }

    #[test]
    fn the_path_in_the_event_names_of_a_token_route_is_redacted() {
        let mut span = request_span("/reset/{token}");

        redact_request_span(&mut span);

        assert_eq!(
            event_names(&span),
            ["GET /reset/REDACTED 500 3ms", "the reset page broke"]
        );
    }

    #[test]
    fn the_span_of_another_route_stays() {
        let mut span = request_span("/reset/{id}");
        let before = span.clone();

        redact_request_span(&mut span);

        assert_eq!(span, before);
    }
}
