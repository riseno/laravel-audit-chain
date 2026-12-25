//! `audit:reconcile`, scheduled daily at 03:30 when a sink is set.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use super::Chains;
use super::ship::{chosen, describe};
use crate::Chain;
use crate::events::SinkOutOfSync;
use crate::sinks::ship::reconcile_each;

/// Reconcile each audit chain with each sink: as many events as its cursor says, the chain's hash
/// for the last, and no event left waiting for more than a day. A sink out of sync dispatches
/// `SinkOutOfSync`. Exits 1 when one is, or couldn't be checked.
#[derive(clap::Parser)]
#[command(name = "audit:reconcile")]
pub(crate) struct Reconcile {
    /// One sink, by its name
    #[arg(long)]
    sink: Option<String>,

    #[command(flatten)]
    chains: Chains,
}

#[laravel::console::command]
impl Reconcile {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if let Err(code) = chosen(self.sink.as_deref(), "reconciled", console).await {
            return Ok(code);
        }
        // Owning what it needs, as the compiler can't yet prove a `Send` future that borrows, or
        // that holds the sinks...
        let named = self.sink.clone();
        let reconciled = self
            .chains
            .each(move |chain: Chain| {
                let named = named.clone();
                async move {
                    let found = reconcile_each(chain, named).await?;
                    // ..and in the chain's organization, where a queued listener runs, kept apart
                    // from what's found, which is printed whatever a listener does.
                    let mut alerted = Vec::with_capacity(found.len());
                    for (sink, result) in found {
                        let alert = match &result {
                            Ok(found) if !found.is_in_sync() => {
                                SinkOutOfSync {
                                    organization_id: found.organization_id,
                                    sink: found.sink.clone(),
                                    shipped: found.shipped,
                                    held: found.held,
                                }
                                .dispatch()
                                .await
                            }
                            _ => Ok(()),
                        };
                        alerted.push((sink, result, alert));
                    }
                    Ok(alerted)
                }
            })
            .await?;
        let mut failed = false;
        for (chain, result) in reconciled {
            let reconciled = match result {
                Ok(reconciled) => reconciled,
                Err(error) => {
                    failed = true;
                    console.error(format!("[{chain}] couldn't be reconciled: {error}"));
                    continue;
                }
            };
            for (sink, result, alerted) in reconciled {
                match result {
                    Ok(found) if found.is_in_sync() => console.info(format!(
                        "[{chain}] {sink}: in sync, {} events to seq {}.",
                        found.held, found.shipped
                    )),
                    Ok(found) => {
                        failed = true;
                        let hash = if found.last_matches {
                            String::new()
                        } else {
                            format!(", and not the chain's hash for seq {}", found.shipped)
                        };
                        let stalled = match found.stalled_since {
                            Some(at) => format!(", and none of the events since {at}"),
                            None => String::new(),
                        };
                        console.error(format!(
                            "[{chain}] {sink}: OUT OF SYNC: shipped to seq {}, it holds {} events{hash}{stalled}.",
                            found.shipped, found.held
                        ));
                        if let Err(error) = alerted {
                            console.error(format!("  SinkOutOfSync's listeners failed: {error}"));
                        }
                    }
                    Err(error) => {
                        failed = true;
                        console.error(format!(
                            "[{chain}] {sink}: couldn't be reconciled: {}",
                            describe(&error)
                        ));
                    }
                }
            }
        }
        Ok(u8::from(failed))
    }
}

pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Reconcile>();
}
