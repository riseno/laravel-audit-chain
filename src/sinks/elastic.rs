//! The Elastic sink: events and anchors in one data stream, over the framework's HTTP client.

use std::collections::HashMap;

use laravel::config::Env;
use laravel::http::Method;
use laravel::http::client::{self, PendingRequest, Response};
use laravel::str::Uuid;
use serde_json::{Value, json};

use crate::sinks::{Delivery, Sink};
use crate::{Anchor, AuditEvent, Error};

/// Ships to an Elastic data stream: each event created with its UUID as `_id`, so an event
/// shipped again, as after a crash, is a `409` that counts as stored. Every chain shares the
/// stream, apart by `organization_id`.
///
/// ```no_run
/// use laravel_audit_chain::AuditChainServiceProvider;
/// use laravel_audit_chain::sinks::ElasticSink;
///
/// let provider = AuditChainServiceProvider::new().sink(ElasticSink::from_env());
/// let provider = AuditChainServiceProvider::new().sink(
///     ElasticSink::new("https://audit.es.example.com").api_key("aWQ6a2V5").stream("acme-audit"),
/// );
/// ```
///
/// A document is the event's JSON, as [`AuditEvent`] serializes it, with `@timestamp` (its
/// `created_at`) and `doc_type: "event"`; an anchor's is the [`Anchor`]'s, with `doc_type:
/// "anchor"`. Run `audit:sink-setup` once first: it puts the stream's index template and its
/// lifecycle policy.
#[derive(Clone)]
pub struct ElasticSink {
    /// Whether the application's `AUDIT_ELASTIC_*` give what isn't set in code, for `from_env`.
    from_env: bool,
    hosts: Vec<String>,
    api_key: Option<String>,
    stream: Option<String>,
    retention_days: Option<u32>,
}

/// The `AUDIT_ELASTIC_*` settings, read from the application's environment as it's configured,
/// where a test's `with_env` reaches them too.
pub(crate) struct ElasticEnv(ElasticSink);

impl ElasticEnv {
    pub(crate) fn read(env: &Env) -> Self {
        Self(ElasticSink {
            from_env: false,
            hosts: env
                .get::<String>("AUDIT_ELASTIC_HOSTS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(str::to_owned)
                .collect(),
            api_key: env.get("AUDIT_ELASTIC_API_KEY"),
            stream: env.get("AUDIT_ELASTIC_STREAM"),
            retention_days: env.get("AUDIT_ELASTIC_RETENTION_DAYS"),
        })
    }
}

/// Its API key stays out of logs.
impl std::fmt::Debug for ElasticSink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ElasticSink")
            .field("from_env", &self.from_env)
            .field("hosts", &self.hosts)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("stream", &self.stream)
            .field("retention_days", &self.retention_days)
            .finish()
    }
}

