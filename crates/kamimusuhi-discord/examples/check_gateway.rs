//! Read-only live probe: authenticate, receive READY, and disconnect.
//! Uses the normal DISCORD_* environment; never runs the dialogue bridge.
use kamimusuhi_discord::Config;
use serenity::{
    async_trait,
    client::{Client, Context, EventHandler},
    model::gateway::Ready,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

struct Probe {
    guild: Option<u64>,
    ready: Arc<AtomicBool>,
    received: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl EventHandler for Probe {
    async fn ready(&self, _: Context, event: Ready) {
        let ok = match self.guild {
            Some(guild_id) => event.guilds.iter().any(|guild| guild.id.get() == guild_id),
            None => event.application.id.get() > 0,
        };
        self.ready.store(ok, Ordering::SeqCst);
        self.received.notify_one();
    }
}

#[tokio::main]
async fn main() {
    let config = Config::from_env().unwrap_or_else(|reason| {
        eprintln!("{reason}");
        std::process::exit(1);
    });
    let ready = Arc::new(AtomicBool::new(false));
    let received = Arc::new(tokio::sync::Notify::new());
    let mut client = Client::builder(&config.token, config.intents())
        .event_handler(Probe {
            guild: config.guild,
            ready: ready.clone(),
            received: received.clone(),
        })
        .await
        .unwrap_or_else(|_| {
            eprintln!("gateway probe setup failed");
            std::process::exit(1);
        });
    let shards = client.shard_manager.clone();
    tokio::select! {
        _ = client.start() => {},
        _ = received.notified() => {},
        _ = tokio::time::sleep(Duration::from_secs(30)) => {},
    }
    shards.shutdown_all().await;
    if !ready.load(Ordering::SeqCst) {
        if config.guild.is_some() {
            eprintln!("gateway probe failed: READY for the configured guild was not confirmed");
        } else {
            eprintln!("gateway probe failed: READY for user-app mode was not confirmed");
        }
        std::process::exit(1);
    }
    if config.guild.is_some() {
        println!("Gateway READY and configured guild membership: PASS (no messages sent)");
    } else {
        println!("Gateway READY (user-app mode): PASS (no messages sent)");
    }
}
