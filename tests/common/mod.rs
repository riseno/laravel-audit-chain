//! A cluster of application instances in one process, sharing one database the way separate
//! servers do: each `Application` has its own connection pool, container and clock, and the
//! database is the only thing they share. Every test gets a database of its own, migrated and
//! committed for real, so concurrent transactions meet as they do in production.
//!
//! The database is SQLite in a file, or the server `TEST_DATABASE_URL` names, as CI's PostgreSQL
//! and MySQL jobs do: each test creates its own database there.
//!
//! With the `organization` feature, the current chain is an organization's, so each cluster makes
//! Acme and runs `on` and `race` inside it: the same tests prove both modes.
//!
//! Every instance's clock stands at [`NOW`], a Monday.

#![allow(dead_code, reason = "each test file uses some of these")]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};

use laravel::auth::{Authenticatable, RememberToken};
use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::model::{create, model};
use laravel::str::Uuid;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_audit_chain::prelude::*;

laravel::db::migrations!(fn migrations = "tests/migrations");

/// Where every instance's clock stands: Monday 4 January 2027, 09:00 UTC.
pub const NOW: &str = "2027-01-04T09:00:00Z";

/// The key `laravel new` generates is a `u64`, so the tests' user has one.
#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: u64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[cfg(feature = "organization")]
impl laravel_organization::HasOrganizations for User {}

/// A subject with a UUID key.
#[model]
pub struct Document {
    pub id: Uuid,
    pub title: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A subject keyed by a string.
#[model]
pub struct Connector {
    #[key]
    pub slug: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Several instances of one application on one database.
pub struct Cluster {
    pub apps: Vec<Application>,
    /// The organization `on` and `race` run in, with the `organization` feature.
    #[cfg(feature = "organization")]
    pub organization: laravel_organization::Organization,
    database: Database,
}

/// Where a test's database lives, to delete it afterwards.
enum Database {
    File(String),
    /// The server's URL and the database's name.
    Server(String, String),
}

impl Cluster {
    /// The first instance, for work that any instance could do.
    pub fn app(&self) -> &Application {
        &self.apps[0]
    }

    /// Every instance's clock to `at`, such as `"2027-01-09T12:00:00Z"`.
    pub fn travel_to(&self, at: &str) {
        let at: Timestamp = at.parse().expect("an instant");
        for app in &self.apps {
            app.travel_to(at);
        }
    }

    /// Run `work` on instance `i`, as a request to that server would, in the cluster's
    /// organization with the `organization` feature.
    pub async fn on<T>(
        &self,
        i: usize,
        work: impl AsyncFnOnce() -> laravel::Result<T>,
    ) -> laravel::Result<T> {
        #[cfg(feature = "organization")]
        let organization = self.organization.clone();
        self.apps[i % self.apps.len()]
            .scope(async move || {
                #[cfg(feature = "organization")]
                return organization.execute(|| work()).await;
                #[cfg(not(feature = "organization"))]
                work().await
            })
            .await
    }

    /// Run `work` on the first instance, outside any organization: for raw SQL on the package's
    /// tables, and the application's chain.
    pub async fn outside<T>(
        &self,
        work: impl AsyncFnOnce() -> laravel::Result<T>,
    ) -> laravel::Result<T> {
        self.apps[0].scope(work).await
    }

