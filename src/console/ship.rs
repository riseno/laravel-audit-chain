//! `audit:ship`, scheduled hourly when a sink is set.

use std::sync::Arc;

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use super::Chains;
use crate::sinks::Sink;
use crate::sinks::ship::{ship_each, sinks};
use crate::{Chain, Error};

/// Ship each audit chain to each sink, from where the sink's cursor is. Exits 1 when a sink
/// refused an event or failed, or a chain couldn't be read.
#[derive(clap::Parser)]
#[command(name = "audit:ship")]
pub(crate) struct Ship {
    /// One sink, by its name
    #[arg(long)]
    sink: Option<String>,

    #[command(flatten)]
    chains: Chains,
}

#[laravel::console::command]
impl Ship {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if let Err(code) = chosen(self.sink.as_deref(), "shipped", console).await {
            return Ok(code);
        }
        // Owning what it needs, as the compiler can't yet prove a `Send` future that borrows, or
        // that holds the sinks...
        let named = self.sink.clone();
        let shipped = self
            .chains
            .each(move |chain: Chain| ship_each(chain, named.clone()))
            .await?;
        let mut failed = false;
        for (chain, result) in shipped {
            let shipped = match result {
                Ok(shipped) => shipped,
                Err(error) => {
                    failed = true;
                    console.error(format!("[{chain}] couldn't be shipped: {error}"));
                    continue;
                }
            };
            for (sink, result) in shipped {
                match result {
                    Ok(shipped) => {
                        let line = format!(
                            "[{chain}] {sink}: {} shipped, up to seq {}",
                            shipped.stored, shipped.seq
                        );
                        match &shipped.refused {
                            None => console.info(format!("{line}.")),
                            Some(reason) => {
                                failed = true;
                                console.error(format!(
                                    "{line}; it refused seq {}: {reason}",
                                    shipped.seq + 1
                                ));
                            }
                        }
                    }
                    Err(error) => {
                        failed = true;
                        console.error(format!(
                            "[{chain}] {sink}: couldn't ship: {}",
                            describe(&error)
                        ));
                    }
                }
            }
        }
        Ok(u8::from(failed))
    }
}

/// The sinks a command runs on, the provider's or the one `named`, or the command's exit code
/// when there are none: `0` with a warning when none are set, as nothing failed, and `1` for an
/// unknown name.
pub(super) async fn chosen(
    named: Option<&str>,
    done: &str,
    console: &mut Console,
) -> Result<Vec<Arc<dyn Sink>>, u8> {
    match sinks(named).await {
        Ok(sinks) if sinks.is_empty() => {
            console.warn(format!(
                "No audit sinks are set, so nothing was {done}: add one with AuditChainServiceProvider::new().sink(..)."
            ));
            Err(0)
        }
        Ok(sinks) => Ok(sinks),
        Err(error) => {
            console.error(describe(&error));
            Err(1)
        }
    }
}

/// An error for a command's output: a sink's with its reason, which its message keeps from
/// clients, and the package's others with their hint.
pub(super) fn describe(error: &laravel::Error) -> String {
    match Error::from_laravel(error) {
        Some(sink @ Error::Sink { reason, .. }) => format!("{sink}: {reason}"),
        Some(other) => other.hint(),
        None => error.to_string(),
    }
}

pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<Ship>();
}