impl ElasticSink {
    /// A sink to the cluster at `host`, such as `https://audit.es.example.com:9243`, into the
    /// `audit-chain` stream, with no API key.
    ///
    /// ```
    /// let sink = laravel_audit_chain::sinks::ElasticSink::new("http://localhost:9200");
    /// ```
    #[must_use]
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            hosts: vec![host.into()],
            ..Self::unset()
        }
    }

    /// A sink as the application's environment says, `.env` and a test's `with_env` included:
    /// `AUDIT_ELASTIC_HOSTS`, one or more URLs separated by commas, tried in turn when one can't
    /// be reached; `AUDIT_ELASTIC_API_KEY`, the API key's encoded form; `AUDIT_ELASTIC_STREAM`,
    /// `audit-chain` by default; and `AUDIT_ELASTIC_RETENTION_DAYS`, as
    /// [`retention_days`](Self::retention_days) takes it, none by default. They're read as
    /// [`AuditChainServiceProvider`](crate::AuditChainServiceProvider) configures the application,
    /// and what the setters set goes over them. Without a host, every call fails, so a missing
    /// setting can't pass for a sink that holds the chain.
    ///
    /// ```
    /// let sink = laravel_audit_chain::sinks::ElasticSink::from_env();
    /// ```
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            from_env: true,
            ..Self::unset()
        }
    }

    const fn unset() -> Self {
        Self {
            from_env: false,
            hosts: Vec::new(),
            api_key: None,
            stream: None,
            retention_days: None,
        }
    }

    /// Another host of the cluster, tried when the ones before it can't be reached.
    #[must_use]
    pub fn host(mut self, host: impl Into<String>) -> Self {
        self.hosts.push(host.into());
        self
    }

    /// The API key, in the encoded form Elastic gives it, sent as `Authorization: ApiKey ..`.
    #[must_use]
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// The data stream, which its index template and lifecycle policy are named after too.
    #[must_use]
    pub fn stream(mut self, stream: impl Into<String>) -> Self {
        self.stream = Some(stream.into());
        self
    }

    /// How many days the stream's lifecycle policy keeps events, counted from when their backing
    /// index rolled over; `0`, the default, keeps them for good, as the database does.
    /// `audit:sink-setup` puts it. Once it deletes an index, the sink no longer holds the copy a
    /// rewrite of those events would differ from, and reconcile finds it holding fewer events than
    /// were shipped, every day after.
    ///
    /// ```
    /// let sink = laravel_audit_chain::sinks::ElasticSink::new("http://localhost:9200").retention_days(730);
    /// ```
    #[must_use]
    pub fn retention_days(mut self, days: u32) -> Self {
        self.retention_days = Some(days);
        self
    }

    /// It as it's set: in code, over the application's `AUDIT_ELASTIC_*` for `from_env`.
    fn resolved(&self) -> Self {
        if !self.from_env {
            return self.clone();
        }
        let env = laravel::config()
            .get::<ElasticEnv>()
            .map_or_else(Self::unset, |env| env.0.clone());
        Self {
            from_env: false,
            hosts: env.hosts.into_iter().chain(self.hosts.clone()).collect(),
            api_key: self.api_key.clone().or(env.api_key),
            stream: self.stream.clone().or(env.stream),
            retention_days: self.retention_days.or(env.retention_days),
        }
    }

    /// The data stream's name.
    fn data_stream(&self) -> &str {
        self.stream.as_deref().unwrap_or("audit-chain")
    }

    /// Sends a request to `path` on the first host that answers.
    async fn send(
        &self,
        method: Method,
        path: &str,
        body: impl Fn(PendingRequest) -> PendingRequest,
    ) -> laravel::Result<Response> {
        let mut unreachable = None;
        for host in &self.hosts {
            let url = format!("{}{path}", host.trim_end_matches('/'));
            let mut request = client::request(method.clone(), url).accept_json();
            if let Some(key) = &self.api_key {
                request = request.header("authorization", format!("ApiKey {key}"));
            }
            match body(request).await {
                Ok(response) => return Ok(response),
                Err(error @ client::Error::Connection(_)) => unreachable = Some(error),
                Err(error) => return Err(self.failed(error)),
            }
        }
        Err(match unreachable {
            Some(error) => self.failed(error),
            None => self.failed("no host is set: set AUDIT_ELASTIC_HOSTS"),
        })
    }

    /// The response, or the sink's error when its status isn't `2xx`.
    fn successful(&self, response: Response) -> laravel::Result<Response> {
        response
            .ensure_successful()
            .map_err(|error| self.failed(error))
    }

    fn failed(&self, reason: impl std::fmt::Display) -> laravel::Error {
        Error::Sink {
            sink: self.name().to_owned(),
            reason: reason.to_string(),
        }
        .into()
    }

    /// A query for the stream's events of chain `organization_id`, or for its events `ids` alone.
    fn events_of(organization_id: i64, ids: &[Uuid]) -> Value {
        let mut filter = vec![
            json!({ "term": { "organization_id": organization_id } }),
            json!({ "term": { "doc_type": "event" } }),
        ];
        if !ids.is_empty() {
            filter.push(json!({ "ids": { "values": ids } }));
        }
        json!({ "bool": { "filter": filter } })
    }

    /// The hashes the stream holds for chain `organization_id`'s events `ids`, by ID: two for an
    /// event held twice, as across a rollover.
    async fn held(
        &self,
        organization_id: i64,
        ids: &[Uuid],
    ) -> laravel::Result<HashMap<String, Vec<Option<String>>>> {
        let mut held: HashMap<String, Vec<Option<String>>> = HashMap::new();
        if ids.is_empty() {
            return Ok(held);
        }
        let query = json!({
            // Elastic's most for a search, as each of a batch's 500 IDs may be held twice...
            "size": 10_000,
            "_source": ["hash"],
            "query": Self::events_of(organization_id, ids),
        });
        let path = format!("/{}/_search", self.data_stream());
        let response = self
            .send(Method::POST, &path, |request| request.json(&query))
            .await?;
        let body: Value = self.successful(response)?.json()?;
        for hit in body["hits"]["hits"].as_array().into_iter().flatten() {
            held.entry(hit["_id"].as_str().unwrap_or_default().to_owned())
                .or_default()
                .push(hit["_source"]["hash"].as_str().map(str::to_owned));
        }
        Ok(held)
    }
}

