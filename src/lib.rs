use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Server,
    command::{
        Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, ConsumedArgs,
        StringType,
    },
    command_wit::Number,
    commands::CommandHandler,
    item::ItemStackExt,
    permission::{Permission, PermissionDefault, PermissionLevel},
    player::Player,
    scheduler,
    text::TextComponent,
};
use tracing::info;

const TOTEM_ID: &str = "minecraft:totem_of_undying";
const CHECK_PERIOD_TICKS: u64 = 10; // a cada 0.5 segundos (20 ticks = 1s)

static TASK_ID: Mutex<Option<u32>> = Mutex::new(None);

struct State {
    default_limit: usize,
    player_overrides: HashMap<String, usize>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(State {
            default_limit: 1,
            player_overrides: HashMap::new(),
        })
    })
}

pub fn set_default_limit(limit: usize) {
    let mut s = state().lock().unwrap();
    s.default_limit = limit;
}

pub fn reset_limits() {
    let mut s = state().lock().unwrap();
    s.default_limit = 1;
    s.player_overrides.clear();
}

pub fn set_player_limit(nick: String, limit: usize) {
    let mut s = state().lock().unwrap();
    s.player_overrides.insert(nick.to_lowercase(), limit);
}

pub fn get_limit_for(nick: &str) -> usize {
    let s = state().lock().unwrap();
    s.player_overrides
        .get(&nick.to_lowercase())
        .copied()
        .unwrap_or(s.default_limit)
}

async fn enforce_player(player: &Player) {
    let name = player.get_name();
    let limit = get_limit_for(&name);

    let player_inv = player.get_inventory();
    let main_inv = player_inv.as_inventory();

    let main_count = main_inv.count_item(TOTEM_ID) as usize;

    let off_hand_stack = player_inv.get_off_hand();
    let off_hand_count = match &off_hand_stack {
        Some(stack) if stack.matches_item(TOTEM_ID).await => stack.get_count().await as usize,
        _ => 0,
    };

    let cursor_stack = player_inv.get_cursor_item();
    let cursor_count = match &cursor_stack {
        Some(stack) if stack.matches_item(TOTEM_ID).await => stack.get_count().await as usize,
        _ => 0,
    };

    let total = main_count + off_hand_count + cursor_count;
    if total <= limit {
        return;
    }

    let mut to_remove = total - limit;
    let mut removed = 0usize;

    // 1) Remove do cursor primeiro (evita burlar segurando no mouse)
    if to_remove > 0 && cursor_count > 0 {
        if let Some(stack) = cursor_stack {
            if cursor_count <= to_remove {
                player_inv.set_cursor_item(None).await;
                removed += cursor_count;
                to_remove -= cursor_count;
            } else {
                let keep = (cursor_count - to_remove) as u8;
                let updated = stack.with_count(keep).await;
                player_inv.set_cursor_item(Some(updated)).await;
                removed += to_remove;
                to_remove = 0;
            }
        }
    }

    // 2) Remove do inventário principal/hotbar (preserva o totem da mão secundária se limite >= 1)
    if to_remove > 0 && main_count > 0 {
        let want = to_remove.min(main_count) as u32;
        let not_removed = main_inv.remove_by_id(TOTEM_ID.to_string(), want).await;
        let actually_removed = want.saturating_sub(not_removed) as usize;
        removed += actually_removed;
        to_remove = to_remove.saturating_sub(actually_removed);
    }

    // 3) Se ainda estiver acima do limite (ex: limite = 0), remove da mão secundária
    if to_remove > 0 && off_hand_count > 0 {
        if let Some(stack) = off_hand_stack {
            if off_hand_count <= to_remove {
                player_inv.set_off_hand(None).await;
                removed += off_hand_count;
            } else {
                let keep = (off_hand_count - to_remove) as u8;
                let updated = stack.with_count(keep).await;
                player_inv.set_off_hand(Some(updated)).await;
                removed += to_remove;
            }
        }
    }

    if removed > 0 {
        player_inv.sync();
        player.send_system_message(
            TextComponent::text(&format!(
                "Limite de totens ({limit}) excedido! {removed} totem(ns) removido(s) do seu inventário."
            )),
            false,
        );
    }
}

async fn enforce_all_players(server: &Server) {
    for player in server.get_all_players() {
        enforce_player(&player).await;
    }
}

