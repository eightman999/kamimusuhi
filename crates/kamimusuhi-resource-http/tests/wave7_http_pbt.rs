//! Wave 7 properties for the bounded HTTP boundary fixes.
//!
//! The historical defect let provider-controlled error text cross into
//! diagnostics, and left URL/header/path input able to inject CRLF or control
//! characters. These properties pin the closed error vocabulary, the
//! pre-connect request validation, and the response header/body limits.

use std::time::Duration;

use kamimusuhi_resource_http::TrustAnchors;
use kamimusuhi_resource_http::http::{
    Endpoint, Header, HttpError, MAX_HEADER_BYTES, MAX_RESPONSE_BYTES, post_json,
};
use kamimusuhi_resource_http::openai_response::error_code;
use kamimusuhi_testkit::http_fixture::{FixtureResponse, FixtureServer};
use proptest::prelude::*;

/// Every string `error_code` may return. Anything else is an unbounded echo.
const CLOSED_VOCABULARY: [&str; 10] = [
    "context_length_exceeded",
    "invalid_api_key",
    "model_not_found",
    "rate_limit_exceeded",
    "insufficient_quota",
    "server_error",
    "invalid_request_error",
    "authentication_error",
    "overloaded",
    "provider_error",
];

fn marker() -> impl Strategy<Value = String> {
    "[A-Za-z]{6,12}".prop_map(|tag| format!("PRIVATE-{tag}"))
}

fn text_or_number() -> impl Strategy<Value = serde_json::Value> {
    prop_oneof![
        "[a-z0-9_]{0,24}".prop_map(serde_json::Value::String),
        any::<i64>().prop_map(serde_json::Value::from),
        any::<bool>().prop_map(serde_json::Value::Bool),
        Just(serde_json::Value::Null),
    ]
}

fn error_payload() -> impl Strategy<Value = serde_json::Value> {
    prop_oneof![
        Just(serde_json::json!({})),
        Just(serde_json::json!("secret")),
        Just(serde_json::json!(false)),
        Just(serde_json::json!(42)),
        marker().prop_map(|value| serde_json::json!({ "code": value })),
        marker().prop_map(|value| serde_json::json!({ "type": value })),
        (marker(), marker())
            .prop_map(|(code, kind)| { serde_json::json!({ "code": code, "type": kind }) }),
        (marker(), marker(), text_or_number()).prop_map(|(code, message, extra)| {
            serde_json::json!({ "code": code, "message": message, "extra": extra })
        }),
        prop::collection::vec(text_or_number(), 0..4).prop_map(serde_json::Value::Array),
        prop::collection::btree_map("[a-z_]{1,8}", text_or_number(), 0..4)
            .prop_map(|map| serde_json::Value::Object(map.into_iter().collect())),
    ]
}

fn arbitrary_code() -> impl Strategy<Value = String> {
    prop_oneof![marker(), "[A-Za-z0-9_.-]{1,40}", Just(String::new()),]
}

fn control_char() -> impl Strategy<Value = char> {
    prop_oneof![
        Just('\r'),
        Just('\n'),
        Just('\t'),
        Just('\0'),
        Just('\u{1b}'),
        Just('\u{7f}'),
        (1u8..0x20).prop_map(char::from),
    ]
}

/// HTTP header values deliberately allow horizontal tab as optional
/// whitespace, so the header property excludes it.
fn header_control_char() -> impl Strategy<Value = char> {
    prop_oneof![
        Just('\r'),
        Just('\n'),
        Just('\0'),
        Just('\u{1b}'),
        Just('\u{7f}'),
        (1u8..0x20).prop_map(char::from),
    ]
    .prop_filter("tab is legal header whitespace", |c| *c != '\t')
}

fn valid_endpoint() -> Endpoint {
    Endpoint::parse("http://127.0.0.1:1", "/chat").unwrap()
}

