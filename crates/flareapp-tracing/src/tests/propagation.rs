//! Trace propagation: remote parents from a `traceparent`, and outgoing
//! `traceparent` headers.

use super::*;

/// Continues a remote trace in a `request` span with a `call` child. Returns the
/// spans Flare got, and the `traceparent` that `call` sends.
fn continued_trace() -> (Vec<Value>, Option<String>) {
    let traceparent = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01";
    let mut outgoing = None;

    let recorder = run_sampled(0.0001, layer(), || {
        let root = tracing::info_span!("request");
        assert!(root.set_parent_from_traceparent(traceparent));
        let _root = root.entered();
        let _call = tracing::info_span!("call").entered();
        outgoing = current_traceparent();
    });

    (recorder.spans(), outgoing)
}

#[test]
fn continues_the_trace_of_an_incoming_request() {
    let (spans, _) = continued_trace();
    let root = span_named(&spans, "request");

    assert_eq!(root["traceId"], "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
}

#[test]
fn the_incoming_span_becomes_the_parent_of_the_root() {
    let (spans, _) = continued_trace();

    assert_eq!(
        span_named(&spans, "request")["parentSpanId"],
        "051a2b3c4d5e6f70"
    );
}

#[test]
fn a_root_with_an_incoming_parent_is_flagged_as_remote() {
    let (spans, _) = continued_trace();

    // Sampled, with a parent that is known to be remote.
    assert_eq!(span_named(&spans, "request")["flags"], 0x301);
}

#[test]
fn children_of_a_continued_trace_have_a_local_parent() {
    let (spans, _) = continued_trace();

    assert_eq!(span_named(&spans, "call")["flags"], 0x101);
}

#[test]
fn outgoing_traceparents_point_to_the_current_span() {
    let (spans, outgoing) = continued_trace();
    let call = span_named(&spans, "call");

    assert_eq!(
        outgoing,
        Some(format!(
            "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-{}-01",
            call["spanId"].as_str().unwrap()
        ))
    );
}

#[test]
fn a_remote_parent_is_ignored_once_the_root_has_children() {
    let mut accepted = true;

    run_sampled(1.0, layer(), || {
        let root = tracing::info_span!("request");
        let _call = tracing::info_span!(parent: &root, "call");
        accepted = root
            .set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    });

    assert!(!accepted);
}

/// Like a job that reads its message from the database, and then continues the
/// trace of the service that sent the message. The tiny sample rate keeps the
/// root span from being sampled on its own.
#[test]
fn an_unsampled_root_takes_a_remote_parent_after_a_sqlx_query() {
    let mut accepted = false;

    run_sampled(f64::MIN_POSITIVE, layer(), || {
        let root = tracing::info_span!("job").entered();
        tracing::debug!(target: "sqlx::query", summary = "SELECT 1", db.statement = "");
        accepted = root
            .set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    });

    assert!(accepted);
}

#[test]
fn a_child_span_cannot_take_a_remote_parent() {
    let mut accepted = true;

    run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("request").entered();
        accepted = tracing::info_span!("call")
            .set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    });

    assert!(!accepted);
}

#[test]
fn an_unsampled_caller_turns_the_trace_off() {
    let traceparent = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-00";

    let recorder = run_sampled(1.0, layer(), || {
        let root = tracing::info_span!("request");
        root.set_parent_from_traceparent(traceparent);
        let _root = root.entered();
    });

    assert_eq!(recorder.spans(), Vec::<Value>::new());
}

#[test]
fn outgoing_traceparents_inside_a_skipped_span_point_to_its_parent() {
    let mut outgoing = None;
    let recorder = run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        let _cache = tracing::debug_span!("cache").entered();
        outgoing = current_traceparent();
    });

    let spans = recorder.spans();
    let root = span_named(&spans, "checkout");
    let expected = format!(
        "00-{}-{}-01",
        root["traceId"].as_str().unwrap(),
        root["spanId"].as_str().unwrap()
    );
    assert_eq!(outgoing, Some(expected));
}

#[test]
fn a_skipped_span_cannot_take_a_remote_parent() {
    let mut accepted = true;

    run_sampled(1.0, layer(), || {
        let _root = tracing::info_span!("checkout").entered();
        accepted = tracing::debug_span!("cache")
            .set_parent_from_traceparent("00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01");
    });

    assert!(!accepted);
}
