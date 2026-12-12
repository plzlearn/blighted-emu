// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reads the sims' social input of one world from the bus into the chat log. NATS that cannot be
//! reached is tried again; bad messages are logged and skipped. The subscription is a plain one,
//! so the social service still gets every message.

use std::time::Duration;

use nw_bus::social::SocialBatch;
use nw_bus::{Bus, BusError, subject};
use nw_common::time::unix_ms;
use uuid::Uuid;

use crate::chat::{SharedChat, lock};

/// Wait before the bus is tried again.
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// Reads the social input of `world` at `nats_url` into `chat`; tries again after a failure.
/// Runs until the task is dropped.
pub async fn run(nats_url: String, world: Uuid, chat: SharedChat) {
    let mut failures: u32 = 0;
    loop {
        match read(&nats_url, world, &chat).await {
            Ok(()) => tracing::warn!("chat subscription ended"),
            Err(error) if failures == 0 => tracing::warn!(%error, "chat not read; trying again"),
            Err(error) => tracing::debug!(%error, "chat still not read"),
        }
        failures = failures.saturating_add(1);
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

async fn read(nats_url: &str, world: Uuid, chat: &SharedChat) -> Result<(), BusError> {
    let bus = Bus::connect(nats_url).await?;
    let mut batches = bus
        .subscribe::<SocialBatch>(subject::social_input(world))
        .await?;
    bus.flush().await?;
    tracing::info!("reading the chat");
    while let Some(next) = batches.next().await {
        match next {
            Ok(batch) => lock(chat).batch(batch.message, unix_ms()),
            Err(error) => tracing::warn!(%error, "bad social input message"),
        }
    }
    Ok(())
}
