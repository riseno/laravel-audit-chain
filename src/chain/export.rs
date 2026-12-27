//! Exports: a chain's events as CSV or JSON Lines with their hashes, to a disk or as a download,
//! read in batches as the file is written, and recorded in the chain as `audit.exported`.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::db::{self, Driver};
use laravel::http::Download;
use laravel::model::Model;
use laravel::storage::{self, Bytes};
use laravel::stream::{self, BoxStream, StreamExt};
use laravel::time::Timestamp;
use laravel::time::civil::Date;
use serde_json::json;

use crate::chain::events::days;
use crate::models::event::EventRow;
use crate::models::head::HeadRow;
use crate::{Actor, AuditEvent, Chain, Error, PendingEvent};

/// How many events a batch of an export reads.
const BATCH: u64 = 500;

/// The CSV's columns. A file is one chain's, so `organization_id` isn't one of them.
const COLUMNS: [&str; 14] = [
    "id",
    "seq",
    "created_at",
    "action",
    "actor_type",
    "actor_id",
    "subject_type",
    "subject_id",
    "from_state",
    "to_state",
    "details",
    "prev_hash",
    "hash",
    // Added after the rest, so a column's place in an older export holds.
    "actor_name",
];

impl Chain {
    /// An export of the chain's events, in seq order with their hashes: CSV unless
    /// [`json`](Export::json) is asked for. Await [`store`](Export::store) for a file on a disk, or
    /// return [`download`](Export::download)'s response.
    ///
    /// ```no_run
    /// # async fn example(from: laravel::time::Timestamp, until: laravel::time::Timestamp) -> laravel::Result<()> {
    /// let rows = laravel_audit_chain::Chain::current()
    ///     .export()
    ///     .between(from, until)
    ///     .store("exports/audit.csv")
    ///     .disk("s3")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn export(self) -> Export {
        Export {
            chain: self,
            between: None,
            action: None,
            format: Format::Csv,
            record: self.record("audit.exported"),
        }
    }
}

/// An export being made, which [`Chain::export`] starts. It has the chain's events up to its head
/// when it starts, chained ones alone: imported events are in it once `audit:backfill` chains
/// them.
///
/// CSV has a header row, `id, seq, created_at, action, actor_type, actor_id, subject_type,
/// subject_id, from_state, to_state, details, prev_hash, hash, actor_name`, and `details` as JSON.
/// A cell that starts with `=`, `+`, `-`, `@`, a tab or a CR has a `'` before it, so a spreadsheet
/// doesn't run it as a formula. CSV is for reading: it can't tell an empty text from none. JSON Lines have one
/// event a line, with those keys and `organization_id`, every field as the hash has it, so each
/// line checks offline: drop `hash`, canonicalize as RFC 8785, and hash with SHA-256.
///
/// Each export records `audit.exported` in the chain, with `from`, `until`, `action`, `format`
/// and `rows` in its details.
#[derive(Clone, Debug)]
#[must_use = "an export is made when it's stored or downloaded"]
pub struct Export {
    chain: Chain,
    between: Option<(Timestamp, Timestamp)>,
    action: Option<String>,
    format: Format,
    /// The export's own record, `audit.exported`.
    record: PendingEvent,
}

#[derive(Clone, Copy, Debug)]
enum Format {
    Csv,
    Json,
}

impl Export {
    /// The events recorded from `from` to `until`, both included, as
    /// [`Events::between`](crate::Events::between) reads them.
    pub fn between(mut self, from: Timestamp, until: Timestamp) -> Self {
        self.between = Some((from, until));
        self
    }

    /// The events recorded from the start of day `first` to the end of day `last`, in UTC, as
    /// [`Events::between_days`](crate::Events::between_days) reads them.
    pub fn between_days(mut self, first: Date, last: Date) -> Self {
        self.between = Some(days(first, last));
        self
    }

    /// The events of one action alone, such as `request.approved`.
    pub fn action(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }

