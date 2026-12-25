//! `audit:backfill`, run after an import.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use super::{Chains, count, describe};

/// Chain each audit chain's imported events after its head, oldest first. Exits 1 when a chain
/// couldn't be backfilled.
#[derive(clap::Parser)]
#[command(name = "audit:backfill")]
pub(crate) struct Backfill {
    #[command(flatten)]
    chains: Chains,
}

#[laravel::console::command]
impl Backfill {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let mut failed = false;
        for (chain, result) in self
            .chains
            .each(async |chain| chain.backfill().await)
            .await?
        {
            match result {
                Ok(chained) => console.info(format!(
                    "[{chain}] {} chained.",
                    count(chained, "imported event")
                )),
                Err(error) => {
                    failed = true;
                    console.error(format!(
                        "[{chain}] couldn't be backfilled: {}",
                        describe(&error)
                    ));
                }
            }
        }
        Ok(u8::from(failed))
    }
}

pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Backfill>();
}