fn extract_limit(args: &ConsumedArgs, key: &str) -> Result<usize, CommandError> {
    match args.get_value(key) {
        Arg::Num(Ok(Number::Int32(val))) if val >= 0 => Ok(val as usize),
        Arg::Num(Ok(Number::Int64(val))) if val >= 0 => Ok(val as usize),
        _ => Err(CommandError::CommandFailed(TextComponent::text(
            "Quantidade inválida. Use um número inteiro >= 0.",
        ))),
    }
}

fn extract_string(args: &ConsumedArgs, key: &str) -> Result<String, CommandError> {
    match args.get_value(key) {
        Arg::Simple(s) | Arg::Msg(s) => Ok(s),
        _ => Err(CommandError::CommandFailed(TextComponent::text(
            "Nick inválido.",
        ))),
    }
}

struct HelpExecutor;

impl CommandHandler for HelpExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        _server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        sender.send_message(TextComponent::text(
            "Uso: /totemlimiter <quantidade|res|status> ou /totemlimiter player <nick> <quantidade>",
        ));
        Ok(1)
    }
}

struct ResetExecutor;

impl CommandHandler for ResetExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        reset_limits();
        enforce_all_players(&server).await;
        sender.send_message(TextComponent::text(
            "Limites de totens resetados para o padrão (1).",
        ));
        Ok(1)
    }
}

struct StatusExecutor;

impl CommandHandler for StatusExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        _server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let (default_limit, overrides_count) = {
            let s = state().lock().unwrap();
            (s.default_limit, s.player_overrides.len())
        };
        sender.send_message(TextComponent::text(&format!(
            "Limite padrão atual: {default_limit} totem(ns). Exceções por jogador: {overrides_count}."
        )));
        Ok(1)
    }
}

struct SetDefaultExecutor;

impl CommandHandler for SetDefaultExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let limit = extract_limit(&args, "quantidade")?;
        set_default_limit(limit);
        enforce_all_players(&server).await;
        sender.send_message(TextComponent::text(&format!(
            "Limite padrão de totens definido para {limit}."
        )));
        Ok(1)
    }
}

struct SetPlayerExecutor;

impl CommandHandler for SetPlayerExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let nick = extract_string(&args, "nick")?;
        let limit = extract_limit(&args, "quantidade")?;
        set_player_limit(nick.clone(), limit);
        if let Some(player) = server.get_player_by_name(&nick) {
            enforce_player(&player).await;
        }
        sender.send_message(TextComponent::text(&format!(
            "Limite de {nick} definido para {limit} totem(ns)."
        )));
        Ok(1)
    }
}

struct TotemLimiterPlugin;

impl Plugin for TotemLimiterPlugin {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "totem-limiter".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["TakiroWD".into()],
            description: "Limita a quantidade de totens por jogador no Pumpkin.".into(),
            dependencies: Vec::new(),
            permissions: Vec::new(),
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        context.register_permission(&Permission {
            node: "totem-limiter:command".to_string(),
            description: "Permite gerenciar o limite de totens".to_string(),
            default: PermissionDefault::Op(PermissionLevel::Two),
            children: Vec::new(),
        })?;

        let command = Command::new(
            &["totemlimiter".to_string()],
            "Gerencia o limite de totens por jogador.",
        )
        .execute(HelpExecutor)
        .then(CommandNode::literal("res").execute(ResetExecutor))
        .then(CommandNode::literal("status").execute(StatusExecutor))
        .then(
            CommandNode::argument("quantidade", &ArgumentType::Integer((Some(0), None)))
                .execute(SetDefaultExecutor),
        )
        .then(
            CommandNode::literal("player").then(
                CommandNode::argument("nick", &ArgumentType::String(StringType::SingleWord)).then(
                    CommandNode::argument("quantidade", &ArgumentType::Integer((Some(0), None)))
                        .execute(SetPlayerExecutor),
                ),
            ),
        );

        context
            .register_command(command, "totem-limiter:command".to_string())
            .await;

        let task_id = scheduler::schedule_repeating_task(
            CHECK_PERIOD_TICKS,
            CHECK_PERIOD_TICKS,
            |server| async move {
                enforce_all_players(&server).await;
            },
        );
        *TASK_ID.lock().unwrap() = Some(task_id);

        info!("TotemLimiter carregado.");
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        if let Some(task_id) = TASK_ID.lock().unwrap().take() {
            scheduler::cancel_task(task_id);
        }
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(TotemLimiterPlugin);