    /// Every result of `work`, run once for each of `n` requests, spread over the servers, all
    /// at once.
    pub async fn race<T: Send + 'static>(
        &self,
        n: usize,
        work: impl Fn(usize) -> Pin<Box<dyn Future<Output = laravel::Result<T>> + Send>>,
    ) -> Vec<laravel::Result<T>> {
        let tasks: Vec<_> = (0..n)
            .map(|i| {
                let app = self.apps[i % self.apps.len()].clone();
                let job = work(i);
                #[cfg(feature = "organization")]
                let organization = self.organization.clone();
                tokio::spawn(async move {
                    app.scope(async move || {
                        #[cfg(feature = "organization")]
                        return organization.execute(|| job).await;
                        #[cfg(not(feature = "organization"))]
                        job.await
                    })
                    .await
                })
            })
            .collect();
        let mut results = Vec::with_capacity(n);
        for task in tasks {
            results.push(task.await.expect("a request panicked"));
        }
        results
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        match &self.database {
            Database::File(file) => {
                for suffix in ["", "-wal", "-shm"] {
                    let _ = std::fs::remove_file(format!("{file}{suffix}"));
                }
            }
            // A runtime of its own, as `Drop` can't await, connected to the server's own
            // database, as a database can't be dropped from inside it...
            Database::Server(server, name) => {
                let (server, name) = (server.clone(), name.clone());
                let dropped = std::thread::spawn(move || {
                    let (maintenance, sql) = if server.starts_with("postgres") {
                        (
                            "postgres",
                            format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
                        )
                    } else {
                        ("mysql", format!("DROP DATABASE IF EXISTS `{name}`"))
                    };
                    let app = Application::configure()
                        .for_testing(env!("CARGO_MANIFEST_DIR"))
                        .with_env("DATABASE_URL", format!("{server}/{maintenance}"))
                        .create();
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("a runtime to drop the database");
                    runtime.block_on(app.scope(async || {
                        db::default_connection()?
                            .query(db::AssertSqlSafe(sql))
                            .statement()
                            .await
                    }))
                });
                if let Ok(Err(error)) = dropped.join() {
                    eprintln!("couldn't drop the test database: {error}");
                }
            }
        }
    }
}

static DATABASES: AtomicU64 = AtomicU64::new(0);

/// A new database's URL: a file for SQLite, or a database on `TEST_DATABASE_URL`'s server.
fn new_database() -> (String, Database) {
    let name = format!(
        "audit_{}_{}",
        std::process::id(),
        DATABASES.fetch_add(1, Ordering::Relaxed)
    );
    match std::env::var("TEST_DATABASE_URL") {
        Ok(url) => {
            let (server, _) = url
                .rsplit_once('/')
                .expect("TEST_DATABASE_URL names a database");
            (
                format!("{server}/{name}"),
                Database::Server(server.to_owned(), name),
            )
        }
        Err(_) => {
            let file = std::env::temp_dir().join(format!("{name}.sqlite"));
            let file = file.to_string_lossy().into_owned();
            (
                format!("sqlite://{file}?mode=rwc&journal_mode=wal&busy_timeout=20000"),
                Database::File(file),
            )
        }
    }
}

/// The database the tests run on.
pub fn driver() -> &'static str {
    match std::env::var("TEST_DATABASE_URL") {
        Ok(url) if url.starts_with("postgres") => "postgres",
        Ok(_) => "mysql",
        Err(_) => "sqlite",
    }
}

/// An instance's settings and the tests' own migrations, with no provider.
pub fn base(url: &str) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", url),
            ("DB_MAX_CONNECTIONS", "4"),
            (
                "APP_KEY",
                "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=",
            ),
        ])
        .with_migrations(migrations())
}

/// [`base`], with laravel-organization's provider under the feature, and the audit chain's.
pub fn application(url: &str) -> ApplicationBuilder {
    application_with(url, AuditChainServiceProvider::new())
}

/// An instance as [`application`] makes, with `provider` for the audit chain's, such as one with
/// an anchor disk or a sink.
pub fn application_with(url: &str, provider: AuditChainServiceProvider) -> ApplicationBuilder {
    let builder = base(url);
    #[cfg(feature = "organization")]
    let builder = builder.with_providers(|providers| {
        providers.add(laravel_organization::OrganizationServiceProvider::<User>::new());
    });
    builder.with_providers(|providers| {
        providers.add(provider);
    })
}

/// `n` instances on a new, migrated database, their clocks at [`NOW`].
pub async fn cluster(n: usize) -> Cluster {
    cluster_with(n, application).await
}

/// `n` instances on a new, migrated database, each made by `make` from the database's URL, such as
/// `|url| application_with(url, provider.clone())`, their clocks at [`NOW`].
pub async fn cluster_with(n: usize, make: impl Fn(&str) -> ApplicationBuilder) -> Cluster {
    let (url, database) = new_database();
    let apps: Vec<Application> = (0..n).map(|_| make(&url).create()).collect();
    apps[0]
        .command("migrate:fresh --force")
        .await
        .assert_successful();
    #[cfg(feature = "organization")]
    let organization = apps[0].scope(async || organization("Acme").await).await;
    let cluster = Cluster {
        apps,
        #[cfg(feature = "organization")]
        organization,
        database,
    };
    cluster.travel_to(NOW);
    cluster
}

