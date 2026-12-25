//! `audit:verify`, scheduled daily at 04:30.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use super::{Chains, count, describe};
use crate::events::ChainBroken;

/// Verify each audit chain: every hash recomputed, every link and place checked, the head where
/// the chain ends, and every anchor up to the head. A broken chain, or one that couldn't be read,
/// dispatches `ChainBroken`. Exits 1 when a chain has a problem or couldn't be read.
#[derive(clap::Parser)]
#[command(name = "audit:verify")]
pub(crate) struct Verify {
    #[command(flatten)]
    chains: Chains,
}

#[laravel::console::command]
impl Verify {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let verified = self
            .chains
            .each(async |chain| {
                let report = chain.verify().await;
                // In the chain's organization, where a queued listener runs, and kept apart from
                // the report, which is printed whatever a listener does. A chain that couldn't be
                // verified alerts too, so a row or an anchor that can't be read doesn't silence it.
                let first = match &report {
                    Ok(report) => report
                        .problems
                        .first()
                        .map(serde_json::to_value)
                        .transpose()?,
                    Err(_) => Some(serde_json::json!({ "problem": "unverified" })),
                };
                let alerted = match first {
                    Some(first) => {
                        ChainBroken {
                            organization_id: chain.organization_id()?,
                            problems: report.as_ref().map_or(0, |report| report.problems.len()),
                            first,
                        }
                        .dispatch()
                        .await
                    }
                    None => Ok(()),
                };
                Ok((report, alerted))
            })
            .await?;
        let mut failed = false;
        for (chain, result) in verified {
            let (report, alerted) = match result {
                Ok(verified) => verified,
                Err(error) => (Err(error), Ok(())),
            };
            match report {
                Ok(report) if report.is_intact() => {
                    let anchored = match &report.anchor {
                        Some(anchor) => format!(", anchored at seq {}", anchor.seq),
                        None => String::new(),
                    };
                    let unchained = match report.unchained {
                        0 => String::new(),
                        n => format!(", {n} imported not yet chained: run audit:backfill"),
                    };
                    console.info(format!(
                        "[{chain}] intact: {} verified{anchored}{unchained}.",
                        count(report.checked, "event")
                    ));
                }
                Ok(report) => {
                    failed = true;
                    console.error(format!(
                        "[{chain}] BROKEN: {}, {} walked.",
                        count(report.problems.len() as u64, "problem"),
                        count(report.checked, "event")
                    ));
                    for problem in &report.problems {
                        console.error(format!("  {problem}"));
                    }
                    console.error(BROKEN);
                }
                Err(error) => {
                    failed = true;
                    console.error(format!(
                        "[{chain}] couldn't be verified: {}",
                        describe(&error)
                    ));
                }
            }
            if let Err(error) = alerted {
                console.error(format!("  ChainBroken's listeners failed: {error}"));
            }
        }
        Ok(u8::from(failed))
    }
}

/// What to do about a broken chain.
const BROKEN: &str = "  Next: find what changed by comparing the chain with a backup or a sink's copy (each anchor vouches for the events up to its seq), restore its rows from the one that matches, and find out who could write them.";

pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Verify>();
    app.schedule()
        .command("audit:verify")
        .daily_at("04:30")
        .on_one_runner();
}
