//! The commands, and the options they share: `--organization` for one organization's chain,
//! `--platform` for the application's alone, neither for every chain.

mod anchor;
mod backfill;
mod export;
mod reconcile;
mod ship;
mod sink_setup;
mod verify;

use laravel::console::clap;
use laravel::container::Registrar;
use laravel::str::Str;

use crate::{Chain, Error};

/// Register the commands and their schedule.
pub(crate) fn register(app: &mut Registrar) {
    verify::register(app);
    backfill::register(app);
    anchor::register(app);
    export::register(app);
    ship::register(app);
    reconcile::register(app);
    sink_setup::register(app);
}

/// Schedule the sinks' commands, for a provider with a sink: `audit:ship` hourly, and
/// `audit:reconcile` daily at 03:30, apart from shipping.
pub(crate) fn schedule_sinks(app: &mut Registrar) {
    app.schedule()
        .command("audit:ship")
        .hourly()
        .on_one_runner();
    app.schedule()
        .command("audit:reconcile")
        .daily_at("03:30")
        .on_one_runner();
}

/// `n` of `noun`, plural but for one, as `1 event` and `3 events`.
pub(crate) fn count(n: u64, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {}", noun.plural())
    }
}

/// An error for a command's output: a sink's with its reason, which its message keeps from
/// clients, and the package's others with their hint, which says what to do next.
pub(crate) fn describe(error: &laravel::Error) -> String {
    match Error::from_laravel(error) {
        Some(sink @ Error::Sink { reason, .. }) => format!("{sink}: {reason}"),
        Some(other) => other.hint(),
        None => error.to_string(),
    }
}

/// The chains a command runs on.
#[derive(clap::Args, Clone, Debug, Default)]
pub(crate) struct Chains {
    /// One organization's chain, by its slug or its ID
    #[cfg(feature = "organization")]
    #[arg(long)]
    organization: Option<String>,

    /// The application's chain alone
    #[arg(long)]
    platform: bool,
}

impl Chains {
    /// Runs `work` on each chain: the application's, then, with the `organization` feature, every
    /// organization's, trashed ones too, each inside it, so one organization's error doesn't stop
    /// the others. Each result comes with the chain's label, as `application` or
    /// ``Acme (`acme`)``.
    pub(crate) async fn each<T>(
        &self,
        work: impl AsyncFn(Chain) -> laravel::Result<T>,
    ) -> laravel::Result<Vec<(String, laravel::Result<T>)>> {
        let mut done = Vec::new();
        #[cfg(feature = "organization")]
        let application = self.organization.is_none();
        #[cfg(not(feature = "organization"))]
        let application = true;
        if application {
            done.push(("application".to_owned(), work(Chain::platform()).await));
        }
        if self.platform {
            return Ok(done);
        }
        #[cfg(feature = "organization")]
        {
            use laravel_organization::Organization;

            let mut organizations = Organization::query();
            if let Some(named) = &self.organization {
                organizations = match named.parse::<i64>() {
                    Ok(id) => organizations.filter(Organization::id.eq(id)),
                    Err(_) => organizations.filter(Organization::slug.eq(named.as_str())),
                };
            }
            let organizations = organizations.order_by(Organization::id).get().await?;
            if let (Some(named), true) = (&self.organization, organizations.is_empty()) {
                done.push((
                    named.clone(),
                    Err(laravel::Error::msg(format!(
                        "no organization has the slug or ID `{named}`"
                    ))),
                ));
            }
            for organization in organizations {
                let label = format!("{} (`{}`)", organization.name, organization.slug);
                let result = organization.execute(|| work(Chain::current())).await;
                done.push((label, result));
            }
        }
        Ok(done)
    }
}
