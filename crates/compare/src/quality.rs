//! Search quality on judged queries (#124): each query is asked of a
//! system, its first results are scored against people's judgments, and
//! the scores are averaged, overall and by kind of query.
//!
//! The judgments are the Shopping Queries Dataset's (ESCI): for each query,
//! products judged **E**xact, **S**ubstitute, **C**omplement or
//! **I**rrelevant. `crates/compare/esci/prepare.py` draws a sample of
//! queries and writes it as two files: a catalog file of every product
//! judged for them, which loads both systems, and the judgments, one query
//! per line, which this module reads.
//!
//! Two scores per query:
//!
//! - **NDCG@10**: the first ten results, each worth its label's gain
//!   ([`Label::gain`]) divided by `log2(position + 1)`, over the same sum
//!   for the judged products in their best order. Ranking.
//! - **Recall@100**: the share of the query's Exact products among the
//!   first hundred results. Matching.
//!
//! A product nobody judged for a query counts as irrelevant to it. Both
//! systems pay that the same way.
//!
//! Elasticsearch is asked directly, from an index this module builds from
//! the catalog file: the question is the ranking, not the pipeline that
//! feeds it, so Postgres, Debezium and the sync worker stay out of it.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use serde_json::{Value, json};
use server::proto;
use stack::file::Line;

use crate::engine::Clients;
use crate::{Error, Result};

/// Results scored for NDCG.
pub const NDCG_DEPTH: usize = 10;

/// Results asked of each system, and scored for recall: the engine's
/// largest page.
pub const DEPTH: usize = 100;

/// A judgment: how well a product answers a query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    /// What was asked.
    Exact,
    /// Not it, but could do.
    Substitute,
    /// Goes with it.
    Complement,
    /// No.
    Irrelevant,
}

impl Label {
    /// The label of ESCI's letter.
    pub fn parse(letter: &str) -> Option<Label> {
        match letter {
            "E" => Some(Label::Exact),
            "S" => Some(Label::Substitute),
            "C" => Some(Label::Complement),
            "I" => Some(Label::Irrelevant),
            _ => None,
        }
    }

    /// Its gain, as the dataset's authors score it.
    pub fn gain(self) -> f64 {
        match self {
            Label::Exact => 1.0,
            Label::Substitute => 0.1,
            Label::Complement => 0.01,
            Label::Irrelevant => 0.0,
        }
    }
}

/// A query and its judgments.
#[derive(Debug, Clone)]
pub struct Judged {
    /// The dataset's id of the query.
    pub id: u64,
    /// What the shopper typed.
    pub query: String,
    /// In the dataset's reduced version, kept because it was hard.
    pub hard: bool,
    /// Each judged product's label, by product id.
    pub labels: HashMap<String, Label>,
}

impl Judged {
    /// The judgments file: one JSON object per line, `{"id": 1, "query":
    /// "...", "hard": true, "labels": {"B0...": "E", ...}}`.
    pub fn read(text: &str) -> Result<Vec<Judged>> {
        text.lines()
            .filter(|line| !line.trim().is_empty())
            .enumerate()
            .map(|(n, line)| {
                let bad = |what: &str| Error::Other(format!("judgments line {}: {what}", n + 1));
                let value: Value = serde_json::from_str(line).map_err(|e| bad(&e.to_string()))?;
                let labels = value["labels"]
                    .as_object()
                    .ok_or_else(|| bad("no labels"))?
                    .iter()
                    .map(|(id, letter)| {
                        letter
                            .as_str()
                            .and_then(Label::parse)
                            .map(|label| (id.clone(), label))
                            .ok_or_else(|| bad(&format!("label of {id}")))
                    })
                    .collect::<Result<_>>()?;
                Ok(Judged {
                    id: value["id"].as_u64().ok_or_else(|| bad("no id"))?,
                    query: value["query"]
                        .as_str()
                        .ok_or_else(|| bad("no query"))?
                        .to_owned(),
                    hard: value["hard"].as_bool().unwrap_or(false),
                    labels,
                })
            })
            .collect()
    }

    /// Words in the query, as a shopper counts them.
    pub fn words(&self) -> usize {
        self.query.split_whitespace().count()
    }

