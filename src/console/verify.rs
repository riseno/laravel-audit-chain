//! `audit:verify`, scheduled daily at 04:30.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use super::Chains;

/// Verify each audit chain: every hash recomputed, every link and place checked, and the head
/// where the chain ends. Exits 1 when a chain has a problem or couldn't be read.
#[derive(clap::Parser)]
#[command(name = "audit:verify")]
pub(crate) struct Verify {
    #[command(flatten)]
    chains: Chains,
}

#[laravel::console::command]
impl Verify {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut failed = false;
        for (chain, result) in self.chains.each(async |chain| chain.verify().await).await? {
            match result {
                Ok(report) if report.is_intact() => {
                    let unchained = match report.unchained {
                        0 => String::new(),
                        n => format!(", {n} imported not yet chained: run audit:backfill"),
                    };
                    console.info(format!(
                        "[{chain}] intact: {} events verified{unchained}.",
                        report.checked
                    ));
                }
                Ok(report) => {
                    failed = true;
                    console.error(format!(
                        "[{chain}] BROKEN: {} problems, {} events walked.",
                        report.problems.len(),
                        report.checked
                    ));
                    for problem in &report.problems {
                        console.error(format!("  {problem}"));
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
