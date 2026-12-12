use serde_json::json;

use super::{bars, line};
use crate::client::api;

fn hit(score: f64, rerank: Option<f64>) -> api::SearchHit {
    let mut hit: api::SearchHit = serde_json::from_value(json!({
        "domainId": "code", "id": "result", "score": 0.0, "path": "source.rs",
        "kind": "function", "snippet": ""
    }))
    .expect("a valid hit");
    // JSON has no NaN or infinity, so the scores are set after the parse.
    hit.score = score;
    hit.rerank_score = rerank;
    hit
}

fn assert_bars(scores: &[f64], expected: &[&str]) {
    let hits: Vec<_> = scores.iter().map(|&score| hit(score, None)).collect();
    assert_eq!(bars(&hits), expected, "{scores:?}");
}

#[test]
fn search_bars_keep_nonnegative_ratio_thresholds() {
    assert_bars(
        &[1.0, 0.8, 0.6, 0.4, 0.2, 0.0],
        &["▰▰▰▰▰", "▰▰▰▰▱", "▰▰▰▱▱", "▰▰▱▱▱", "▰▱▱▱▱", "▱▱▱▱▱"],
    );
    assert_bars(&[2.0, 1.0], &["▰▰▰▰▰", "▰▰▰▱▱"]);
}

#[test]
fn search_bars_scale_all_negative_scores_across_the_result_range() {
    assert_bars(&[-1.59, -3.865, -6.14], &["▰▰▰▰▰", "▰▰▰▱▱", "▰▱▱▱▱"]);
}

#[test]
fn search_bars_scale_mixed_scores_across_the_result_range() {
    assert_bars(&[2.0, 0.0, -2.0], &["▰▰▰▰▰", "▰▰▰▱▱", "▰▱▱▱▱"]);
}

#[test]
fn search_bars_are_unavailable_for_every_hit_when_any_score_is_nonfinite() {
    for score in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_bars(&[1.0, score, -2.0], &["—", "—", "—"]);
    }
}

#[test]
fn search_bars_are_unavailable_without_a_nonzero_scale() {
    assert_bars(&[0.0, 0.0], &["—", "—"]);
    assert_bars(&[-2.0, -2.0], &["—", "—"]);
    assert_bars(&[-2.0], &["—"]);
    assert_bars(&[-2.0, -2.0 + 5e-13], &["—", "—"]);
    assert_bars(&[-2.0, -2.0 + 2e-12], &["▰▱▱▱▱", "▰▰▰▰▰"]);
}

#[test]
fn search_bars_follow_the_rerank_scores_when_every_hit_has_one() {
    // The fused scores rise while the rerank order falls: the bars follow
    // the rerank order, which is the order of the hits.
    let hits = [hit(0.01, Some(0.9)), hit(0.03, Some(0.45))];

    assert_eq!(bars(&hits), ["▰▰▰▰▰", "▰▰▰▱▱"]);
}

#[test]
fn search_bars_use_the_fused_scores_when_some_hits_are_not_reranked() {
    let hits = [hit(1.0, Some(0.1)), hit(0.5, None)];

    assert_eq!(bars(&hits), ["▰▰▰▰▰", "▰▰▰▱▱"]);
}

#[test]
fn a_reranked_hit_shows_its_rerank_score_and_keeps_its_fused_score() {
    assert_eq!(
        line(&hit(0.0312, Some(0.8766))),
        "Score: 0.877 (rerank; fused 0.031)"
    );
    assert_eq!(line(&hit(0.0312, None)), "Score: 0.031");
}