    /// NDCG of the first `depth` of `results`; `None` when no judged
    /// product has any gain, so no order could score.
    pub fn ndcg(&self, results: &[String], depth: usize) -> Option<f64> {
        let discount = |position: usize| (position as f64 + 2.0).log2();
        let mut best: Vec<f64> = self.labels.values().map(|l| l.gain()).collect();
        best.sort_by(|a, b| b.total_cmp(a));
        let ideal: f64 = best
            .iter()
            .take(depth)
            .enumerate()
            .map(|(i, gain)| gain / discount(i))
            .sum();
        if ideal == 0.0 {
            return None;
        }
        let dcg: f64 = results
            .iter()
            .take(depth)
            .enumerate()
            .map(|(i, id)| self.labels.get(id).map_or(0.0, |l| l.gain()) / discount(i))
            .sum();
        Some(dcg / ideal)
    }

    /// The share of the Exact products among the first `depth` of
    /// `results`; `None` when the query has none.
    pub fn recall(&self, results: &[String], depth: usize) -> Option<f64> {
        let exact = self.labels.values().filter(|l| **l == Label::Exact).count();
        if exact == 0 {
            return None;
        }
        let found = results
            .iter()
            .take(depth)
            .filter(|id| self.labels.get(*id) == Some(&Label::Exact))
            .count();
        Some(found as f64 / exact as f64)
    }
}

/// How Elasticsearch is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    /// Every word must match, in any field, as the shop asks it
    /// (`cross_fields`, `and`): the same matching as the engine.
    And,
    /// Any word may match, and BM25 ranks the products that match more of
    /// them higher: `multi_match` as it comes.
    Or,
}

/// A system to ask.
pub enum Target {
    /// This engine, through its storefront.
    Engine {
        /// Its clients.
        clients: Box<Clients>,
        /// The tenant holding the catalog.
        tenant: String,
    },
    /// Elasticsearch, on an index built by [`es_load`].
    Elasticsearch {
        /// Its URL, such as `http://127.0.0.1:9200`.
        url: String,
        /// The index.
        index: String,
        /// How it is asked.
        operator: Operator,
        /// An HTTP client.
        http: reqwest::Client,
    },
}

/// The fields Elasticsearch searches: the engine's searchable text.
const FIELDS: [&str; 4] = ["title", "description", "brand", "color"];

impl Target {
    /// The ids of the first [`DEPTH`] products for `query`, best first.
    /// A query the system refuses finds nothing, and says why.
    pub async fn search(&mut self, query: &str) -> Result<(Vec<String>, Option<String>)> {
        match self {
            Target::Engine { clients, tenant } => {
                let request = proto::SearchProductsRequest {
                    tenant: tenant.clone(),
                    // Every word finished, as a shopper who pressed enter.
                    text: format!("{query} "),
                    category: None,
                    filters: Vec::new(),
                    facets: Vec::new(),
                    only_purchasable: false,
                    sort: None,
                    page: 0,
                    size: DEPTH as u32,
                    at_least: Vec::new(),
                };
                match clients.storefront.search_products(request).await {
                    Ok(response) => Ok((
                        response
                            .into_inner()
                            .page
                            .map(|page| page.products.into_iter().map(|c| c.id).collect())
                            .unwrap_or_default(),
                        None,
                    )),
                    Err(status) if status.code() == tonic::Code::InvalidArgument => {
                        Ok((Vec::new(), Some(status.message().to_owned())))
                    }
                    Err(status) => Err(status.into()),
                }
            }
            Target::Elasticsearch {
                url,
                index,
                operator,
                http,
            } => {
                let matching = match operator {
                    Operator::And => json!({ "multi_match": {
                        "query": query, "type": "cross_fields", "operator": "and",
                        "fields": FIELDS
                    } }),
                    Operator::Or => json!({ "multi_match": {
                        "query": query, "fields": FIELDS
                    } }),
                };
                let body = json!({
                    "size": DEPTH, "_source": false, "query": matching,
                    // Ties broken the same way every run.
                    "sort": ["_score", { "id": "desc" }]
                });
                let found: Value =
                    es(http.post(format!("{url}/{index}/_search")).json(&body)).await?;
                let hits = found["hits"]["hits"]
                    .as_array()
                    .ok_or_else(|| Error::Other(format!("elasticsearch: {found}")))?;
                Ok((
                    hits.iter()
                        .filter_map(|hit| hit["_id"].as_str().map(String::from))
                        .collect(),
                    None,
                ))
            }
        }
    }
}

