use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use pumpkin_plugin_api::{
    Context, ItemStack, PersistentDataHolder, Plugin, PluginMetadata, Server,
    command::{
        Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, ConsumedArgs,
        StringType,
    },
    command_wit::Number,
    commands::CommandHandler,
    common::{GameMode, Hand, RgbColor},
    events::{
        EventHandler, EventPriority, EventRef, InventoryClickEvent, InventoryCloseEvent,
        PlayerJoinEvent, PlayerSwapHandsEvent, WorldLoadEvent,
    },
    particles::Particle,
    permission::{Permission, PermissionDefault, PermissionLevel},
    player::Player,
    scheduler,
    text::{NamedColor, TextComponent},
    wit::pumpkin::plugin::sounds::SoundCategory,
};
use serde::{Deserialize, Serialize};
use tracing::info;

const DEFAULT_CHECK_PERIOD_TICKS: u64 = 10; // a cada 0.5 segundos (20 ticks = 1s)
const NOTIFY_COOLDOWN_TICKS: i32 = 20; // 1 segundo anti-spam
const DATA_NAMESPACE: &str = "totem-limiter";
const DATA_KEY: &str = "config";

// Paleta Tema Pumpkin
const PUMPKIN_ORANGE: RgbColor = RgbColor { r: 255, g: 117, b: 24 };
const PUMPKIN_AMBER: RgbColor = RgbColor { r: 255, g: 168, b: 52 };
const PUMPKIN_PEACH: RgbColor = RgbColor { r: 255, g: 210, b: 140 };

static TASK_ID: Mutex<Option<u32>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExcessMode {
    Remove,
    Drop,
}

impl Default for ExcessMode {
    fn default() -> Self {
        Self::Remove
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct PluginConfig {
    enabled: bool,
    default_limit: usize,
    player_overrides: HashMap<String, usize>,
    mode: ExcessMode,
    creative_bypass: bool,
    fx_enabled: bool,
    check_period_ticks: u64,
}

impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_limit: 1,
            player_overrides: HashMap::new(),
            mode: ExcessMode::Remove,
            creative_bypass: false,
            fx_enabled: true,
            check_period_ticks: DEFAULT_CHECK_PERIOD_TICKS,
        }
    }
}

struct RuntimeState {
    config: PluginConfig,
    config_loaded: bool,
    last_notify_tick: HashMap<String, i32>,
    total_removed: u64,
}

fn state() -> &'static Mutex<RuntimeState> {
    static STATE: OnceLock<Mutex<RuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(RuntimeState {
            config: PluginConfig::default(),
            config_loaded: false,
            last_notify_tick: HashMap::new(),
            total_removed: 0,
        })
    })
}

fn pending_checks() -> &'static Mutex<HashSet<String>> {
    static PENDING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(HashSet::new()))
}

