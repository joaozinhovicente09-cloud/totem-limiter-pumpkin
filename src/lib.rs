use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Server,
    command::{Command, CommandError, CommandNode, CommandSender, ConsumedArgs},
    commands::CommandHandler,
    permission::{Permission, PermissionDefault, PermissionLevel},
    text::TextComponent,
};
use tracing::info;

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

#[allow(dead_code)]
pub fn set_default_limit(limit: usize) {
    let mut s = state().lock().unwrap();
    s.default_limit = limit;
}

pub fn reset_limits() {
    let mut s = state().lock().unwrap();
    s.default_limit = 1;
    s.player_overrides.clear();
}

#[allow(dead_code)]
pub fn set_player_limit(nick: String, limit: usize) {
    let mut s = state().lock().unwrap();
    s.player_overrides.insert(nick.to_lowercase(), limit);
}

#[allow(dead_code)]
pub fn get_limit_for(nick: &str) -> usize {
    let s = state().lock().unwrap();
    s.player_overrides
        .get(&nick.to_lowercase())
        .copied()
        .unwrap_or(s.default_limit)
}

#[allow(dead_code)]
pub fn excess_totems(nick: &str, current_totems: usize) -> usize {
    current_totems.saturating_sub(get_limit_for(nick))
}

#[allow(dead_code)]
pub fn handle_op_command(is_op: bool, args: &[&str]) -> Result<String, &'static str> {
    if !is_op {
        return Err("Apenas OPs podem usar /totemlimiter.");
    }

    match args {
        ["res"] => {
            reset_limits();
            Ok("Limites de totens resetados para o padrão.".to_string())
        }
        [qty] => {
            let limit: usize = qty.parse().map_err(|_| "Quantidade inválida.")?;
            set_default_limit(limit);
            Ok(format!("Limite padrão de totens definido para {limit}."))
        }
        [nick, qty] => {
            let limit: usize = qty.parse().map_err(|_| "Quantidade inválida.")?;
            set_player_limit((*nick).to_string(), limit);
            Ok(format!("Limite de {nick} definido para {limit} totens."))
        }
        _ => Err("Uso: /totemlimiter <quantidade|res> ou /totemlimiter <nick> <quantidade>"),
    }
}

struct ResetExecutor;

impl CommandHandler for ResetExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        _server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        reset_limits();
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
        .then(CommandNode::literal("res").execute(ResetExecutor))
        .then(CommandNode::literal("status").execute(StatusExecutor));

        context
            .register_command(command, "totem-limiter:command".to_string())
            .await;

        info!("TotemLimiter carregado.");
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(TotemLimiterPlugin);