/// Sends `request` and reads its JSON, or fails with Elasticsearch's own
/// words.
async fn es(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = request
        .send()
        .await
        .map_err(|e| Error::Other(format!("elasticsearch: {e}")))?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|e| Error::Other(format!("elasticsearch: {e}")))?;
    if status.is_success() {
        Ok(body)
    } else {
        Err(Error::Other(format!("elasticsearch {status}: {body}")))
    }
}

/// Builds `index` afresh from the products of `lines`, with `analyzer` on
/// every text field (`standard`, Elasticsearch's default, or `english`),
/// and waits until every product is searchable. Returns the products
/// indexed.
pub async fn es_load(url: &str, index: &str, analyzer: &str, lines: &[Line]) -> Result<u64> {
    let http = reqwest::Client::new();
    // Gone already is fine.
    let _ = http.delete(format!("{url}/{index}")).send().await;
    let text = json!({ "type": "text", "analyzer": analyzer });
    es(http.put(format!("{url}/{index}")).json(&json!({
        "settings": { "index": { "number_of_shards": 1, "number_of_replicas": 0 } },
        "mappings": { "dynamic": "strict", "properties": {
            "id": { "type": "keyword" },
            "title": text, "description": text, "brand": text, "color": text
        } }
    })))
    .await?;
    let mut indexed = 0;
    let products: Vec<_> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Product(p) => Some(p),
            _ => None,
        })
        .collect();
    for chunk in products.chunks(1_000) {
        let mut body = String::new();
        for product in chunk {
            let attribute = |name: &str| {
                product
                    .attributes
                    .get(name)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            body.push_str(&json!({ "index": { "_id": product.id } }).to_string());
            body.push('\n');
            body.push_str(
                &json!({
                    "id": product.id,
                    "title": product.title,
                    "description": product.description,
                    "brand": attribute("brand"),
                    "color": attribute("color"),
                })
                .to_string(),
            );
            body.push('\n');
        }
        let done = es(http
            .post(format!("{url}/{index}/_bulk"))
            .header("content-type", "application/x-ndjson")
            .body(body))
        .await?;
        if done["errors"].as_bool() != Some(false) {
            return Err(Error::Other(format!("elasticsearch bulk: {done}")));
        }
        indexed += chunk.len() as u64;
    }
    es(http.post(format!("{url}/{index}/_refresh"))).await?;
    Ok(indexed)
}

/// One query's outcome.
#[derive(Debug, Clone)]
pub struct Scored {
    /// The query's id.
    pub id: u64,
    /// Its words.
    pub words: usize,
    /// Whether it is in the reduced, hard version.
    pub hard: bool,
    /// Results returned, up to [`DEPTH`].
    pub found: usize,
    /// NDCG@10, if any judged product has a gain.
    pub ndcg: Option<f64>,
    /// Recall@100, if the query has Exact products.
    pub recall: Option<f64>,
    /// Why the system refused it, if it did.
    pub refused: Option<String>,
}

/// Asks every query of `target` and scores it.
pub async fn run(target: &mut Target, judged: &[Judged]) -> Result<Vec<Scored>> {
    let mut scored = Vec::with_capacity(judged.len());
    for query in judged {
        let (results, refused) = target.search(&query.query).await?;
        scored.push(Scored {
            id: query.id,
            words: query.words(),
            hard: query.hard,
            found: results.len(),
            ndcg: query.ndcg(&results, NDCG_DEPTH),
            recall: query.recall(&results, DEPTH),
            refused,
        });
    }
    Ok(scored)
}

/// Averages over a group of queries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    /// Queries in the group.
    pub queries: usize,
    /// Mean NDCG@10, over the queries that have one.
    pub ndcg: f64,
    /// Mean recall@100, over the queries that have one.
    pub recall: f64,
    /// Queries that found nothing.
    pub empty: usize,
}

