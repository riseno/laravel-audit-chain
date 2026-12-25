//! `audit:anchor`, scheduled daily at 04:45 when an anchor disk is set.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use super::{Chains, describe};
use crate::Error;
use crate::service_provider::{anchor_disk, settings};

/// Anchor each audit chain: write its head to the anchor disk, and send it to each sink. Without
/// an anchor disk, it warns and anchors nothing. Exits 1 when a chain couldn't be anchored.
#[derive(clap::Parser)]
#[command(name = "audit:anchor")]
pub(crate) struct Anchor {
    #[command(flatten)]
    chains: Chains,
}

#[laravel::console::command]
impl Anchor {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if settings().await?.anchor_disk.is_none() {
            console.warn(format!(
                "{}, so nothing was anchored. {}.",
                Error::NoAnchorDisk,
                Error::NoAnchorDisk.hint()
            ));
            return Ok(0);
        }
        let mut failed = false;
        for (chain, result) in self.chains.each(async |chain| chain.anchor().await).await? {
            match result {
                Ok(Some(anchor)) => console.info(format!(
                    "[{chain}] anchored at seq {}: {}.",
                    anchor.seq, anchor.path
                )),
                Ok(None) => console.info(format!("[{chain}] has no events to anchor yet.")),
                Err(error) => {
                    failed = true;
                    console.error(format!(
                        "[{chain}] couldn't be anchored: {}",
                        describe(&error)
                    ));
                }
            }
        }
        Ok(u8::from(failed))
    }
}

pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Anchor>();
    if anchor_disk(app.config()).is_some() {
        app.schedule()
            .command("audit:anchor")
            .daily_at("04:45")
            .on_one_runner();
    }
}
