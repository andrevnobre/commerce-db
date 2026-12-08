//! The sync worker: the glue between the pipeline and the search engine.
//!
//! It reads Debezium's change events from Kafka, works out which products
//! they touch, reads those products' current state from Postgres, and
//! sends their documents to Elasticsearch in one bulk request; then it
//! commits its Kafka offsets. That is the pattern most teams write:
//! events say *what* changed, the database says what it *is* now, so
//! events may be repeated or arrive in any order between products.
//!
//! It adds no waiting of its own: a batch is the first event plus every
//! event already received, up to a maximum. Latency comes from the parts
//! around it, at their own settings.
//!
//! Delivery is at least once: offsets are committed after Elasticsearch
//! accepted the batch, so a worker that stops mid-batch does it again.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use measure::{Histogram, short};

use futures_util::FutureExt;
use rdkafka::Message;
use rdkafka::config::ClientConfig;
use rdkafka::consumer::{CommitMode, Consumer, StreamConsumer};
use serde_json::Value;
use tokio_postgres::{Client, NoTls};

use crate::doc::{self, Field};
use crate::{Error, Result};

/// Where the worker reads and writes.
#[derive(Debug, Clone)]
pub struct Config {
    /// Kafka's bootstrap servers.
    pub kafka: String,
    /// The consumer group: a restarted worker resumes from its commits.
    pub group: String,
    /// The prefix of Debezium's topics (`<prefix>.public.<table>`).
    pub topic_prefix: String,
    /// The Postgres connection string.
    pub postgres: String,
    /// Elasticsearch's URL.
    pub elasticsearch: String,
    /// The index the documents go to.
    pub index: String,
    /// Events in one batch at most.
    pub max_batch: usize,
}

/// The tables whose changes touch a document.
const TABLES: [&str; 4] = ["products", "variants", "product_categories", "categories"];

/// Runs until an error.
pub async fn run(config: &Config) -> Result<()> {
    let (client, connection) = tokio_postgres::connect(&config.postgres, NoTls).await?;
    tokio::spawn(connection);
    let http = reqwest::Client::new();
    let fields = doc::fields(&client).await?;
    ensure_index(&http, config, &fields).await?;
    let mut parents = doc::parents(&client).await?;

    let consumer: StreamConsumer = ClientConfig::new()
        .set("bootstrap.servers", &config.kafka)
        .set("group.id", &config.group)
        .set("enable.auto.commit", "false")
        .set("auto.offset.reset", "earliest")
        .create()?;
    let topics: Vec<String> = TABLES
        .iter()
        .map(|table| format!("{}.public.{table}", config.topic_prefix))
        .collect();
    let topics: Vec<&str> = topics.iter().map(String::as_str).collect();
    consumer.subscribe(&topics)?;
    eprintln!("stack sync: following {}", topics.join(", "));

    let mut stats = Stats::default();
    loop {
        let first = consumer.recv().await?;
        let received = wall_ms();
        let mut touched = Touched::default();
        touched.add(&first)?;
        let mut events = 1;
        while events < config.max_batch {
            match consumer.recv().now_or_never() {
                Some(message) => {
                    touched.add(&message?)?;
                    events += 1;
                }
                None => break,
            }
        }
        if !touched.categories.is_empty() {
            parents = doc::parents(&client).await?;
            let categories: Vec<String> = touched.categories.iter().cloned().collect();
            touched
                .products
                .extend(doc::in_subtrees(&client, &categories).await?);
        }
        let work = Instant::now();
        let ids: Vec<String> = touched.products.iter().cloned().collect();
        let sent = index(&http, config, &client, &fields, &parents, &ids).await?;
        consumer.commit_consumer_state(CommitMode::Async)?;
        stats.add(events, sent, &touched, received, work.elapsed());
    }
}

/// Creates the index from the declared attributes if it does not exist.
async fn ensure_index(http: &reqwest::Client, config: &Config, fields: &[Field]) -> Result<()> {
    let url = format!("{}/{}", config.elasticsearch, config.index);
    let status = http.head(&url).send().await?.status();
    if status.is_success() {
        return Ok(());
    }
    let response = http.put(&url).json(&doc::index_body(fields)).send().await?;
    if !response.status().is_success() {
        let body = response.text().await?;
        return Err(Error::Elasticsearch(format!("creating the index: {body}")));
    }
    Ok(())
}

/// Reads `ids` from Postgres and sends their documents in one bulk
/// request: an index for each that exists, a delete for each that does
/// not. Returns how many were sent.
async fn index(
    http: &reqwest::Client,
    config: &Config,
    client: &Client,
    fields: &[Field],
    parents: &HashMap<String, Option<String>>,
    ids: &[String],
) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let documents = doc::documents(client, fields, parents, ids).await?;
    let mut body = String::new();
    for id in ids {
        let action = match documents.get(id) {
            Some(_) => "index",
            None => "delete",
        };
        let header = serde_json::json!({ action: { "_index": config.index, "_id": id } });
        body.push_str(&header.to_string());
        body.push('\n');
        if let Some(document) = documents.get(id) {
            body.push_str(&document.to_string());
            body.push('\n');
        }
    }
    let response = http
        .post(format!("{}/_bulk", config.elasticsearch))
        .header("content-type", "application/x-ndjson")
        .body(body)
        .send()
        .await?;
    let status = response.status();
    let reply: Value = response.json().await?;
    if !status.is_success() || reply["errors"] == Value::Bool(true) {
        let first = reply["items"]
            .as_array()
            .and_then(|items| {
                items.iter().find_map(|item| {
                    let result = item.as_object()?.values().next()?;
                    let error = result.get("error")?;
                    // A delete of a document that was never indexed is
                    // not a failure.
                    (result["status"] != 404).then(|| error.to_string())
                })
            })
            .or_else(|| (!status.is_success()).then(|| reply.to_string()));
        if let Some(error) = first {
            return Err(Error::Elasticsearch(format!("bulk: {error}")));
        }
    }
    Ok(ids.len())
}