impl Summary {
    fn of<'a>(scored: impl Iterator<Item = &'a Scored>) -> Summary {
        let (mut ndcg, mut ndcgs, mut recall, mut recalls) = (0.0, 0, 0.0, 0);
        let mut summary = Summary::default();
        for s in scored {
            summary.queries += 1;
            if s.found == 0 {
                summary.empty += 1;
            }
            if let Some(n) = s.ndcg {
                ndcg += n;
                ndcgs += 1;
            }
            if let Some(r) = s.recall {
                recall += r;
                recalls += 1;
            }
        }
        summary.ndcg = if ndcgs == 0 {
            0.0
        } else {
            ndcg / f64::from(ndcgs)
        };
        summary.recall = if recalls == 0 {
            0.0
        } else {
            recall / f64::from(recalls)
        };
        summary
    }
}

/// The group of a query by its words: 1, 2, 3, 4, then 5 or more.
fn length_group(words: usize) -> &'static str {
    match words {
        0 | 1 => "1 word",
        2 => "2 words",
        3 => "3 words",
        4 => "4 words",
        _ => "5+ words",
    }
}

/// A run's scores: overall, by length, by hardness, and per query.
#[derive(Debug, Clone)]
pub struct Report {
    /// What was asked, such as `engine` or `elasticsearch or english`.
    pub target: String,
    /// Every query.
    pub overall: Summary,
    /// By words in the query.
    pub by_length: BTreeMap<&'static str, Summary>,
    /// The reduced version's hard queries, then the rest.
    pub by_hardness: BTreeMap<&'static str, Summary>,
    /// Queries the system refused.
    pub refused: usize,
    /// Each query's scores.
    pub scored: Vec<Scored>,
}

impl Report {
    /// Summarizes `scored`.
    pub fn of(target: String, scored: Vec<Scored>) -> Report {
        let mut by_length = BTreeMap::new();
        for group in ["1 word", "2 words", "3 words", "4 words", "5+ words"] {
            by_length.insert(
                group,
                Summary::of(scored.iter().filter(|s| length_group(s.words) == group)),
            );
        }
        let mut by_hardness = BTreeMap::new();
        by_hardness.insert("hard", Summary::of(scored.iter().filter(|s| s.hard)));
        by_hardness.insert("other", Summary::of(scored.iter().filter(|s| !s.hard)));
        Report {
            target,
            overall: Summary::of(scored.iter()),
            by_length,
            by_hardness,
            refused: scored.iter().filter(|s| s.refused.is_some()).count(),
            scored,
        }
    }

