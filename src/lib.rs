use pumpkin_plugin_api::{Context, Plugin, PluginMetadata, register_plugin};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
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

pub fn excess_totems(nick: &str, current_totems: usize) -> usize {
    current_totems.saturating_sub(get_limit_for(nick))
}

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

struct TotemLimiterPlugin;

impl Plugin for TotemLimiterPlugin {
    fn new() -> Self {
        Self
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "totem-limiter".into(),
            version: "0.3.0".into(),
            authors: vec!["TakiroWD".into()],
            description: "Limita a quantidade de totens por jogador no Pumpkin.".into(),
            dependencies: Vec::new(),
            permissions: Vec::new(),
        }
    }

    async fn on_load(&self, _ctx: Context) -> Result<(), String> {
        info!("TotemLimiter carregado.");
        Ok(())
    }
}

register_plugin!(TotemLimiterPlugin);