async fn load_config_if_needed<H: PersistentDataHolder>(holder: &H) {
    if state().lock().unwrap().config_loaded {
        return;
    }

    let raw_opt = holder.get_string(DATA_NAMESPACE, DATA_KEY).await;

    let new_period = {
        let mut st = state().lock().unwrap();
        if st.config_loaded {
            return;
        }
        st.config_loaded = true;
        if let Some(raw) = raw_opt {
            if let Ok(mut cfg) = serde_json::from_str::<PluginConfig>(&raw) {
                cfg.check_period_ticks = cfg.check_period_ticks.clamp(2, 200);
                let period = cfg.check_period_ticks;
                st.config = cfg;
                Some(period)
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some(period) = new_period {
        if period != DEFAULT_CHECK_PERIOD_TICKS {
            reschedule_task(period);
        }
    }
}

async fn save_config_to_server(server: &Server) {
    let cfg = {
        let mut st = state().lock().unwrap();
        st.config_loaded = true;
        st.config.clone()
    };

    let Ok(json) = serde_json::to_string(&cfg) else {
        return;
    };

    let worlds = server.get_all_worlds();
    if let Some(world) = worlds.first() {
        world.set_string(DATA_NAMESPACE, DATA_KEY, &json).await;
    }
}

fn is_enabled() -> bool {
    state().lock().unwrap().config.enabled
}

fn get_limit_info(nick: &str) -> (usize, bool) {
    let st = state().lock().unwrap();
    if let Some(&custom) = st.config.player_overrides.get(&nick.to_lowercase()) {
        (custom, true)
    } else {
        (st.config.default_limit, false)
    }
}

// ==========================================
// HELPERS VISUAIS (TEMA ABÓBORA / LARANJA)
// ==========================================

fn tc_orange(s: &str) -> TextComponent {
    TextComponent::text(s).color_rgb(PUMPKIN_ORANGE)
}

fn tc_amber(s: &str) -> TextComponent {
    TextComponent::text(s).color_rgb(PUMPKIN_AMBER)
}

fn tc_peach(s: &str) -> TextComponent {
    TextComponent::text(s).color_rgb(PUMPKIN_PEACH)
}

fn tc_gold_bold(s: &str) -> TextComponent {
    TextComponent::text(s).color_named(NamedColor::Gold).bold(true)
}

fn tc_green(s: &str) -> TextComponent {
    TextComponent::text(s).color_named(NamedColor::Green)
}

fn tc_red(s: &str) -> TextComponent {
    TextComponent::text(s).color_named(NamedColor::Red)
}

fn tc_gray(s: &str) -> TextComponent {
    TextComponent::text(s).color_named(NamedColor::Gray)
}

fn tc_prefix() -> TextComponent {
    TextComponent::text("")
        .add_child(tc_orange("🎃 "))
        .add_child(tc_amber("[TotemLimiter] ").bold(true))
}

fn msg_info(parts: Vec<TextComponent>) -> TextComponent {
    let mut root = tc_prefix();
    for p in parts {
        root = root.add_child(p);
    }
    root
}

fn help_line(cmd: &str, desc: &str) -> TextComponent {
    TextComponent::text("")
        .add_child(tc_orange("  🎃 "))
        .add_child(tc_amber(cmd).bold(true))
        .add_child(tc_gray(" — "))
        .add_child(tc_peach(desc))
}

// ==========================================
// LÓGICA DE DETECÇÃO E REMOÇÃO DE TOTENS
// ==========================================

async fn is_totem(stack: &ItemStack) -> bool {
    let key = stack.get_registry_key().await;
    let clean = key.strip_prefix("minecraft:").unwrap_or(&key);
    clean.eq_ignore_ascii_case("totem_of_undying")
}

#[derive(Default)]
struct EnforceReport {
    limit: usize,
    is_override: bool,
    main_count: usize,
    off_hand_count: usize,
    cursor_count: usize,
    removed: usize,
    mode: ExcessMode,
    bypassed: bool,
}

impl EnforceReport {
    fn total_before(&self) -> usize {
        self.main_count + self.off_hand_count + self.cursor_count
    }
}

async fn enforce_player(
    player: &Player,
    server: Option<&Server>,
    bypass_cooldown: bool,
) -> EnforceReport {
    let (enabled, mode, creative_bypass, fx_enabled) = {
        let st = state().lock().unwrap();
        (
            st.config.enabled,
            st.config.mode,
            st.config.creative_bypass,
            st.config.fx_enabled,
        )
    };

    let name = player.get_name();
    let (limit, is_override) = get_limit_info(&name);

    let mut report = EnforceReport {
        limit,
        is_override,
        mode,
        ..Default::default()
    };

    if !enabled {
        return report;
    }

    if creative_bypass && matches!(player.get_gamemode(), GameMode::Creative | GameMode::Spectator)
    {
        report.bypassed = true;
        return report;
    }

    if player
        .has_permission("totem-limiter:bypass".to_string())
        .await
    {
        report.bypassed = true;
        return report;
    }

    let player_inv = player.get_inventory();

    // 1) Lê inventário principal + hotbar (36 slots)
    let mut storage = player_inv.get_storage_contents();
    let used_fallback_slots = storage.is_empty();
    if used_fallback_slots {
        storage = (0u8..36u8).map(|i| player.get_inventory_item(i)).collect();
    }

    let mut totem_slots: Vec<(usize, usize)> = Vec::new();
    for (idx, slot_opt) in storage.iter().enumerate() {
        if let Some(stack) = slot_opt {
            if is_totem(stack).await {
                let cnt = stack.get_count().await as usize;
                if cnt > 0 {
                    report.main_count += cnt;
                    totem_slots.push((idx, cnt));
                }
            }
        }
    }

    // 2) Lê off-hand
    let off_hand_stack = player_inv.get_off_hand();
    if let Some(stack) = &off_hand_stack {
        if is_totem(stack).await {
            report.off_hand_count = stack.get_count().await as usize;
        }
    }

    // 3) Lê cursor (mouse)
    let cursor_stack = player_inv.get_cursor_item();
    if let Some(stack) = &cursor_stack {
        if is_totem(stack).await {
            report.cursor_count = stack.get_count().await as usize;
        }
    }

    let total = report.total_before();
    if total <= limit {
        return report;
    }

    let mut to_remove = total - limit;
    let mut removed = 0usize;
    let mut drops: Vec<ItemStack> = Vec::new();

    // A) Remove do cursor primeiro
    if to_remove > 0 && report.cursor_count > 0 {
        if let Some(stack) = cursor_stack {
            if report.cursor_count <= to_remove {
                if mode == ExcessMode::Drop {
                    drops.push(stack);
                }
                player_inv.set_cursor_item(None).await;
                removed += report.cursor_count;
                to_remove -= report.cursor_count;
            } else {
                let remove_now = to_remove;
                let keep = (report.cursor_count - remove_now) as u8;
                if mode == ExcessMode::Drop {
                    drops.push(stack.with_count(remove_now as u8).await);
                }
                let updated = stack.with_count(keep).await;
                player_inv.set_cursor_item(Some(updated)).await;
                removed += remove_now;
                to_remove = 0;
            }
        }
    }

    // B) Remove dos slots principais/hotbar de trás para frente (preserva hotbar 0..8)
    let mut cleared_indices: Vec<usize> = Vec::new();
    let mut reduced_indices: Vec<(usize, u8)> = Vec::new();

    for (idx, slot_cnt) in totem_slots.into_iter().rev() {
        if to_remove == 0 {
            break;
        }
        let Some(stack) = storage[idx].take() else {
            continue;
        };

        if slot_cnt <= to_remove {
            if mode == ExcessMode::Drop {
                drops.push(stack);
            }
            storage[idx] = None;
            cleared_indices.push(idx);
            removed += slot_cnt;
            to_remove -= slot_cnt;
        } else {
            let remove_now = to_remove;
            let keep = (slot_cnt - remove_now) as u8;
            if mode == ExcessMode::Drop {
                drops.push(stack.with_count(remove_now as u8).await);
            }
            let updated = stack.with_count(keep).await;
            storage[idx] = Some(updated);
            reduced_indices.push((idx, keep));
            removed += remove_now;
            to_remove = 0;
        }
    }

    if !cleared_indices.is_empty() || !reduced_indices.is_empty() {
        if !used_fallback_slots {
            player_inv.set_storage_contents(storage).await;
        }
        for idx in cleared_indices {
            if let Some(left) = player.get_inventory_item(idx as u8) {
                if is_totem(&left).await {
                    player.set_inventory_item(idx as u8, None).await;
                }
            }
        }
        for (idx, keep) in reduced_indices {
            if let Some(left) = player.get_inventory_item(idx as u8) {
                if is_totem(&left).await && left.get_count().await > keep {
                    let updated = left.with_count(keep).await;
                    player.set_inventory_item(idx as u8, Some(updated)).await;
                }
            }
        }
    }

    // C) Se ainda exceder o limite (ex: limite = 0), remove da off-hand
    if to_remove > 0 && report.off_hand_count > 0 {
        if let Some(stack) = off_hand_stack {
            if report.off_hand_count <= to_remove {
                if mode == ExcessMode::Drop {
                    drops.push(stack);
                }
                player_inv.set_off_hand(None).await;
                if let Some(left) = player_inv.get_off_hand() {
                    if is_totem(&left).await {
                        player.set_item_in_hand(Hand::Left, None).await;
                    }
                }
                removed += report.off_hand_count;
            } else {
                let remove_now = to_remove;
                let keep = (report.off_hand_count - remove_now) as u8;
                if mode == ExcessMode::Drop {
                    drops.push(stack.with_count(remove_now as u8).await);
                }
                let updated = stack.with_count(keep).await;
                player_inv.set_off_hand(Some(updated)).await;
                removed += remove_now;
            }
        }
    }

    if removed > 0 {
        player_inv.sync();

        for drop_stack in drops {
            player.drop_item(drop_stack).await;
        }

        let current_tick = server.map(|s| s.get_tick_info().tick_count).unwrap_or(0);
        let should_notify = {
            let mut st = state().lock().unwrap();
            st.total_removed += removed as u64;
            let key = name.to_lowercase();
            let last = st.last_notify_tick.get(&key).copied();
            let ok = bypass_cooldown
                || last.is_none_or(|prev| current_tick.wrapping_sub(prev) >= NOTIFY_COOLDOWN_TICKS);
            if ok {
                st.last_notify_tick.insert(key, current_tick);
            }
            ok
        };

        if should_notify {
            let verb = if mode == ExcessMode::Drop {
                "dropado(s)"
            } else {
                "removido(s)"
            };
            let alert = TextComponent::text("")
                .add_child(tc_orange("🎃 "))
                .add_child(tc_amber("Limite de "))
                .add_child(tc_gold_bold(&format!("{limit}")))
                .add_child(tc_amber(" totem(ns) atingido! "))
                .add_child(tc_red(&format!("{removed} {verb}")).bold(true));

            player.send_system_message(alert, true);

            if fx_enabled {
                player.play_custom_sound(
                    "minecraft:block.note_block.pling",
                    SoundCategory::Players,
                    0.5,
                    0.65,
                );
                player.spawn_particles(
                    Particle::TotemOfUndying,
                    player.get_position(),
                    14,
                    (0.35, 0.9, 0.35),
                    0.12,
                );
            }
        }
    }

    report.removed = removed;
    report
}

async fn enforce_all_players(server: &Server, bypass_cooldown: bool) {
    if !state().lock().unwrap().config_loaded {
        let worlds = server.get_all_worlds();
        if let Some(world) = worlds.first() {
            load_config_if_needed(world).await;
        }
    }

    if !is_enabled() || server.get_player_count() == 0 {
        return;
    }
    for player in server.get_all_players() {
        enforce_player(&player, Some(server), bypass_cooldown).await;
    }
}

fn schedule_player_check_next_tick(player_name: String) {
    if !is_enabled() {
        return;
    }
    let key = player_name.to_lowercase();
    {
        let mut pending = pending_checks().lock().unwrap();
        if !pending.insert(key.clone()) {
            return;
        }
    }
    scheduler::schedule_delayed_task(1, move |server| async move {
        {
            pending_checks().lock().unwrap().remove(&key);
        }
        if let Some(player) = server.get_player_by_name(&player_name) {
            enforce_player(&player, Some(&server), false).await;
        }
    });
}

fn reschedule_task(period_ticks: u64) {
    let mut guard = TASK_ID.lock().unwrap();
    if let Some(old_id) = guard.take() {
        scheduler::cancel_task(old_id);
    }
    let new_id = scheduler::schedule_repeating_task(
        period_ticks,
        period_ticks,
        |server| async move {
            enforce_all_players(&server, false).await;
        },
    );
    *guard = Some(new_id);
}

// ==========================================
// EVENT HANDLERS
// ==========================================

struct WorldLoadHandler;
impl EventHandler<WorldLoadEvent> for WorldLoadHandler {
    async fn handle(&self, _server: Server, event: EventRef<'_, WorldLoadEvent>) {
        if let Ok(ev) = event.get() {
            load_config_if_needed(&ev.target_world).await;
        }
    }
}

struct JoinHandler;
impl EventHandler<PlayerJoinEvent> for JoinHandler {
    async fn handle(&self, server: Server, event: EventRef<'_, PlayerJoinEvent>) {
        if !is_enabled() {
            return;
        }
        if let Ok(ev) = event.get() {
            enforce_player(&ev.player, Some(&server), false).await;
        }
    }
}

struct InventoryCloseHandler;
impl EventHandler<InventoryCloseEvent> for InventoryCloseHandler {
    async fn handle(&self, server: Server, event: EventRef<'_, InventoryCloseEvent>) {
        if !is_enabled() {
            return;
        }
        if let Ok(ev) = event.get() {
            enforce_player(&ev.player, Some(&server), false).await;
        }
    }
}

struct InventoryClickHandler;
impl EventHandler<InventoryClickEvent> for InventoryClickHandler {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryClickEvent>) {
        if !is_enabled() {
            return;
        }
        if let Ok(ev) = event.get() {
            schedule_player_check_next_tick(ev.player.get_name());
        }
    }
}

struct SwapHandsHandler;
impl EventHandler<PlayerSwapHandsEvent> for SwapHandsHandler {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerSwapHandsEvent>) {
        if !is_enabled() {
            return;
        }
        if let Ok(ev) = event.get() {
            schedule_player_check_next_tick(ev.player.get_name());
        }
    }
}

// ==========================================
// EXTRAÇÃO DE ARGUMENTOS E COMANDOS
// ==========================================

fn extract_int(args: &ConsumedArgs, key: &str, min: i64, max: i64) -> Result<usize, CommandError> {
    match args.get_value(key) {
        Arg::Num(Ok(Number::Int32(val))) if (val as i64) >= min && (val as i64) <= max => {
            Ok(val as usize)
        }
        Arg::Num(Ok(Number::Int64(val))) if val >= min && val <= max => Ok(val as usize),
        _ => Err(CommandError::CommandFailed(msg_info(vec![tc_red(
            &format!("Valor inválido. Use um número inteiro entre {min} e {max}."),
        )]))),
    }
}

fn extract_string(args: &ConsumedArgs, key: &str) -> Result<String, CommandError> {
    match args.get_value(key) {
        Arg::Simple(s) | Arg::Msg(s) => Ok(s),
        _ => Err(CommandError::CommandFailed(msg_info(vec![tc_red(
            "Nick inválido.",
        )]))),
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
        let header = TextComponent::text("")
            .add_child(tc_orange("🎃 ━━━ "))
            .add_child(tc_gold_bold("[ TotemLimiter ]"))
            .add_child(tc_orange(" ━━━ 🎃"));
        sender.send_message(header);
        sender.send_message(help_line("/tl <qtd>", "Define o limite padrão global"));
        sender.send_message(help_line(
            "/tl player <nick> <qtd|clear>",
            "Define ou remove exceção individual",
        ));
        sender.send_message(help_line("/tl check [nick]", "Inspeciona e limpa totens agora"));
        sender.send_message(help_line("/tl status", "Painel completo e exceções"));
        sender.send_message(help_line("/tl res", "Reseta limites para o padrão (1)"));
        sender.send_message(help_line(
            "/tl mode <remove|drop>",
            "Apaga ou dropa totens excedentes",
        ));
        sender.send_message(help_line(
            "/tl creative <on|off>",
            "Bypass para modo Criativo",
        ));
        sender.send_message(help_line("/tl fx <on|off>", "Partículas e som ao limitar"));
        sender.send_message(help_line(
            "/tl interval <2..200>",
            "Ticks entre checagens automáticas",
        ));
        sender.send_message(help_line("/tl toggle", "Liga ou pausa o limitador"));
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
        let limit = extract_int(&args, "quantidade", 0, 2304)?;
        {
            let mut st = state().lock().unwrap();
            st.config.default_limit = limit;
        }
        save_config_to_server(&server).await;
        enforce_all_players(&server, true).await;

        sender.send_message(msg_info(vec![
            tc_green("✔ "),
            tc_peach("Limite padrão definido para "),
            tc_gold_bold(&format!("{limit}")),
            tc_peach(" totem(ns)."),
        ]));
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
        {
            let mut st = state().lock().unwrap();
            st.config.default_limit = 1;
            st.config.player_overrides.clear();
        }
        save_config_to_server(&server).await;
        enforce_all_players(&server, true).await;

        sender.send_message(msg_info(vec![
            tc_green("✔ "),
            tc_peach("Limites resetados para o padrão ("),
            tc_gold_bold("1"),
            tc_peach(") e exceções limpas."),
        ]));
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
        let (cfg, total_removed) = {
            let st = state().lock().unwrap();
            (st.config.clone(), st.total_removed)
        };

        let status_badge = if cfg.enabled {
            tc_green("ATIVO ✔").bold(true)
        } else {
            tc_red("PAUSADO ✖").bold(true)
        };
        let mode_label = match cfg.mode {
            ExcessMode::Remove => "Remover",
            ExcessMode::Drop => "Dropar",
        };

        sender.send_message(
            TextComponent::text("")
                .add_child(tc_orange("🎃 ━━━ "))
                .add_child(tc_gold_bold("Status TotemLimiter"))
                .add_child(tc_orange(" ━━━ 🎃")),
        );
        sender.send_message(msg_info(vec![tc_gray("Estado: "), status_badge]));
        sender.send_message(msg_info(vec![
            tc_gray("Limite padrão: "),
            tc_gold_bold(&format!("{} totem(ns)", cfg.default_limit)),
            tc_gray(" | Modo: "),
            tc_amber(mode_label),
        ]));
        sender.send_message(msg_info(vec![
            tc_gray("Bypass Criativo: "),
            tc_amber(if cfg.creative_bypass { "Sim" } else { "Não" }),
            tc_gray(" | Efeitos FX: "),
            tc_amber(if cfg.fx_enabled { "Sim" } else { "Não" }),
            tc_gray(" | Intervalo: "),
            tc_amber(&format!("{}t", cfg.check_period_ticks)),
        ]));
        sender.send_message(msg_info(vec![
            tc_gray("Total de totens barrados: "),
            tc_orange(&format!("{total_removed}")).bold(true),
        ]));

        if cfg.player_overrides.is_empty() {
            sender.send_message(msg_info(vec![tc_gray("Exceções individuais: nenhuma.")]));
        } else {
            let list_str = cfg
                .player_overrides
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ");
            sender.send_message(msg_info(vec![
                tc_gray("Exceções: "),
                tc_peach(&list_str),
            ]));
        }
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
        let limit = extract_int(&args, "quantidade", 0, 2304)?;
        {
            let mut st = state().lock().unwrap();
            st.config
                .player_overrides
                .insert(nick.to_lowercase(), limit);
        }
        save_config_to_server(&server).await;
        if let Some(player) = server.get_player_by_name(&nick) {
            enforce_player(&player, Some(&server), true).await;
        }

        sender.send_message(msg_info(vec![
            tc_green("✔ "),
            tc_peach("Limite de "),
            tc_amber(&nick).bold(true),
            tc_peach(" definido para "),
            tc_gold_bold(&format!("{limit}")),
            tc_peach(" totem(ns)."),
        ]));
        Ok(1)
    }
}

struct ClearPlayerExecutor;
impl CommandHandler for ClearPlayerExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let nick = extract_string(&args, "nick")?;
        let removed_entry = {
            let mut st = state().lock().unwrap();
            st.config
                .player_overrides
                .remove(&nick.to_lowercase())
                .is_some()
        };
        save_config_to_server(&server).await;
        if let Some(player) = server.get_player_by_name(&nick) {
            enforce_player(&player, Some(&server), true).await;
        }

        if removed_entry {
            sender.send_message(msg_info(vec![
                tc_green("✔ "),
                tc_peach("Exceção de "),
                tc_amber(&nick).bold(true),
                tc_peach(" removida (voltou ao padrão)."),
            ]));
        } else {
            sender.send_message(msg_info(vec![
                tc_amber("⚠ "),
                tc_gray(&format!("{nick} não tinha exceção configurada.")),
            ]));
        }
        Ok(1)
    }
}