    /// The report as JSON, each query's scores included.
    pub fn to_json(&self) -> Value {
        let summary = |s: &Summary| {
            json!({ "queries": s.queries, "ndcg_at_10": s.ndcg,
                    "recall_at_100": s.recall, "empty": s.empty })
        };
        let groups = |g: &BTreeMap<&str, Summary>| -> Value {
            g.iter()
                .map(|(k, s)| ((*k).to_owned(), summary(s)))
                .collect()
        };
        json!({
            "target": self.target,
            "overall": summary(&self.overall),
            "by_length": groups(&self.by_length),
            "by_hardness": groups(&self.by_hardness),
            "refused": self.refused,
            "queries": self.scored.iter().map(|s| json!({
                "id": s.id, "words": s.words, "hard": s.hard, "found": s.found,
                "ndcg_at_10": s.ndcg, "recall_at_100": s.recall, "refused": s.refused,
            })).collect::<Vec<_>>(),
        })
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}", self.target)?;
        writeln!(
            f,
            "  {:<10} {:>7} {:>8} {:>10} {:>7}",
            "", "queries", "NDCG@10", "recall@100", "empty"
        )?;
        let row = |f: &mut fmt::Formatter<'_>, name: &str, s: &Summary| {
            writeln!(
                f,
                "  {:<10} {:>7} {:>8.3} {:>10.3} {:>7}",
                name, s.queries, s.ndcg, s.recall, s.empty
            )
        };
        row(f, "all", &self.overall)?;
        for (name, s) in self.by_length.iter().chain(&self.by_hardness) {
            row(f, name, s)?;
        }
        write!(f, "  refused: {}", self.refused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judged(labels: &[(&str, Label)]) -> Judged {
        Judged {
            id: 1,
            query: "running shoes women".into(),
            hard: false,
            labels: labels
                .iter()
                .map(|(id, l)| ((*id).to_owned(), *l))
                .collect(),
        }
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    const E: Label = Label::Exact;
    const S: Label = Label::Substitute;
    const I: Label = Label::Irrelevant;

    #[test]
    fn ndcg_matches_the_worked_examples() {
        let q = judged(&[("e", E), ("s", S), ("i", I)]);
        // E, I, S: 1 + 0.1 / 2 over 1 + 0.1 / log2(3).
        let good = q.ndcg(&ids(&["e", "i", "s"]), 10).unwrap();
        assert!((good - 1.05 / (1.0 + 0.1 / 3f64.log2())).abs() < 1e-12);
        // I, I, E: 1 / 2 over the same.
        let bad = q.ndcg(&ids(&["i", "x", "e"]), 10).unwrap();
        assert!((bad - 0.5 / (1.0 + 0.1 / 3f64.log2())).abs() < 1e-12);
        assert_eq!(q.ndcg(&ids(&["e", "s", "i"]), 10), Some(1.0));
        assert_eq!(q.ndcg(&[], 10), Some(0.0));
    }

    #[test]
    fn ndcg_counts_only_the_first_results_and_unjudged_as_nothing() {
        let q = judged(&[("e", E)]);
        let mut results = ids(&["a", "b", "c", "d", "f", "g", "h", "j", "k", "l"]);
        results.push("e".into());
        assert_eq!(q.ndcg(&results, 10), Some(0.0));
        assert_eq!(q.ndcg(&results, 11).map(|n| n > 0.0), Some(true));
    }

    #[test]
    fn a_query_without_gains_or_exacts_has_no_score() {
        let q = judged(&[("i", I)]);
        assert_eq!(q.ndcg(&ids(&["i"]), 10), None);
        assert_eq!(q.recall(&ids(&["i"]), 100), None);
    }

    #[test]
    fn recall_is_the_share_of_exacts_found() {
        let q = judged(&[("e1", E), ("e2", E), ("s", S)]);
        assert_eq!(q.recall(&ids(&["s", "e2", "x"]), 100), Some(0.5));
        assert_eq!(q.recall(&ids(&["s", "e2"]), 1), Some(0.0));
    }

    #[test]
    fn judgments_are_read_from_lines() {
        let text = r#"{"id": 7, "query": "red mug", "hard": true, "labels": {"a": "E", "b": "I"}}
{"id": 8, "query": "x", "labels": {}}
"#;
        let judged = Judged::read(text).unwrap();
        assert_eq!(judged.len(), 2);
        assert_eq!(judged[0].labels["a"], E);
        assert!(judged[0].hard && !judged[1].hard);
        assert!(Judged::read(r#"{"id": 1, "query": "x", "labels": {"a": "Q"}}"#).is_err());
    }

    #[test]
    fn a_report_groups_by_length_and_hardness() {
        let s = |id, words, hard, found, ndcg, recall| Scored {
            id,
            words,
            hard,
            found,
            ndcg,
            recall,
            refused: None,
        };
        let report = Report::of(
            "t".into(),
            vec![
                s(1, 1, false, 5, Some(1.0), Some(1.0)),
                s(2, 1, true, 0, Some(0.0), Some(0.0)),
                s(3, 7, true, 3, None, Some(0.5)),
            ],
        );
        assert_eq!(report.overall.queries, 3);
        assert_eq!(report.overall.empty, 1);
        assert!((report.overall.ndcg - 0.5).abs() < 1e-12);
        assert!((report.overall.recall - 0.5).abs() < 1e-12);
        assert_eq!(report.by_length["1 word"].queries, 2);
        assert_eq!(report.by_length["5+ words"].queries, 1);
        assert_eq!(report.by_hardness["hard"].queries, 2);
    }
}
