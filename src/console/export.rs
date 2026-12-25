//! `audit:export`: one chain's events from one day to another, to a disk.

use std::future::IntoFuture;

use laravel::console::{Console, clap};
use laravel::container::Registrar;
use laravel::time::civil::Date;

use super::Chains;
use crate::Chain;

/// Export one audit chain's events, from one day to another, both included, with their hashes,
/// as CSV or JSON Lines, to a disk. The export is recorded in the chain as `audit.exported`.
#[derive(clap::Parser)]
#[command(name = "audit:export")]
pub(crate) struct Export {
    #[command(flatten)]
    chains: Chains,

    /// The first day, as 2027-01-01
    #[arg(long)]
    from: Date,

    /// The last day, as 2027-03-31
    #[arg(long)]
    to: Date,

    /// One action's events alone, as request.approved
    #[arg(long)]
    action: Option<String>,

    #[arg(long, value_enum, default_value_t = Format::Csv)]
    format: Format,

    /// The disk it's written to
    #[arg(long, default_value = "local")]
    disk: String,

    /// Its path on the disk [default: exports/audit-{chain}-{from}-{to}.csv or .jsonl]
    #[arg(long)]
    path: Option<String>,
}

#[derive(clap::ValueEnum, Clone, Copy)]
enum Format {
    Csv,
    /// JSON Lines
    Json,
}

#[laravel::console::command]
impl Export {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let Some(name) = self.chain() else {
            console.error("Name the chain to export: --organization=<slug or ID>, or --platform.");
            return Ok(1);
        };
        // The days in the application's time zone...
        let zone = laravel::now().time_zone().clone();
        let from = self.from.to_zoned_datetime(zone.clone())?.timestamp();
        let until = self
            .to
            .at(23, 59, 59, 0)
            .to_zoned_datetime(zone)?
            .timestamp();
        let extension = match self.format {
            Format::Csv => "csv",
            Format::Json => "jsonl",
        };
        let path = self.path.clone().unwrap_or_else(|| {
            format!("exports/audit-{name}-{}-{}.{extension}", self.from, self.to)
        });
        // ..and who exported it, as the operating system names them.
        let by = format!("{}@cli", std::env::var("USER").as_deref().unwrap_or("cli"));
        // Owning what it needs, as the compiler can't yet prove a `Send` future that borrows...
        let (action, format, disk, file) = (
            self.action.clone(),
            self.format,
            self.disk.clone(),
            path.clone(),
        );
        let exported = self
            .chains
            .each(move |chain: Chain| {
                let mut export = chain.export().between(from, until).by_system(&by);
                if let Some(action) = &action {
                    export = export.action(action);
                }
                if let Format::Json = format {
                    export = export.json();
                }
                export.store(&file).disk(&disk).into_future()
            })
            .await?;
        let mut failed = false;
        for (chain, result) in exported {
            match result {
                Ok(rows) => console.info(format!(
                    "[{chain}] {rows} events exported to {}: {path}.",
                    self.disk
                )),
                Err(error) => {
                    failed = true;
                    console.error(format!("[{chain}] couldn't be exported: {error}"));
                }
            }
        }
        Ok(u8::from(failed))
    }
}

impl Export {
    /// The chain's name in the default path, `None` with the `organization` feature when neither
    /// `--organization` nor `--platform` names one.
    fn chain(&self) -> Option<String> {
        if self.chains.platform {
            return Some("application".to_owned());
        }
        #[cfg(feature = "organization")]
        return self.chains.organization.clone();
        #[cfg(not(feature = "organization"))]
        Some("application".to_owned())
    }
}

pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Export>();
}