async fn send_check_report(sender: &CommandSender, target: &Player, server: &Server) {
    let name = target.get_name();
    let r = enforce_player(target, Some(server), true).await;
    let origin = if r.is_override {
        "Exceção"
    } else {
        "Padrão"
    };

    sender.send_message(msg_info(vec![
        tc_amber(&name).bold(true),
        tc_gray(" — Limite: "),
        tc_gold_bold(&format!("{} ({origin})", r.limit)),
        if r.bypassed {
            tc_green(" [BYPASS]")
        } else {
            tc_gray("")
        },
    ]));
    sender.send_message(msg_info(vec![
        tc_gray("Inventário: "),
        tc_peach(&format!("{}", r.main_count)),
        tc_gray(" | Off-hand: "),
        tc_peach(&format!("{}", r.off_hand_count)),
        tc_gray(" | Cursor: "),
        tc_peach(&format!("{}", r.cursor_count)),
        tc_gray(" | Removidos agora: "),
        tc_orange(&format!("{}", r.removed)).bold(true),
    ]));
}

struct CheckSelfExecutor;
impl CommandHandler for CheckSelfExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        if let Some(player) = sender.as_player() {
            send_check_report(&sender, &player, &server).await;
        } else {
            enforce_all_players(&server, true).await;
            sender.send_message(msg_info(vec![
                tc_green("✔ "),
                tc_peach("Varredura executada em todos os jogadores online."),
            ]));
        }
        Ok(1)
    }
}

