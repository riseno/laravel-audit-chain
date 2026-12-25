//! `audit:verify`, scheduled daily at 04:30.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use super::Chains;
use crate::events::ChainBroken;

/// Verify each audit chain: every hash recomputed, every link and place checked, the head where
/// the chain ends, and the latest anchor where the chain has it. A broken chain dispatches
/// `ChainBroken`. Exits 1 when a chain has a problem or couldn't be read.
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
                let report = chain.verify().await?;
                // In the chain's organization, where a queued listener runs, and kept apart from
                // the report, which is printed whatever a listener does...
                let alerted = match report.problems.first() {
                    Some(first) => {
                        ChainBroken {
                            organization_id: report.organization_id,
                            problems: report.problems.len(),
                            first: serde_json::to_value(first)?,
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
            match result {
                Ok((report, _)) if report.is_intact() => {
                    let anchored = match &report.anchor {
                        Some(anchor) => format!(", anchored at seq {}", anchor.seq),
                        None => String::new(),
                    };
                    let unchained = match report.unchained {
                        0 => String::new(),
                        n => format!(", {n} imported not yet chained: run audit:backfill"),
                    };
                    console.info(format!(
                        "[{chain}] intact: {} events verified{anchored}{unchained}.",
                        report.checked
                    ));
                }
                Ok((report, alerted)) => {
                    failed = true;
                    console.error(format!(
                        "[{chain}] BROKEN: {} problems, {} events walked.",
                        report.problems.len(),
                        report.checked
                    ));
                    for problem in &report.problems {
                        console.error(format!("  {problem}"));
                    }
                    if let Err(error) = alerted {
                        console.error(format!("  ChainBroken's listeners failed: {error}"));
                    }
                }
                Err(error) => {
                    failed = true;
                    console.error(format!("[{chain}] couldn't be verified: {error}"));
                }
            }
        }
        Ok(u8::from(failed))
    }
}

pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Verify>();
    app.schedule()
        .command("audit:verify")
        .daily_at("04:30")
        .on_one_runner();
}