#[async_trait::async_trait]
impl Sink for ElasticSink {
    fn name(&self) -> &str {
        "elastic"
    }

    async fn ship(&self, events: &[AuditEvent]) -> laravel::Result<Vec<Delivery>> {
        let sink = self.resolved();
        let mut bulk = Vec::new();
        for event in events {
            let mut document = serde_json::to_value(event)?;
            document["@timestamp"] = json!(event.created_at);
            document["doc_type"] = json!("event");
            serde_json::to_writer(&mut bulk, &json!({ "create": { "_id": event.id } }))?;
            bulk.push(b'\n');
            serde_json::to_writer(&mut bulk, &document)?;
            bulk.push(b'\n');
        }
        // Visible to `_count` once it returns, so a reconcile right after agrees...
        let path = format!("/{}/_bulk?refresh=wait_for", sink.data_stream());
        let response = sink
            .send(Method::POST, &path, |request| {
                request.body(bulk.clone(), "application/x-ndjson")
            })
            .await?;
        let body: Value = sink.successful(response)?.json()?;
        let items = body["items"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        // ..and a 409 is an event it holds already, stored if it holds the same hash...
        let replayed: Vec<Uuid> = items
            .iter()
            .zip(events)
            .filter(|(item, _)| item["create"]["status"] == 409)
            .map(|(_, event)| event.id)
            .collect();
        let organization_id = events.first().map_or(0, |event| event.organization_id);
        let held = sink.held(organization_id, &replayed).await?;
        let same = |event: Option<&AuditEvent>| {
            event.is_some_and(|event| {
                held.get(&event.id.to_string())
                    .is_some_and(|hashes| hashes.iter().all(|hash| *hash == event.hash))
            })
        };
        Ok(items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let item = &item["create"];
                match item["status"].as_u64() {
                    Some(201) => Delivery::Stored,
                    Some(409) if same(events.get(i)) => Delivery::Stored,
                    Some(409) => {
                        Delivery::Refused("409: it holds another version of the event".to_owned())
                    }
                    // ..and a reason is kept short of the field's value Elastic quotes after it,
                    // which can be the event's details, so they stay out of output and logs.
                    status => Delivery::Refused(format!(
                        "{} {}: {}",
                        status.unwrap_or_default(),
                        item["error"]["type"].as_str().unwrap_or("unknown"),
                        item["error"]["reason"]
                            .as_str()
                            .unwrap_or_default()
                            .split(". Preview of field's value")
                            .next()
                            .unwrap_or_default()
                    )),
                }
            })
            .collect())
    }

    async fn count(&self, organization_id: i64) -> laravel::Result<u64> {
        let sink = self.resolved();
        let query = json!({ "query": Self::events_of(organization_id, &[]) });
        let path = format!("/{}/_count", sink.data_stream());
        let response = sink
            .send(Method::POST, &path, |request| request.json(&query))
            .await?;
        // A stream that doesn't exist yet holds nothing...
        if response.status() == 404 {
            return Ok(0);
        }
        let body: Value = sink.successful(response)?.json()?;
        body["count"]
            .as_u64()
            .ok_or_else(|| sink.failed(format!("`_count` answered {body}")))
    }

    async fn hash_of(&self, organization_id: i64, event: Uuid) -> laravel::Result<Option<String>> {
        let sink = self.resolved();
        // A search, as a data stream has no `GET _doc`, across every backing index...
        let query = json!({
            "size": 1,
            "_source": ["hash"],
            "query": Self::events_of(organization_id, &[event]),
        });
        let path = format!("/{}/_search", sink.data_stream());
        let response = sink
            .send(Method::POST, &path, |request| request.json(&query))
            .await?;
        if response.status() == 404 {
            return Ok(None);
        }
        let body: Value = sink.successful(response)?.json()?;
        Ok(body["hits"]["hits"][0]["_source"]["hash"]
            .as_str()
            .map(str::to_owned))
    }

    async fn anchor(&self, anchor: &Anchor) -> laravel::Result<()> {
        let sink = self.resolved();
        let mut document = serde_json::to_value(anchor)?;
        document["@timestamp"] = json!(anchor.anchored_at);
        document["doc_type"] = json!("anchor");
        let path = format!(
            "/{}/_create/anchor-{}-{}?refresh=wait_for",
            sink.data_stream(),
            anchor.organization_id,
            anchor.seq
        );
        let response = sink
            .send(Method::PUT, &path, |request| request.json(&document))
            .await?;
        // A 409 is the anchor of a re-run...
        if response.status() == 409 {
            return Ok(());
        }
        sink.successful(response)?;
        Ok(())
    }

    async fn setup(&self) -> laravel::Result<()> {
        let sink = self.resolved();
        let stream = sink.data_stream();
        // Roll the backing index over monthly, and delete it after the retention, if any...
        let mut policy = json!({
            "policy": {
                "phases": {
                    "hot": { "actions": { "rollover": { "max_age": "30d", "max_primary_shard_size": "25gb" } } },
                },
            },
        });
        if let Some(days) = sink.retention_days.filter(|days| *days > 0) {
            policy["policy"]["phases"]["delete"] = json!({
                "min_age": format!("{days}d"),
                "actions": { "delete": {} },
            });
        }
        let keyword = json!({ "type": "keyword" });
        let date = json!({ "type": "date" });
        let template = json!({
            "index_patterns": [stream],
            "data_stream": {},
            "priority": 500,
            "template": {
                "settings": { "index.lifecycle.name": stream },
                "mappings": {
                    // A field the package adds later is kept, not mapped...
                    "dynamic": false,
                    "properties": {
                        "@timestamp": date,
                        "doc_type": keyword,
                        "organization_id": keyword,
                        "id": keyword,
                        "seq": { "type": "long" },
                        "action": keyword,
                        "actor_type": keyword,
                        "actor_id": keyword,
                        "actor_name": keyword,
                        "subject_type": keyword,
                        "subject_id": keyword,
                        "from_state": keyword,
                        "to_state": keyword,
                        // ..and details are kept as they are, not indexed: `flattened` refuses
                        // details that aren't an object, which would stop shipping at them.
                        "details": { "type": "object", "enabled": false },
                        "prev_hash": keyword,
                        "hash": keyword,
                        "created_at": date,
                        "event_id": keyword,
                        "anchored_at": date,
                        "path": keyword,
                    },
                },
            },
        });
        let path = format!("/_ilm/policy/{stream}");
        let response = sink
            .send(Method::PUT, &path, |request| request.json(&policy))
            .await?;
        sink.successful(response)?;
        let path = format!("/_index_template/{stream}");
        let response = sink
            .send(Method::PUT, &path, |request| request.json(&template))
            .await?;
        sink.successful(response)?;
        Ok(())
    }
}