/// What a batch of events touched.
#[derive(Debug, Default)]
struct Touched {
    products: BTreeSet<String>,
    categories: BTreeSet<String>,
    /// The oldest commit in Postgres among the batch's events, in ms
    /// since the epoch (Debezium's `source.ts_ms`).
    committed: Option<i64>,
    /// When Kafka received that event, in ms since the epoch.
    produced: Option<i64>,
}

impl Touched {
    /// Adds the product or category one event touched. Events without a
    /// value (Kafka's tombstones after a delete) touch nothing new.
    fn add(&mut self, message: &impl Message) -> Result<()> {
        let Some(payload) = message.payload() else {
            return Ok(());
        };
        let event: Value = serde_json::from_slice(payload)?;
        // Snapshot rows carry the snapshot's time, not a commit's: only
        // changes say how far behind the pipeline is.
        if event["op"] != "r"
            && let Some(committed) = event["source"]["ts_ms"].as_i64()
            && self.committed.is_none_or(|c| committed < c)
        {
            self.committed = Some(committed);
            self.produced = message.timestamp().to_millis();
        }
        let table = message.topic().rsplit('.').next().unwrap_or_default();
        let row = match &event["after"] {
            Value::Null => &event["before"],
            after => after,
        };
        let key = match table {
            "products" => "id",
            "variants" | "product_categories" => "product_id",
            "categories" => {
                if let Some(id) = row["id"].as_str() {
                    self.categories.insert(id.to_owned());
                }
                return Ok(());
            }
            _ => return Ok(()),
        };
        match row[key].as_str() {
            Some(id) => {
                self.products.insert(id.to_owned());
                Ok(())
            }
            None => Err(Error::Event(format!(
                "an event on {table} without {key}: {event}"
            ))),
        }
    }
}

/// A line on standard error every ten seconds of activity: what went
/// through, and how far behind Postgres each step was, for the oldest
/// change of each batch.
#[derive(Debug)]
struct Stats {
    since: Instant,
    batches: u64,
    events: u64,
    documents: u64,
    /// From the commit to Kafka holding the change.
    to_kafka: Histogram,
    /// From the commit to the worker receiving it.
    to_worker: Histogram,
    /// From the commit to Elasticsearch accepting the document (not yet
    /// searchable: that waits for the next refresh).
    to_index: Histogram,
    /// The worker's own work per batch: reading Postgres, the bulk request.
    work: Histogram,
}

impl Default for Stats {
    fn default() -> Stats {
        Stats {
            since: Instant::now(),
            batches: 0,
            events: 0,
            documents: 0,
            to_kafka: Histogram::default(),
            to_worker: Histogram::default(),
            to_index: Histogram::default(),
            work: Histogram::default(),
        }
    }
}

fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn since(from: i64, to: i64) -> Duration {
    Duration::from_millis(to.saturating_sub(from).max(0) as u64)
}

impl Stats {
    fn add(
        &mut self,
        events: usize,
        documents: usize,
        touched: &Touched,
        received: i64,
        work: Duration,
    ) {
        self.batches += 1;
        self.events += events as u64;
        self.documents += documents as u64;
        self.work.record(work);
        if let Some(committed) = touched.committed {
            if let Some(produced) = touched.produced {
                self.to_kafka.record(since(committed, produced));
            }
            self.to_worker.record(since(committed, received));
            self.to_index.record(since(committed, wall_ms()));
        }
        if self.since.elapsed() >= Duration::from_secs(10) {
            let line = |h: &Histogram| {
                format!(
                    "p50 {} p99 {} max {}",
                    short(h.quantile(0.5)),
                    short(h.quantile(0.99)),
                    short(h.max())
                )
            };
            eprintln!(
                "stack sync: {} batches, {} events, {} documents in {:.1} s; behind the commit: \
                 in kafka {}; at the worker {}; indexed {}; work per batch {}",
                self.batches,
                self.events,
                self.documents,
                self.since.elapsed().as_secs_f64(),
                line(&self.to_kafka),
                line(&self.to_worker),
                line(&self.to_index),
                line(&self.work)
            );
            *self = Stats::default();
        }
    }
}

/// Waits until the index holds `expected` documents, checking every
/// 200 ms, for at most `limit`. Returns how long it took.
pub async fn wait_indexed(
    elasticsearch: &str,
    index: &str,
    expected: u64,
    limit: Duration,
) -> Result<Duration> {
    let http = reqwest::Client::new();
    let start = Instant::now();
    let mut last = 0;
    while start.elapsed() < limit {
        let response = http
            .get(format!("{elasticsearch}/{index}/_count"))
            .send()
            .await?;
        if response.status().is_success() {
            let reply: Value = response.json().await?;
            last = reply["count"].as_u64().unwrap_or(0);
            if last == expected {
                return Ok(start.elapsed());
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err(Error::Elasticsearch(format!(
        "{last} of {expected} documents indexed after {} s",
        limit.as_secs()
    )))
}