    /// Who exported it, for its `audit.exported` record: any model.
    pub fn by<M: Model>(mut self, actor: &M) -> Self {
        self.record = self.record.by(actor);
        self
    }

    /// Who exported it, when it's no model, such as `ops@cli`.
    pub fn by_system(mut self, name: impl Into<String>) -> Self {
        self.record = self.record.by_system(name);
        self
    }

    /// Who exported it, by type and name, as
    /// [`PendingEvent::by_actor`](crate::PendingEvent::by_actor).
    pub fn by_actor(mut self, actor: Actor) -> Self {
        self.record = self.record.by_actor(actor);
        self
    }

    /// CSV, as it is unless [`json`](Self::json) is asked for.
    pub fn csv(mut self) -> Self {
        self.format = Format::Csv;
        self
    }

    /// JSON Lines: one event a line.
    pub fn json(mut self) -> Self {
        self.format = Format::Json;
        self
    }

    /// The export, written to `path` on the default disk, or the one [`disk`](PendingStore::disk)
    /// names. Awaited, it's the number of events written.
    pub fn store(self, path: impl Into<String>) -> PendingStore {
        PendingStore {
            export: self,
            path: path.into(),
            disk: None,
        }
    }

    /// The export as a download named `name`, such as `audit.jsonl`, made as it's sent: return it
    /// from a handler. Its `audit.exported` record is made first, as the download is sent after
    /// the handler returns.
    ///
    /// ```no_run
    /// use laravel::http::Download;
    /// use laravel_audit_chain::Chain;
    ///
    /// async fn export() -> laravel::Result<Download> {
    ///     Chain::current().export().json().download("audit.jsonl").await
    /// }
    /// ```
    ///
    /// The batches are read once the handler has returned, on the chain's connection, so with
    /// row-level security on the package's tables, which holds a request's queries to its
    /// transaction, it's refused before it starts: [`store`](Self::store) the export and send the
    /// file instead.
    ///
    /// # Errors
    ///
    /// [`Error::DownloadUnderRowLevelSecurity`] under row-level security, as [`Chain::head`], and
    /// the record's.
    pub async fn download(self, name: impl Into<String>) -> laravel::Result<Download> {
        let (rows, file) = self
            .chain
            .run(async |organization_id| {
                // Refused before anything is recorded or sent, rather than break part way...
                if row_level_security().await? {
                    return Err(Error::DownloadUnderRowLevelSecurity.into());
                }
                self.file(organization_id).await
            })
            .await?;
        self.recorded(rows).await?;
        Ok(Download::try_stream(name, file))
    }

    /// The export's file, read in batches as it's written, and how many events it has, from
    /// chain `organization_id` on the current connection.
    async fn file(
        &self,
        organization_id: i64,
    ) -> laravel::Result<(u64, BoxStream<'static, laravel::Result<Bytes>>)> {
        // Up to the head as it is now: events appended while the file is written come after it...
        let head = HeadRow::query()
            .filter(HeadRow::organization_id.eq(organization_id))
            .value(HeadRow::seq)
            .await?
            .unwrap_or(0);
        let events = db::table(EventRow::META.table)
            .filter(EventRow::organization_id.eq(organization_id))
            .filter(EventRow::seq.le(head))
            .filter(
                self.between
                    .map(|(from, until)| EventRow::created_at.between(from, until)),
            )
            .filter(EventRow::action.eq_if_some(self.action.as_deref()));
        let rows = events.count().await?;
        let format = self.format;
        let header = match format {
            Format::Csv => Some(Ok(Bytes::from(csv_line(
                COLUMNS.map(|column| Some(column.to_owned())),
            )))),
            Format::Json => None,
        };
        let batches = events
            .chunk_by_id::<EventRow>(BATCH, "seq")
            .map(move |batch| {
                let mut chunk = String::new();
                for row in batch? {
                    chunk.push_str(&format.line(&AuditEvent::from(row))?);
                }
                Ok(Bytes::from(chunk))
            });
        Ok((rows, stream::iter(header).chain(batches).boxed()))
    }