struct CheckTargetExecutor;
impl CommandHandler for CheckTargetExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let nick = extract_string(&args, "nick")?;
        let Some(target) = server.get_player_by_name(&nick) else {
            return Err(CommandError::CommandFailed(msg_info(vec![tc_red(
                &format!("Jogador '{nick}' não está online."),
            )])));
        };
        send_check_report(&sender, &target, &server).await;
        Ok(1)
    }
}

struct SetModeExecutor(ExcessMode);
impl CommandHandler for SetModeExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        {
            let mut st = state().lock().unwrap();
            st.config.mode = self.0;
        }
        save_config_to_server(&server).await;
        let label = match self.0 {
            ExcessMode::Remove => "Remover (destrói o excesso)",
            ExcessMode::Drop => "Dropar (solta no chão)",
        };
        sender.send_message(msg_info(vec![
            tc_green("✔ "),
            tc_peach("Modo alterado para: "),
            tc_gold_bold(label),
        ]));
        Ok(1)
    }
}

struct SetCreativeBypassExecutor(bool);
impl CommandHandler for SetCreativeBypassExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        {
            let mut st = state().lock().unwrap();
            st.config.creative_bypass = self.0;
        }
        save_config_to_server(&server).await;
        if !self.0 {
            enforce_all_players(&server, true).await;
        }
        sender.send_message(msg_info(vec![
            tc_green("✔ "),
            tc_peach("Bypass no Criativo: "),
            tc_gold_bold(if self.0 { "ATIVADO" } else { "DESATIVADO" }),
        ]));
        Ok(1)
    }
}

