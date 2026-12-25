//! `audit:sink-setup`, run once when a sink is added, and again after the package changes it.

use laravel::console::{Console, clap};
use laravel::container::Registrar;

use super::describe;
use super::ship::chosen;

/// Prepare each audit sink, such as Elastic's index template and lifecycle policy. Safe to run
/// again. Exits 1 when a sink couldn't be set up.
#[derive(clap::Parser)]
#[command(name = "audit:sink-setup")]
pub(crate) struct SinkSetup {
    /// One sink, by its name
    #[arg(long)]
    sink: Option<String>,
}

#[laravel::console::command]
impl SinkSetup {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let sinks = match chosen(self.sink.as_deref(), "set up", console).await {
            Ok(sinks) => sinks,
            Err(code) => return Ok(code),
        };
        let mut failed = false;
        for sink in sinks {
            match sink.setup().await {
                Ok(()) => console.info(format!("{}: set up.", sink.name())),
                Err(error) => {
                    failed = true;
                    console.error(format!(
                        "{}: couldn't be set up: {}",
                        sink.name(),
                        describe(&error)
                    ));
                }
            }
        }
        Ok(u8::from(failed))
    }
}

pub(crate) fn register(app: &mut Registrar) {
    app.commands().add::<SinkSetup>();
}