    async fn recorded(&self, rows: u64) -> laravel::Result<AuditEvent> {
        let format = match self.format {
            Format::Csv => "csv",
            Format::Json => "json",
        };
        self.record
            .clone()
            .with(json!({
                "from": self.between.map(|(from, _)| from),
                "until": self.between.map(|(_, until)| until),
                "action": self.action,
                "format": format,
                "rows": rows,
            }))
            .await
    }
}

/// Whether PostgreSQL's row-level security is on for the package's events, as
/// `enable_row_level_security` turns it on.
async fn row_level_security() -> laravel::Result<bool> {
    if db::default_connection()?.driver() != Driver::Postgres {
        return Ok(false);
    }
    let on: Option<bool> = db::query!(
        "select exists (select 1 from pg_class where oid = to_regclass('audit_chain_events') and relrowsecurity)"
    )
    .scalar()
    .await?;
    Ok(on == Some(true))
}

impl Format {
    fn line(self, event: &AuditEvent) -> laravel::Result<String> {
        Ok(match self {
            Self::Json => serde_json::to_string(event)? + "\n",
            Self::Csv => csv_line([
                Some(event.id.to_string()),
                event.seq.map(|seq| seq.to_string()),
                Some(event.created_at.to_string()),
                Some(event.action.clone()),
                event.actor_type.clone(),
                event.actor_id.clone(),
                event.subject_type.clone(),
                event.subject_id.clone(),
                event.from_state.clone(),
                event.to_state.clone(),
                event
                    .details
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
                event.prev_hash.clone(),
                event.hash.clone(),
                event.actor_name.clone(),
            ]),
        })
    }
}

/// A CSV line of `cells`, an empty cell for `None`.
fn csv_line(cells: impl IntoIterator<Item = Option<String>>) -> String {
    let cells: Vec<String> = cells
        .into_iter()
        .map(|cell| cell.as_deref().map(csv_cell).unwrap_or_default())
        .collect();
    cells.join(",") + "\n"
}

/// A CSV cell: kept as text, not run as a formula, with a `'` before it if it starts as one does,
/// and quoted if it has a comma, a quote or a line break.
fn csv_cell(text: &str) -> String {
    let text = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

/// An export being written to a disk, which [`Export::store`] starts: await it for the number of
/// events written.
#[derive(Clone, Debug)]
#[must_use = "an export is stored when it's awaited"]
pub struct PendingStore {
    export: Export,
    path: String,
    disk: Option<String>,
}

impl PendingStore {
    /// The disk to write it to, rather than the default disk.
    pub fn disk(mut self, disk: impl Into<String>) -> Self {
        self.disk = Some(disk.into());
        self
    }
}

impl IntoFuture for PendingStore {
    type Output = laravel::Result<u64>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let disk = match &self.disk {
                Some(disk) => storage::disk(disk)?,
                None => storage::default_disk()?,
            };
            let export = &self.export;
            export
                .chain
                .run(async |organization_id| {
                    let (rows, file) = export.file(organization_id).await?;
                    // Recorded first, so an export whose record can't be made isn't written...
                    export.recorded(rows).await?;
                    disk.write_stream(&self.path, file).await?;
                    Ok(rows)
                })
                .await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_cells_are_quoted_and_never_formulas() {
        assert_eq!(csv_cell("request.approved"), "request.approved");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_cell("two\nlines"), "\"two\nlines\"");
        for formula in ["=1+1", "+1", "-1", "@SUM(A1)", "\tx", "\rx"] {
            assert!(
                csv_cell(formula).trim_start_matches('"').starts_with('\''),
                "{formula}"
            );
        }
        assert_eq!(
            csv_cell("=HYPERLINK(\"x\",\"y\")"),
            "\"'=HYPERLINK(\"\"x\"\",\"\"y\"\")\""
        );
        assert_eq!(
            csv_line([Some("a".into()), None, Some("=b".into())]),
            "a,,'=b\n"
        );
    }
}
