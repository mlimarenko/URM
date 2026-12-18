//! Event-driven Postgres `LISTEN/NOTIFY` + in-process broadcast hubs for
//! worker task dispatch and public run-event SSE streams.

use std::{sync::Arc, time::Duration};

use sqlx::postgres::PgListener;
use tokio::sync::broadcast;
use tracing::{debug, warn};
use uuid::Uuid;

pub(crate) const DISPATCH_CHANNEL: &str = "urm_dispatch_wakeup";
pub(crate) const RUN_EVENTS_CHANNEL: &str = "urm_run_events";

pub(crate) const TOPIC_TEMPLATE_RUNS: &str = "template_runs";
pub(crate) const TOPIC_CANCELS: &str = "cancels";
pub(crate) const TOPIC_DECISIONS: &str = "decisions";
pub(crate) const TOPIC_FORMS: &str = "forms";
pub(crate) const TOPIC_RESOURCE_READS: &str = "resource_reads";
pub(crate) const TOPIC_RESOURCE_OPERATIONS: &str = "resource_operations";
pub(crate) const TOPIC_SYNC_REQUESTS: &str = "sync_requests";
pub(crate) const TOPIC_PEOPLE_CREATE: &str = "people_create";
pub(crate) const TOPIC_OFFBOARDING: &str = "offboarding";
pub(crate) const TOPIC_TEMPLATE_SCHEDULES: &str = "template_schedules";
pub(crate) const TOPIC_ALL: &str = "all";

const CHANNEL_CAPACITY: usize = 256;
const RECONNECT_DELAY: Duration = Duration::from_secs(2);

/// Shared broadcast hub for worker dispatch topics and run-event updates.
#[derive(Clone, Debug)]
pub struct WakeupHub {
    dispatch_tx: broadcast::Sender<String>,
    run_tx: broadcast::Sender<Uuid>,
}

impl Default for WakeupHub {
    fn default() -> Self {
        Self::new()
    }
}

impl WakeupHub {
    /// Creates an isolated in-process hub.
    #[must_use]
    pub fn new() -> Self {
        let (dispatch_tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        let (run_tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self { dispatch_tx, run_tx }
    }

    /// Publishes a worker dispatch topic locally (best-effort; full receivers drop).
    pub fn publish_dispatch(&self, topic: &str) {
        let _ = self.dispatch_tx.send(topic.to_owned());
    }

    /// Publishes a run-event update locally for SSE viewers.
    pub fn publish_run(&self, run_id: Uuid) {
        let _ = self.run_tx.send(run_id);
    }

    /// Subscribes to worker dispatch wakeup topics.
    #[must_use]
    pub fn subscribe_dispatch(&self) -> broadcast::Receiver<String> {
        self.dispatch_tx.subscribe()
    }

    /// Subscribes to run update notifications.
    #[must_use]
    pub fn subscribe_runs(&self) -> broadcast::Receiver<Uuid> {
        self.run_tx.subscribe()
    }
}

/// Emits a transaction-bound Postgres `NOTIFY` for worker dispatch.
pub(crate) async fn notify_dispatch(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    topic: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_notify($1, $2)")
        .bind(DISPATCH_CHANNEL)
        .bind(topic)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Emits a transaction-bound Postgres `NOTIFY` for public run-event streams.
pub(crate) async fn notify_run(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_notify($1, $2)")
        .bind(RUN_EVENTS_CHANNEL)
        .bind(run_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Spawns a background Postgres `LISTEN` loop feeding `hub`.
#[must_use]
pub fn spawn_pg_listener(database_url: String, hub: Arc<WakeupHub>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match run_listener(&database_url, &hub).await {
                Ok(()) => break,
                Err(error) => {
                    warn!(%error, "postgres wakeup listener disconnected; reconnecting");
                    tokio::time::sleep(RECONNECT_DELAY).await;
                    hub.publish_dispatch(TOPIC_ALL);
                }
            }
        }
    })
}

async fn run_listener(database_url: &str, hub: &WakeupHub) -> Result<(), sqlx::Error> {
    let mut listener = PgListener::connect(database_url).await?;
    listener.listen(DISPATCH_CHANNEL).await?;
    listener.listen(RUN_EVENTS_CHANNEL).await?;
    debug!("postgres wakeup listener connected");
    hub.publish_dispatch(TOPIC_ALL);
    loop {
        let notification = listener.recv().await?;
        match notification.channel() {
            DISPATCH_CHANNEL => {
                let topic = notification.payload().trim();
                hub.publish_dispatch(if topic.is_empty() { TOPIC_ALL } else { topic });
            }
            RUN_EVENTS_CHANNEL => {
                if let Ok(run_id) = notification.payload().trim().parse::<Uuid>() {
                    hub.publish_run(run_id);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{TOPIC_ALL, TOPIC_DECISIONS, WakeupHub};

    #[tokio::test]
    async fn dispatch_and_run_channels_deliver_published_events() {
        let hub = WakeupHub::new();
        let mut dispatch_rx = hub.subscribe_dispatch();
        let mut run_rx = hub.subscribe_runs();
        let run_id = Uuid::new_v4();

        hub.publish_dispatch(TOPIC_DECISIONS);
        hub.publish_dispatch(TOPIC_ALL);
        hub.publish_run(run_id);

        assert_eq!(dispatch_rx.recv().await.expect("dispatch"), TOPIC_DECISIONS);
        assert_eq!(dispatch_rx.recv().await.expect("dispatch"), TOPIC_ALL);
        assert_eq!(run_rx.recv().await.expect("run"), run_id);
    }
}
