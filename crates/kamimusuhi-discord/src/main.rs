use kamimusuhi_discord::{
    Bridge, Config, Event, LiveBackend, NoticeState, Resident, SlashCommand, SocialGatewayState,
    application_commands,
};
use serenity::{
    async_trait,
    client::{Client, Context, EventHandler},
    http::Http,
    model::{
        application::{Command, Interaction},
        channel::Message,
        gateway::Ready,
        id::{ChannelId, GuildId, MessageId},
    },
};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
struct Handler {
    bridge: Arc<Bridge<LiveBackend>>,
    http: Arc<Http>,
    bot: AtomicU64,
}
#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, ctx: Context, ready: Ready) {
        self.bot.store(ready.user.id.get(), Ordering::Relaxed);
        self.http.set_application_id(ready.application.id);
        ctx.http.set_application_id(ready.application.id);
        if Command::set_global_commands(&ctx.http, application_commands())
            .await
            .is_err()
        {
            eprintln!("Discord global slash command registration failed");
        }
        eprintln!("Discord reply gateway ready");
    }
    async fn message(&self, _: Context, message: Message) {
        let bot = self.bot.load(Ordering::Relaxed);
        if bot != 0 {
            self.bridge.handle(Event::from(message), bot).await;
        }
    }
    async fn interaction_create(&self, _: Context, interaction: Interaction) {
        if let Interaction::Command(command) = interaction {
            self.http.set_application_id(command.application_id);
            self.bridge
                .handle_interaction(SlashCommand::from_interaction(&command))
                .await;
        }
    }
    async fn message_delete(
        &self,
        _: Context,
        channel_id: ChannelId,
        deleted_message_id: MessageId,
        guild_id: Option<GuildId>,
    ) {
        self.bridge
            .handle_message_delete(
                guild_id.map(|g| g.get()),
                channel_id.get(),
                deleted_message_id.get(),
            )
            .await;
    }
    async fn message_delete_bulk(
        &self,
        _: Context,
        channel_id: ChannelId,
        multiple_deleted_messages_ids: Vec<MessageId>,
        guild_id: Option<GuildId>,
    ) {
        let guild = guild_id.map(|g| g.get());
        for message_id in multiple_deleted_messages_ids {
            self.bridge
                .handle_message_delete(guild, channel_id.get(), message_id.get())
                .await;
        }
    }
}
#[tokio::main]
async fn main() {
    let config = Config::from_env().unwrap_or_else(|reason| {
        eprintln!("{reason}");
        std::process::exit(1);
    });
    let token = config.token.clone();
    let intents = config.intents();
    // The notice (channel, operator) pair; both resolve or notices stay off.
    let notify = match (config.notify_channel, config.notify_user) {
        (Some(channel), Some(user)) => Some((channel, user)),
        _ => None,
    };
    let resident = Resident::new("http://127.0.0.1:7860").unwrap_or_else(|_| {
        eprintln!("resident client setup failed");
        std::process::exit(1);
    });
    // Which task notices were already posted (survives restarts).
    let state_dir = std::env::var("STATE_DIRECTORY")
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_owned();
    let notices = NoticeState::load(if state_dir.is_empty() {
        None
    } else {
        Some(PathBuf::from(&state_dir).join("notices.json"))
    });
    let social_state = SocialGatewayState::load(if state_dir.is_empty() {
        None
    } else {
        Some(PathBuf::from(&state_dir).join("social_gateway.json"))
    });
    let http = Arc::new(Http::new(&token));
    let bridge = Bridge::with_state(
        config,
        Arc::new(LiveBackend {
            http: http.clone(),
            resident,
            notify,
        }),
        16,
        notices,
        social_state,
    );
    let mut client = Client::builder(&token, intents)
        .event_handler(Handler {
            bridge: bridge.clone(),
            http,
            bot: AtomicU64::new(0),
        })
        .await
        .unwrap_or_else(|_| {
            eprintln!("Discord client setup failed");
            std::process::exit(1);
        });
    let worker = tokio::spawn(bridge.clone().run());
    let notifier = tokio::spawn(bridge.notice_loop());
    tokio::select! {
        result = client.start() => { if result.is_err() { eprintln!("Discord client stopped"); worker.abort(); notifier.abort(); std::process::exit(1); } },
        _ = tokio::signal::ctrl_c() => { client.shard_manager.shutdown_all().await; }
    }
    worker.abort();
    notifier.abort();
}