struct SetFxExecutor(bool);
impl CommandHandler for SetFxExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        {
            let mut st = state().lock().unwrap();
            st.config.fx_enabled = self.0;
        }
        save_config_to_server(&server).await;
        sender.send_message(msg_info(vec![
            tc_green("✔ "),
            tc_peach("Partículas e som de aviso: "),
            tc_gold_bold(if self.0 { "ATIVADOS" } else { "DESATIVADOS" }),
        ]));
        Ok(1)
    }
}

struct ToggleExecutor;
impl CommandHandler for ToggleExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        _args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let now_enabled = {
            let mut st = state().lock().unwrap();
            st.config.enabled = !st.config.enabled;
            st.config.enabled
        };
        save_config_to_server(&server).await;
        if now_enabled {
            enforce_all_players(&server, true).await;
        }
        sender.send_message(msg_info(vec![
            tc_orange("🎃 "),
            tc_peach("TotemLimiter agora está: "),
            if now_enabled {
                tc_green("ATIVO ✔").bold(true)
            } else {
                tc_red("PAUSADO ✖").bold(true)
            },
        ]));
        Ok(1)
    }
}

struct SetIntervalExecutor;
impl CommandHandler for SetIntervalExecutor {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let ticks = extract_int(&args, "ticks", 2, 200)? as u64;
        {
            let mut st = state().lock().unwrap();
            st.config.check_period_ticks = ticks;
        }
        save_config_to_server(&server).await;
        reschedule_task(ticks);

