//! The relevance score of a search hit: its bar in the rank table and its
//! `Score:` line.
//!
//! semctx sends two scores. `score` is the fused score of the hybrid search.
//! `rerankScore` is the score of the reranker, present only for a hit that the
//! reranker ordered. A reranked hit is in the order of its rerank score, so
//! the rerank score is the score that explains its rank.

use crate::client::api;

/// The bars of a query-relative strength, from the weakest to the strongest.
const BARS: [&str; 6] = ["▱▱▱▱▱", "▰▱▱▱▱", "▰▰▱▱▱", "▰▰▰▱▱", "▰▰▰▰▱", "▰▰▰▰▰"];

/// The bar of a hit without a usable scale.
const NO_BAR: &str = "—";

#[derive(Clone, Copy)]
enum ScoreScale {
    Ratio(f64),
    Range { min: f64, max: f64 },
}

/// The bar of each hit, in hit order. Both scales match the native inspector
/// and are query-relative, not a confidence. Nonnegative scores use ratios;
/// signed scores use the range of the result set.
///
/// The bars use the rerank scores when the reranker ordered every hit. The two
/// scores have different scales, so a result with both kinds uses the fused
/// scores for every hit.
pub(super) fn bars(hits: &[api::SearchHit]) -> Vec<&'static str> {
    let reranked: Option<Vec<f64>> = hits.iter().map(|hit| hit.rerank_score).collect();
    let scores = reranked.unwrap_or_else(|| hits.iter().map(|hit| hit.score).collect());
    let scale = scale(&scores);
    scores.iter().map(|score| bar(*score, scale)).collect()
}

/// The `Score:` line of one hit, without a line end. A reranked hit shows its
/// rerank score first and keeps its fused score after it.
pub(super) fn line(hit: &api::SearchHit) -> String {
    match hit.rerank_score {
        Some(rerank) => format!("Score: {rerank:.3} (rerank; fused {:.3})", hit.score),
        None => format!("Score: {:.3}", hit.score),
    }
}

fn scale(scores: &[f64]) -> Option<ScoreScale> {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for score in scores {
        if !score.is_finite() {
            return None;
        }
        min = min.min(*score);
        max = max.max(*score);
    }
    if min >= 0.0 {
        (max > 0.0).then_some(ScoreScale::Ratio(max))
    } else {
        (max - min > 1e-12).then_some(ScoreScale::Range { min, max })
    }
}

fn bar(score: f64, scale: Option<ScoreScale>) -> &'static str {
    scale.map_or(NO_BAR, |scale| {
        let strength = match scale {
            ScoreScale::Ratio(max) => score / max,
            ScoreScale::Range { min, max } => 0.1 + 0.9 * (score - min) / (max - min),
        };
        BARS[[0.0, 0.2, 0.4, 0.6, 0.8].partition_point(|threshold| strength > *threshold)]
    })
}

#[cfg(test)]
mod tests;
