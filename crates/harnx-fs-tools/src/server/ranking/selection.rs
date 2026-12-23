use super::{Candidate, Document, Hit, Selection, MAX_TERMS};
use std::cmp::Ordering;

const FIRST_PAGE: usize = 5;

pub(crate) fn select(docs: Vec<Document>, max_hits: usize) -> Selection {
    let corpus = Corpus::from_documents(&docs);
    let mut ranked: Vec<_> = docs
        .into_iter()
        .filter_map(|doc| {
            let candidate = doc.candidate?;
            Some((corpus.score(&candidate, doc.bytes), candidate.hit))
        })
        .collect();
    let total = ranked.len();
    ranked.sort_unstable_by(by_score);
    reserve_groups(&mut ranked, max_hits);
    let hits = ranked
        .into_iter()
        .take(max_hits)
        .map(|(_, hit)| hit)
        .collect();
    Selection { hits, total }
}

fn by_score(a: &(f64, Hit), b: &(f64, Hit)) -> Ordering {
    b.0.total_cmp(&a.0)
        .then_with(|| a.1.path.cmp(&b.1.path))
        .then_with(|| a.1.line.cmp(&b.1.line))
}

fn reserve_groups(ranked: &mut [(f64, Hit)], max_hits: usize) {
    let mut slots = if max_hits < FIRST_PAGE {
        vec!["code", "docs", "tests"]
    } else {
        vec!["code", "code", "code", "docs", "tests"]
    };
    // Move each winner to the front while keeping the remainder in score
    // order. This also fills missing categories from the best remaining hits.
    let mut reserved = 0;
    for i in 0..ranked.len() {
        if slots.is_empty() || reserved == max_hits {
            break;
        }
        if let Some(index) = slots.iter().position(|&group| group == ranked[i].1.group) {
            slots.swap_remove(index);
            ranked[reserved..=i].rotate_right(1);
            reserved += 1;
        }
    }
    if max_hits >= FIRST_PAGE {
        let end = ranked.len().min(FIRST_PAGE);
        ranked[..end].sort_unstable_by(by_score);
    }
}

struct Corpus {
    average_bytes: f64,
    idf: [f64; MAX_TERMS],
}

impl Corpus {
    fn from_documents(docs: &[Document]) -> Self {
        const IDF_SMOOTHING: f64 = 0.5;
        let mut bytes = 0;
        let mut frequencies = [0usize; MAX_TERMS];
        for doc in docs {
            bytes += doc.bytes;
            if let Some(candidate) = &doc.candidate {
                for (frequency, count) in frequencies.iter_mut().zip(candidate.counts) {
                    *frequency += usize::from(count > 0);
                }
            }
        }
        let n = docs.len().max(1) as f64;
        Self {
            average_bytes: bytes.max(1) as f64 / n,
            idf: frequencies.map(|df| ((n + 1.0) / (df as f64 + IDF_SMOOTHING)).ln()),
        }
    }

    /// BM25 with bytes as the length proxy. Apply coverage only after
    /// saturating repeated occurrences of each literal term.
    fn score(&self, candidate: &Candidate, bytes: usize) -> f64 {
        const K1: f64 = 1.2;
        const B: f64 = 0.75;
        let norm = K1 * (1.0 - B + B * bytes as f64 / self.average_bytes);
        let bm25: f64 = self
            .idf
            .iter()
            .zip(candidate.counts)
            .map(|(weight, count)| {
                let f = f64::from(count);
                weight * (K1 + 1.0) * f / (f + norm)
            })
            .sum();
        candidate.boost * bm25
    }
}