/// A new organization, owned by a new user.
#[cfg(feature = "organization")]
pub async fn organization(name: &str) -> laravel_organization::Organization {
    use laravel_organization::{HasOrganizations, Organization};

    let owner = user(&format!("{name} owner")).await;
    create!(Organization {
        name,
        owner_id: owner.user_id(),
    })
    .await
    .unwrap()
}

static USERS: AtomicU64 = AtomicU64::new(0);

pub async fn user(name: &str) -> User {
    let n = USERS.fetch_add(1, Ordering::Relaxed);
    create!(User {
        name,
        email: format!("{}{n}@example.com", name.to_lowercase().replace(' ', ".")),
        password: "password",
    })
    .await
    .unwrap()
}

pub async fn document(title: &str) -> Document {
    create!(Document {
        id: laravel::str::uuid7(),
        title
    })
    .await
    .unwrap()
}

pub async fn connector(slug: &str) -> Connector {
    create!(Connector { slug }).await.unwrap()
}

/// Runs `sql` on the current connection, as someone with the database's credentials would.
pub async fn sql(sql: impl Into<String>) -> laravel::Result<()> {
    db::default_connection()?
        .query(db::AssertSqlSafe(sql.into()))
        .unprepared()
        .await?;
    Ok(())
}

/// Drops the package's triggers, as a database owner can, to tamper with a chain.
pub async fn drop_triggers() -> laravel::Result<()> {
    let statements: &[&str] = match driver() {
        "postgres" => &[
            "drop trigger audit_chain_events_guard on audit_chain_events",
            "drop trigger audit_chain_heads_guard on audit_chain_heads",
        ],
        _ => &[
            "drop trigger audit_chain_events_update",
            "drop trigger audit_chain_events_delete",
            "drop trigger audit_chain_heads_update",
            "drop trigger audit_chain_heads_delete",
        ],
    };
    for statement in statements {
        sql(*statement).await?;
    }
    Ok(())
}

/// Rewrites the current chain from `seq` on, as a database owner with the triggers dropped can:
/// `action` changed there, each hash after it recomputed and linked, and the head moved to match.
pub async fn rewrite(events: &[AuditEvent], seq: usize, action: &str) -> laravel::Result<()> {
    drop_triggers().await?;
    let mut events = events.to_vec();
    events[seq - 1].action = action.to_owned();
    for i in seq - 1..events.len() {
        if i > 0 {
            events[i].prev_hash = events[i - 1].hash.clone();
        }
        events[i].hash = Some(recompute(&serde_json::to_value(&events[i])?));
        let event = &events[i];
        sql(format!(
            "update audit_chain_events set action = '{}', prev_hash = '{}', hash = '{}' where id = '{}'",
            event.action,
            event.prev_hash.as_deref().unwrap_or_default(),
            event.hash.as_deref().unwrap_or_default(),
            event.id
        ))
        .await?;
    }
    sql(format!(
        "update audit_chain_heads set hash = '{}' where organization_id = {}",
        events
            .last()
            .and_then(|event| event.hash.as_deref())
            .unwrap_or_default(),
        chain_id()
    ))
    .await
}

/// The current chain's ID: Acme's with the `organization` feature, else the application's.
pub fn chain_id() -> i64 {
    #[cfg(feature = "organization")]
    return laravel_organization::Organization::current().map_or(0, |organization| organization.id);
    #[cfg(not(feature = "organization"))]
    0
}

/// `n` events recorded in the current chain, `document.signed` with `{"n": i}`.
pub async fn record(n: usize) -> laravel::Result<Vec<AuditEvent>> {
    let mut events = Vec::with_capacity(n);
    for i in 0..n {
        events.push(
            audit("document.signed")
                .by_system("tests")
                .with(serde_json::json!({ "n": i }))
                .await?,
        );
    }
    Ok(events)
}

/// What an auditor recomputes from an event, as an exported JSON line has it: the SHA-256, as hex,
/// of the event without its `hash`, as RFC 8785 canonical JSON.
pub fn recompute(event: &serde_json::Value) -> String {
    use sha2::Digest;

    let mut document = event.clone();
    document
        .as_object_mut()
        .expect("an event is an object")
        .remove("hash");
    let canonical = serde_json_canonicalizer::to_vec(&document).expect("canonical JSON");
    sha2::Sha256::digest(canonical)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