        sender.send_message(msg_info(vec![
            tc_green("✔ "),
            tc_peach("Intervalo de checagem alterado para "),
            tc_gold_bold(&format!("{ticks} ticks")),
            tc_gray(&format!(" ({:.2}s).", ticks as f64 / 20.0)),
        ]));
        Ok(1)
    }
}

// ==========================================
// ENTRYPOINT DO PLUGIN
// ==========================================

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
            permissions: Vec::new(), // Zero permissões WASI -> plug-and-play em hosts como mcsh.gg
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let server = context.get_server();
        let worlds = server.get_all_worlds();
        if let Some(world) = worlds.first() {
            load_config_if_needed(world).await;
        }

        context.register_permission(&Permission {
            node: "totem-limiter:command".to_string(),
            description: "Permite gerenciar o TotemLimiter".to_string(),
            default: PermissionDefault::Op(PermissionLevel::Two),
            children: Vec::new(),
        })?;

        context.register_permission(&Permission {
            node: "totem-limiter:bypass".to_string(),
            description: "Permite ignorar o limite de totens".to_string(),
            default: PermissionDefault::Deny,
            children: Vec::new(),
        })?;

        let command = Command::new(
            &["totemlimiter".to_string(), "tl".to_string()],
            "Gerencia o limite de totens por jogador.",
        )
        .execute(HelpExecutor)
        .then(CommandNode::literal("res").execute(ResetExecutor))
        .then(CommandNode::literal("status").execute(StatusExecutor))
        .then(CommandNode::literal("toggle").execute(ToggleExecutor))
        .then(
            CommandNode::literal("check")
                .execute(CheckSelfExecutor)
                .then(
                    CommandNode::argument("nick", &ArgumentType::String(StringType::SingleWord))
                        .execute(CheckTargetExecutor),
                ),
        )
        .then(
            CommandNode::literal("player").then(
                CommandNode::argument("nick", &ArgumentType::String(StringType::SingleWord))
                    .then(CommandNode::literal("clear").execute(ClearPlayerExecutor))
                    .then(
                        CommandNode::argument(
                            "quantidade",
                            &ArgumentType::Integer((Some(0), Some(2304))),
                        )
                        .execute(SetPlayerExecutor),
                    ),
            ),
        )
        .then(
            CommandNode::literal("mode")
                .then(CommandNode::literal("remove").execute(SetModeExecutor(ExcessMode::Remove)))
                .then(CommandNode::literal("drop").execute(SetModeExecutor(ExcessMode::Drop))),
        )
        .then(
            CommandNode::literal("creative")
                .then(CommandNode::literal("on").execute(SetCreativeBypassExecutor(true)))
                .then(CommandNode::literal("off").execute(SetCreativeBypassExecutor(false))),
        )
        .then(
            CommandNode::literal("fx")
                .then(CommandNode::literal("on").execute(SetFxExecutor(true)))
                .then(CommandNode::literal("off").execute(SetFxExecutor(false))),
        )
        .then(
            CommandNode::literal("interval").then(
                CommandNode::argument("ticks", &ArgumentType::Integer((Some(2), Some(200))))
                    .execute(SetIntervalExecutor),
            ),
        )
        .then(
            CommandNode::argument("quantidade", &ArgumentType::Integer((Some(0), Some(2304))))
                .execute(SetDefaultExecutor),
        );

        context
            .register_command(command, "totem-limiter:command".to_string())
            .await;

        context.register_event_handler(WorldLoadHandler, EventPriority::Normal, false);
        context.register_event_handler(JoinHandler, EventPriority::Normal, false);
        context.register_event_handler(InventoryCloseHandler, EventPriority::Normal, false);
        context.register_event_handler(InventoryClickHandler, EventPriority::Normal, false);
        context.register_event_handler(SwapHandsHandler, EventPriority::Normal, false);

        let period = state().lock().unwrap().config.check_period_ticks;
        reschedule_task(period);

        info!("🎃 TotemLimiter v{} carregado!", env!("CARGO_PKG_VERSION"));
        Ok(())
    }

    async fn on_unload(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        save_config_to_server(&context.get_server()).await;
        if let Some(task_id) = TASK_ID.lock().unwrap().take() {
            scheduler::cancel_task(task_id);
        }
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(TotemLimiterPlugin);