fn parse_response_for(
    endpoint: &Endpoint,
) -> Result<kamimusuhi_resource_http::http::HttpResponse, HttpError> {
    post_json(
        endpoint,
        "{}",
        &[],
        Duration::from_millis(2_000),
        &TrustAnchors::default(),
    )
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(48)
    })]

    /// Any non-null `error` object is a failure, and the code that crosses
    /// into diagnostics is always one of the closed vocabulary. A provider's
    /// own text is never echoed back.
    #[test]
    fn any_error_envelope_maps_into_the_closed_vocabulary(
        payload in error_payload(),
    ) {
        let response = serde_json::json!({ "error": payload });
        let code = error_code(&response).expect("a non-null error must be a failure");
        prop_assert!(
            CLOSED_VOCABULARY.contains(&code),
            "unbounded error code: {code:?}"
        );
        prop_assert!(!code.contains("PRIVATE"));
        prop_assert!(!code.contains("secret"));
    }

    /// An arbitrary `code` or `type` string is mapped to `provider_error`
    /// unless it is one of the declared spellings.
    #[test]
    fn unknown_provider_codes_are_collapsed(code in arbitrary_code()) {
        let known = CLOSED_VOCABULARY[..CLOSED_VOCABULARY.len() - 1].contains(&code.as_str());
        let by_code = error_code(&serde_json::json!({"error": {"code": code}})).unwrap();
        let by_type = error_code(&serde_json::json!({"error": {"type": code}})).unwrap();
        if known {
            prop_assert_eq!(by_code, code.as_str());
            prop_assert_eq!(by_type, code.as_str());
        } else {
            prop_assert_eq!(by_code, "provider_error");
            prop_assert_eq!(by_type, "provider_error");
        }
    }

    /// A missing `error` or an explicit `null` is not a failure; the mapping
    /// does not invent one.
    #[test]
    fn null_or_absent_error_is_not_a_failure(
        choices in prop::option::of(prop::collection::vec(text_or_number(), 0..3)),
    ) {
        prop_assert_eq!(error_code(&serde_json::json!({"error": null})), None);
        prop_assert_eq!(error_code(&serde_json::json!({"choices": choices})), None);
    }

    /// CRLF and control characters in a base URL or path are rejected as
    /// unsupported syntax, and the rejection never reflects the input.
    #[test]
    fn url_and_path_controls_are_rejected_without_echo(
        marker in marker(),
        control in control_char(),
    ) {
        let base = format!("http://example.test/v1/{marker}{control}");
        let error = Endpoint::parse(&base, "/chat").unwrap_err();
        prop_assert!(!error.contains(&marker), "{error}");

        let suffix = format!("/chat/{marker}{control}");
        let error = Endpoint::parse("http://example.test/v1", &suffix).unwrap_err();
        prop_assert!(!error.contains(&marker), "{error}");
    }

    /// A request header carrying a control character or CRLF is refused
    /// before any socket is opened, and the value is not in the error.
    #[test]
    fn request_headers_with_controls_are_refused_before_connecting(
        marker in marker(),
        control in header_control_char(),
    ) {
        for header in [
            Header {
                name: "X-Test".to_owned(),
                value: format!("{marker}{control}{marker}"),
            },
            Header {
                name: format!("X-{marker}{control}"),
                value: "value".to_owned(),
            },
        ] {
            let error = post_json(
                &valid_endpoint(),
                "{}",
                &[header],
                Duration::from_millis(100),
                &TrustAnchors::default(),
            )
            .unwrap_err();
            prop_assert!(matches!(error, HttpError::InvalidRequest(_)), "{error:?}");
            let rendered = format!("{:?}", error);
            prop_assert!(!rendered.contains(&marker));
        }
    }

    /// Public `Endpoint` fields are re-validated at dispatch: a path with a
    /// control character cannot bypass parsing.
    #[test]
    fn public_endpoint_fields_cannot_bypass_path_validation(
        marker in marker(),
        control in control_char(),
    ) {
        let endpoint = Endpoint {
            host: "127.0.0.1".to_owned(),
            port: 1,
            path: format!("/x{control}{marker}"),
            tls: false,
        };
        let error = post_json(
            &endpoint,
            "{}",
            &[],
            Duration::from_millis(100),
            &TrustAnchors::default(),
        )
        .unwrap_err();
        prop_assert!(matches!(error, HttpError::InvalidRequest(_)), "{error:?}");
        let rendered = format!("{:?}", error);
        prop_assert!(!rendered.contains(&marker));
    }

    /// A response header block over `MAX_HEADER_BYTES` is rejected rather
    /// than buffered without limit.
    #[test]
    fn oversized_response_headers_are_rejected(
        size in (MAX_HEADER_BYTES + 1)..=(MAX_HEADER_BYTES + 4_096),
    ) {
        let response = format!(
            "HTTP/1.1 200 OK\r\nX-Oversized: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "a".repeat(size)
        );
        let server = FixtureServer::always(FixtureResponse::RawHttp { response })
            .expect("oversized-header fixture");
        let endpoint = Endpoint::parse(&server.base_url(), "/chat").unwrap();
        let error = parse_response_for(&endpoint).unwrap_err();
        prop_assert!(matches!(error, HttpError::Malformed(_)), "{error:?}");
    }

    /// A declared body length above the wire limit is rejected; the client
    /// never reads toward an unbounded payload.
    #[test]
    fn oversized_declared_response_length_is_rejected(
        declared in (MAX_RESPONSE_BYTES as u64 + 1)..=(MAX_RESPONSE_BYTES as u64 + 4_096),
    ) {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n"
        );
        let server = FixtureServer::always(FixtureResponse::RawHttp { response })
            .expect("oversized-length fixture");
        let endpoint = Endpoint::parse(&server.base_url(), "/chat").unwrap();
        let error = parse_response_for(&endpoint).unwrap_err();
        prop_assert!(matches!(error, HttpError::Malformed(_)), "{error:?}");
    }
}

/// A body actually larger than the wire limit is cut off with a malformed
/// response, not accepted or allocated without bound.
#[test]
fn oversized_response_body_is_rejected() {
    let body = "x".repeat(MAX_RESPONSE_BYTES + 1);
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let server = FixtureServer::always(FixtureResponse::RawHttp { response })
        .expect("oversized-body fixture");
    let endpoint = Endpoint::parse(&server.base_url(), "/chat").unwrap();
    let error = parse_response_for(&endpoint).unwrap_err();
    assert!(matches!(error, HttpError::Malformed(_)), "{error:?}");
}
