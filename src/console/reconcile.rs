//! `audit:reconcile`, scheduled daily at 03:30 when a sink is set.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use super::ship::chosen;
use super::{Chains, count, describe};
use crate::Chain;
use crate::events::SinkOutOfSync;
use crate::sinks::Reconciliation;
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
                    console.error(format!(
                        "[{chain}] couldn't be reconciled: {}",
                        describe(&error)
                    ));
                    continue;
                }
            };
            for (sink, result, alerted) in reconciled {
                match result {
                    Ok(found) if found.is_in_sync() => console.info(format!(
                        "[{chain}] {sink}: in sync, {} to seq {}.",
                        count(found.held, "event"),
                        found.shipped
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
                            "[{chain}] {sink}: OUT OF SYNC: shipped to seq {}, it holds {}{hash}{stalled}.",
                            found.shipped,
                            count(found.held, "event")
                        ));
                        console.error(format!("  Next: {}.", next_step(&found)));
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

/// What to do about a sink out of sync, for the first thing wrong with it.
fn next_step(found: &Reconciliation) -> &'static str {
    if !found.last_matches {
        "the chain changed after it was shipped, or the sink's copy did: run audit:verify, and compare the two"
    } else if found.stalled_since.is_some() {
        "it has taken nothing for a day: check it takes writes, then run audit:ship and read what it refuses"
    } else if found.held > u64::try_from(found.shipped).unwrap_or(0) {
        "it holds events past its cursor, as after a refusal or while a ship runs: run audit:ship, and read what it refuses"
    } else {
        "it lost events it was shipped, as when an index is deleted: compare its copy with an export of the chain"
    }
}

pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Reconcile>();
}
