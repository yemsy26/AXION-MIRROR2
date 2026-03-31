use tokio::net::TcpListener;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use anyhow::Context;
use serde::Deserialize;
use base64::{Engine as _, engine::general_purpose};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex as AsyncMutex;
use std::collections::HashMap;
use ethers::prelude::*;
use std::str::FromStr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::path::Path;
use std::fs::{self, OpenOptions};
use std::io::Write;

static RUN_LOG_ROOT: OnceLock<std::path::PathBuf> = OnceLock::new();
static CONSECUTIVE_FAILURES: AtomicU32 = AtomicU32::new(0);
static EVENT_COUNTER: AtomicU64 = AtomicU64::new(1);
const MAX_FAILURES: u32 = 5;
const TARGET_TTL_SECS: u64 = 2; // Evitar disparar al mismo pool en el mismo milisegundo
const SIGNAL_CHANNEL_SIZE: usize = 1024;
const QUICKSWAP_FACTORY: &str = "0x5757371414417b8c6caad45baef941abc7d3ab32";
const SUSHISWAP_FACTORY: &str = "0xc35dadb65012ec5796536bd9864ed8773abc74c4";

fn now_unix_secs() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }

fn run_log_root() -> &'static std::path::PathBuf {
    RUN_LOG_ROOT.get_or_init(|| {
        let root = Path::new("logs").join(format!("run-{}", now_unix_secs()));
        let _ = fs::create_dir_all(root.join("events"));
        let _ = fs::create_dir_all(root.join("errors"));
        root
    })
}

fn append_log_line(section: &str, filename: &str, line: &str) {
    let session_path = run_log_root().join(section).join(filename);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&session_path) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn extract_reason_tag(message: &str) -> Option<String> {
    message
        .split("reason=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .map(|reason| reason.trim_end_matches(|c: char| matches!(c, ':' | ']' | ',' | ')')).to_string())
}

fn next_event_id() -> String {
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let seq = EVENT_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("EVT-{}-{}", ts, seq)
}

fn append_event_log(kind: &str, message: &str) {
    let ts = now_unix_secs();
    let id = next_event_id();
    let sanitized = message.replace('"', "'").replace('\n', " ");
    let line = format!("{{\"ts\":{},\"event_id\":\"{}\",\"kind\":\"{}\",\"message\":\"{}\"}}\n", ts, id, kind, sanitized);
    append_log_line("events", "axion_events.jsonl", &line);
}

fn classify_no_match_reason(message: &str) -> &'static str {
    let lower = message.to_lowercase();
    if lower.contains("sin ganancia") || lower.contains("not profitable") || lower.contains("insufficient output amount") {
        "profit_below_threshold"
    } else if lower.contains("execution reverted") || lower.contains("revert") {
        "route_or_onchain_revert"
    } else if lower.contains("timeout") {
        "rpc_timeout"
    } else if lower.contains("429") || lower.contains("rate limit") || lower.contains("too many requests") {
        "rpc_rate_limited"
    } else if lower.contains("connection") || lower.contains("transport") || lower.contains("socket") {
        "rpc_transport_error"
    } else if lower.contains("gas") {
        "gas_constraint"
    } else if lower.contains("receipt") {
        "receipt_missing"
    } else {
        "unknown_no_match"
    }
}

#[derive(Clone)]
struct RuntimeConfig {
    arbitrage_contract: Address,
    priv_key: String,
    execution_rpc: String,
    token_in: Address,
    token_outs: Vec<Address>,
    flash_amount: U256,
    min_cross_dex_spread_bps: u32,
}

#[derive(Deserialize, Debug, Clone)]
struct RawLog {
    address: String,
    #[serde(rename = "blockNumber")]
    block_number: Option<String>,
}

#[derive(Debug, Clone)]
struct ScanSignal {
    pool_address: String,
    block_number: u64,
    response_tx: mpsc::Sender<String>,
}

#[derive(Clone, Debug)]
struct RouteQuote {
    flash_amount: U256,
    buy_out: U256,
    sell_back: U256,
    route_label: String,
    start_on_sushi: bool,
    spread_bps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DexKind {
    QuickSwap,
    SushiSwap,
}

impl DexKind {
    fn label(self) -> &'static str {
        match self {
            DexKind::QuickSwap => "quickswap",
            DexKind::SushiSwap => "sushiswap",
        }
    }

    fn factory_address(self) -> &'static str {
        match self {
            DexKind::QuickSwap => QUICKSWAP_FACTORY,
            DexKind::SushiSwap => SUSHISWAP_FACTORY,
        }
    }
}

fn load_runtime_config() -> anyhow::Result<RuntimeConfig> {
    let arbitrage_str = std::env::var("FACTORY_ADDRESS")
        .context("FACTORY_ADDRESS missing in environment")?;
    let priv_key = std::env::var("PRIVATE_KEY")
        .context("PRIVATE_KEY missing in environment")?;
    let execution_rpc = std::env::var("EXECUTION_RPC_HTTP")
        .context("EXECUTION_RPC_HTTP missing in environment")?;

    let token_in_str = std::env::var("TOKEN_IN")
        .unwrap_or_else(|_| "0x0d500B1d8E8eF31E21C99d1Db9A6444d3ADf1270".to_string());
    let token_out_str = std::env::var("TOKEN_OUT")
        .unwrap_or_else(|_| "0xc2132D05D31c914a87C6611C10748AEb04B58e8F".to_string());
    let token_outs_str = std::env::var("TOKEN_OUTS").unwrap_or_else(|_| token_out_str.clone());
    let flash_amount_str = std::env::var("FLASH_LOAN_AMOUNT")
        .unwrap_or_else(|_| "50000000000000000000000".to_string());
    let min_cross_dex_spread_bps = std::env::var("MIN_CROSS_DEX_SPREAD_BPS")
        .unwrap_or_else(|_| "25".to_string())
        .parse::<u32>()
        .context("MIN_CROSS_DEX_SPREAD_BPS must be a valid u32")?;

    Ok(RuntimeConfig {
        arbitrage_contract: Address::from_str(&arbitrage_str)
            .context("FACTORY_ADDRESS is not a valid address")?,
        priv_key,
        execution_rpc,
        token_in: Address::from_str(&token_in_str)
            .context("TOKEN_IN is not a valid address")?,
        token_outs: token_outs_str
            .split(',')
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(|value| Address::from_str(value).with_context(|| format!("Invalid TOKEN_OUTS address: {value}")))
            .collect::<Result<Vec<_>, _>>()?,
        flash_amount: U256::from_dec_str(&flash_amount_str)
            .context("FLASH_LOAN_AMOUNT must be a decimal wei amount")?,
        min_cross_dex_spread_bps,
    })
}

async fn build_execution_client(rpc: &str, priv_key: &str) -> anyhow::Result<SignerMiddleware<Provider<Http>, LocalWallet>> {
    let provider = Provider::<Http>::try_from(rpc)?;
    let wallet: LocalWallet = priv_key.parse::<LocalWallet>()?;
    let chain_id = provider.get_chainid().await?.as_u64();
    Ok(SignerMiddleware::new(provider, wallet.with_chain_id(chain_id)))
}

fn parse_block_number(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if let Some(hex_value) = trimmed.strip_prefix("0x") {
        u64::from_str_radix(hex_value, 16).ok()
    } else {
        trimmed.parse::<u64>().ok()
    }
}

async fn read_pool_token(provider: &Provider<Http>, pool_address: Address, selector: [u8; 4]) -> anyhow::Result<Address> {
    let tx = TransactionRequest::new()
        .to(pool_address)
        .data(Bytes::from(selector.to_vec()));
    let typed_tx: ethers::types::transaction::eip2718::TypedTransaction = tx.into();
    let raw = provider.call(&typed_tx, None).await?;
    let bytes = raw.as_ref();
    if bytes.len() < 32 {
        return Err(anyhow::anyhow!("respuesta ABI incompleta para selector 0x{}", hex::encode(selector)));
    }
    Ok(Address::from_slice(&bytes[12..32]))
}

async fn resolve_pool_tokens(rpc: &str, pool_address: &str) -> anyhow::Result<(Address, Address)> {
    let provider = Provider::<Http>::try_from(rpc)?;
    let pool = Address::from_str(pool_address)?;
    let token0 = read_pool_token(&provider, pool, [0x0d, 0xfe, 0x16, 0x81]).await?;
    let token1 = read_pool_token(&provider, pool, [0xd2, 0x12, 0x20, 0xa7]).await?;
    Ok((token0, token1))
}

fn pool_matches_strategy(config: &RuntimeConfig, token0: Address, token1: Address) -> bool {
    match_strategy_pair(config, token0, token1).is_some()
}

fn match_strategy_pair(config: &RuntimeConfig, token0: Address, token1: Address) -> Option<(Address, Address)> {
    if token0 == config.token_in && config.token_outs.iter().any(|candidate| *candidate == token1) {
        Some((config.token_in, token1))
    } else if token1 == config.token_in && config.token_outs.iter().any(|candidate| *candidate == token0) {
        Some((config.token_in, token0))
    } else {
        None
    }
}

async fn resolve_contract_owner(rpc: &str, contract_address: Address) -> anyhow::Result<Address> {
    let provider = Provider::<Http>::try_from(rpc)?;
    let tx = TransactionRequest::new()
        .to(contract_address)
        .data(Bytes::from(vec![0x8d, 0xa5, 0xcb, 0x5b]));
    let typed_tx: ethers::types::transaction::eip2718::TypedTransaction = tx.into();
    let raw = provider.call(&typed_tx, None).await?;
    let bytes = raw.as_ref();
    if bytes.len() < 32 {
        return Err(anyhow::anyhow!("respuesta ABI incompleta para owner()"));
    }
    Ok(Address::from_slice(&bytes[12..32]))
}

async fn read_pair_reserves(provider: &Provider<Http>, pair: Address) -> anyhow::Result<(U256, U256)> {
    let tx = TransactionRequest::new()
        .to(pair)
        .data(Bytes::from(vec![0x09, 0x02, 0xf1, 0xac]));
    let typed_tx: ethers::types::transaction::eip2718::TypedTransaction = tx.into();
    let raw = provider.call(&typed_tx, None).await?;
    let decoded = ethers::abi::decode(
        &[
            ethers::abi::ParamType::Uint(112),
            ethers::abi::ParamType::Uint(112),
            ethers::abi::ParamType::Uint(32),
        ],
        raw.as_ref(),
    )?;
    let reserve0 = match &decoded[0] {
        ethers::abi::Token::Uint(value) => *value,
        _ => return Err(anyhow::anyhow!("reserve0 invalido")),
    };
    let reserve1 = match &decoded[1] {
        ethers::abi::Token::Uint(value) => *value,
        _ => return Err(anyhow::anyhow!("reserve1 invalido")),
    };
    Ok((reserve0, reserve1))
}

async fn resolve_factory_pair(provider: &Provider<Http>, factory: Address, token_a: Address, token_b: Address) -> anyhow::Result<Address> {
    let function = ethers::abi::Function {
        name: "getPair".to_string(),
        inputs: vec![
            ethers::abi::Param {
                name: "tokenA".to_string(),
                kind: ethers::abi::ParamType::Address,
                internal_type: None,
            },
            ethers::abi::Param {
                name: "tokenB".to_string(),
                kind: ethers::abi::ParamType::Address,
                internal_type: None,
            },
        ],
        outputs: vec![ethers::abi::Param {
            name: "pair".to_string(),
            kind: ethers::abi::ParamType::Address,
            internal_type: None,
        }],
        constant: None,
        state_mutability: ethers::abi::StateMutability::View,
    };
    let data = function.encode_input(&[
        ethers::abi::Token::Address(token_a),
        ethers::abi::Token::Address(token_b),
    ])?;
    let tx = TransactionRequest::new().to(factory).data(Bytes::from(data));
    let typed_tx: ethers::types::transaction::eip2718::TypedTransaction = tx.into();
    let raw = provider.call(&typed_tx, None).await?;
    let decoded = function.decode_output(raw.as_ref())?;
    match decoded.into_iter().next() {
        Some(ethers::abi::Token::Address(pair)) if pair != Address::zero() => Ok(pair),
        _ => Err(anyhow::anyhow!("factory sin pair para token_in/token_out")),
    }
}

async fn detect_pool_dex(provider: &Provider<Http>, pool: Address, token_in: Address, token_out: Address) -> anyhow::Result<DexKind> {
    let quick_factory = Address::from_str(QUICKSWAP_FACTORY)?;
    let sushi_factory = Address::from_str(SUSHISWAP_FACTORY)?;
    let quick_pair = resolve_factory_pair(provider, quick_factory, token_in, token_out).await?;
    if quick_pair == pool {
        return Ok(DexKind::QuickSwap);
    }
    let sushi_pair = resolve_factory_pair(provider, sushi_factory, token_in, token_out).await?;
    if sushi_pair == pool {
        return Ok(DexKind::SushiSwap);
    }
    Err(anyhow::anyhow!("pool no coincide con QuickSwap ni SushiSwap para token_in/token_out"))
}

async fn resolve_opposite_pair(provider: &Provider<Http>, source_dex: DexKind, token_in: Address, token_out: Address) -> anyhow::Result<(DexKind, Address)> {
    let target_dex = match source_dex {
        DexKind::QuickSwap => DexKind::SushiSwap,
        DexKind::SushiSwap => DexKind::QuickSwap,
    };
    let target_factory = Address::from_str(target_dex.factory_address())?;
    let target_pair = resolve_factory_pair(provider, target_factory, token_in, token_out).await?;
    Ok((target_dex, target_pair))
}

fn quote_v2_amount_out(amount_in: U256, reserve_in: U256, reserve_out: U256) -> anyhow::Result<U256> {
    if amount_in.is_zero() || reserve_in.is_zero() || reserve_out.is_zero() {
        return Err(anyhow::anyhow!("reservas insuficientes para cotizar"));
    }
    let amount_in_with_fee = amount_in * U256::from(997_u64);
    let numerator = amount_in_with_fee * reserve_out;
    let denominator = reserve_in * U256::from(1000_u64) + amount_in_with_fee;
    if denominator.is_zero() {
        return Err(anyhow::anyhow!("denominador nulo en quote_v2_amount_out"));
    }
    Ok(numerator / denominator)
}

fn compute_cross_dex_spread_bps(
    buy_reserve_in: U256,
    buy_reserve_out: U256,
    sell_reserve_in: U256,
    sell_reserve_out: U256,
) -> anyhow::Result<u32> {
    if buy_reserve_in.is_zero() || buy_reserve_out.is_zero() || sell_reserve_in.is_zero() || sell_reserve_out.is_zero() {
        return Err(anyhow::anyhow!("reservas insuficientes para medir spread"));
    }
    let buy_cross = buy_reserve_out
        .checked_mul(sell_reserve_in)
        .ok_or_else(|| anyhow::anyhow!("overflow en buy_cross"))?;
    let sell_cross = sell_reserve_out
        .checked_mul(buy_reserve_in)
        .ok_or_else(|| anyhow::anyhow!("overflow en sell_cross"))?;
    if buy_cross.is_zero() || sell_cross.is_zero() {
        return Err(anyhow::anyhow!("precio cruzado nulo al medir spread"));
    }
    let (high, low) = if buy_cross >= sell_cross {
        (buy_cross, sell_cross)
    } else {
        (sell_cross, buy_cross)
    };
    let diff = high - low;
    let bps = diff
        .checked_mul(U256::from(10_000_u64))
        .ok_or_else(|| anyhow::anyhow!("overflow en spread_bps"))?
        / low;
    let max_u32 = U256::from(u32::MAX);
    Ok(if bps > max_u32 { u32::MAX } else { bps.as_u32() })
}

fn flash_probe_amounts(base_amount: U256) -> Vec<U256> {
    let divisors = [1000_u64, 500_u64, 200_u64, 100_u64, 50_u64, 20_u64, 10_u64, 5_u64, 2_u64, 1_u64];
    let mut amounts = Vec::new();
    for divisor in divisors {
        let candidate = base_amount / U256::from(divisor);
        if !candidate.is_zero() && !amounts.iter().any(|existing| *existing == candidate) {
            amounts.push(candidate);
        }
    }
    amounts
}

async fn build_route_quote(
    config: &RuntimeConfig,
    matched_pool: &str,
    token_out: Address,
    flash_amount: U256,
    emit_stage_logs: bool,
    start_on_sushi: bool,
) -> anyhow::Result<RouteQuote> {
    let provider = Provider::<Http>::try_from(&config.execution_rpc)?;
    let matched_pair = Address::from_str(matched_pool)?;
    let matched_dex = detect_pool_dex(&provider, matched_pair, config.token_in, token_out).await?;
    let selected_buy_dex = if start_on_sushi { DexKind::SushiSwap } else { DexKind::QuickSwap };
    if selected_buy_dex != matched_dex {
        return Err(anyhow::anyhow!(
            "pool detectado pertenece a {} pero la ruta solicitada empieza en {}",
            matched_dex.label(),
            selected_buy_dex.label()
        ));
    }
    let (token0, token1) = resolve_pool_tokens(&config.execution_rpc, matched_pool).await?;
    if emit_stage_logs {
        append_event_log(
            "preflight_stage",
            &format!(
                "pool={} stage=matched_pool_tokens route={} dex={} token0={:?} token1={:?}",
                matched_pool,
                if start_on_sushi { "inverse" } else { "direct" },
                matched_dex.label(),
                token0,
                token1
            ),
        );
    }
    let (reserve0, reserve1) = read_pair_reserves(&provider, matched_pair).await?;
    if emit_stage_logs {
        append_event_log(
            "preflight_stage",
            &format!(
                "pool={} stage=matched_pool_reserves route={} dex={} reserve0={} reserve1={}",
                matched_pool,
                if start_on_sushi { "inverse" } else { "direct" },
                matched_dex.label(),
                reserve0,
                reserve1
            ),
        );
    }
    let (buy_reserve_in, buy_reserve_out) = if token0 == config.token_in && token1 == token_out {
        (reserve0, reserve1)
    } else if token0 == token_out && token1 == config.token_in {
        (reserve1, reserve0)
    } else {
        return Err(anyhow::anyhow!("pool emparejado no coincide con token_in/token_out"));
    };
    let (sell_dex, reverse_pair) = resolve_opposite_pair(&provider, matched_dex, config.token_in, token_out).await?;
    if emit_stage_logs {
        append_event_log(
            "preflight_stage",
            &format!(
                "pool={} stage=reverse_pair_resolved route={} dex={} pair={:?}",
                matched_pool,
                if start_on_sushi { "inverse" } else { "direct" },
                sell_dex.label(),
                reverse_pair
            ),
        );
    }
    let (reverse_token0, reverse_token1) = (
        read_pool_token(&provider, reverse_pair, [0x0d, 0xfe, 0x16, 0x81]).await?,
        read_pool_token(&provider, reverse_pair, [0xd2, 0x12, 0x20, 0xa7]).await?,
    );
    if emit_stage_logs {
        append_event_log(
            "preflight_stage",
            &format!(
                "pool={} stage=reverse_pair_tokens route={} dex={} token0={:?} token1={:?}",
                matched_pool,
                if start_on_sushi { "inverse" } else { "direct" },
                sell_dex.label(),
                reverse_token0,
                reverse_token1
            ),
        );
    }
    let (reverse_reserve0, reverse_reserve1) = read_pair_reserves(&provider, reverse_pair).await?;
    if emit_stage_logs {
        append_event_log(
            "preflight_stage",
            &format!(
                "pool={} stage=reverse_pair_reserves route={} dex={} reserve0={} reserve1={}",
                matched_pool,
                if start_on_sushi { "inverse" } else { "direct" },
                sell_dex.label(),
                reverse_reserve0,
                reverse_reserve1
            ),
        );
    }
    let (sell_reserve_in, sell_reserve_out) = if reverse_token0 == token_out && reverse_token1 == config.token_in {
        (reverse_reserve0, reverse_reserve1)
    } else if reverse_token0 == config.token_in && reverse_token1 == token_out {
        (reverse_reserve1, reverse_reserve0)
    } else {
        return Err(anyhow::anyhow!("pair SushiSwap no coincide con token_out/token_in"));
    };
    let spread_bps = compute_cross_dex_spread_bps(buy_reserve_in, buy_reserve_out, sell_reserve_in, sell_reserve_out)?;
    if emit_stage_logs {
        append_event_log(
            "preflight_stage",
            &format!(
                "pool={} stage=cross_dex_spread route={} spread_bps={} min_required_bps={}",
                matched_pool,
                if start_on_sushi { "inverse" } else { "direct" },
                spread_bps,
                config.min_cross_dex_spread_bps
            ),
        );
    }
    if spread_bps < config.min_cross_dex_spread_bps {
        return Err(anyhow::anyhow!(
            "spread_below_threshold spread_bps={} min_required_bps={}",
            spread_bps,
            config.min_cross_dex_spread_bps
        ));
    }
    let intermediate = quote_v2_amount_out(flash_amount, buy_reserve_in, buy_reserve_out)?;
    let final_amount = quote_v2_amount_out(intermediate, sell_reserve_in, sell_reserve_out)?;
    Ok(RouteQuote {
        flash_amount,
        buy_out: intermediate,
        sell_back: final_amount,
        route_label: if start_on_sushi { "inverse".to_string() } else { "direct".to_string() },
        start_on_sushi,
        spread_bps,
    })
}

async fn preflight_route_quote(config: &RuntimeConfig, matched_pool: &str) -> anyhow::Result<RouteQuote> {
    let (token0, token1) = resolve_pool_tokens(&config.execution_rpc, matched_pool).await?;
    let (_, selected_token_out) = match_strategy_pair(config, token0, token1)
        .ok_or_else(|| anyhow::anyhow!("pool emparejado no coincide con la estrategia configurada"))?;
    let provider = Provider::<Http>::try_from(&config.execution_rpc)?;
    let matched_pair = Address::from_str(matched_pool)?;
    let matched_dex = detect_pool_dex(&provider, matched_pair, config.token_in, selected_token_out).await?;
    build_route_quote(config, matched_pool, selected_token_out, config.flash_amount, true, matched_dex == DexKind::SushiSwap).await
}

async fn select_best_route_quote(config: &RuntimeConfig, matched_pool: &str) -> anyhow::Result<(RouteQuote, Vec<RouteQuote>)> {
    let base_quote = preflight_route_quote(config, matched_pool).await?;
    let (token0, token1) = resolve_pool_tokens(&config.execution_rpc, matched_pool).await?;
    let (_, selected_token_out) = match_strategy_pair(config, token0, token1)
        .ok_or_else(|| anyhow::anyhow!("pool emparejado no coincide con la estrategia configurada"))?;
    let mut candidates = vec![base_quote.clone()];
    for amount in flash_probe_amounts(config.flash_amount) {
        if amount >= config.flash_amount {
            continue;
        }
        if let Ok(quote) = build_route_quote(config, matched_pool, selected_token_out, amount, false, base_quote.start_on_sushi).await {
            candidates.push(quote);
        }
    }
    let best_quote = candidates
        .iter()
        .filter(|quote| quote.sell_back > quote.flash_amount)
        .max_by_key(|quote| quote.sell_back - quote.flash_amount)
        .cloned()
        .unwrap_or_else(|| base_quote.clone());
    Ok((best_quote, candidates))
}

async fn probe_inverse_route_quotes(config: &RuntimeConfig, matched_pool: &str) -> Vec<RouteQuote> {
    let _ = (config, matched_pool);
    Vec::new()
}

async fn simulate_and_execute(config: &RuntimeConfig, pool_address: &str, token_out: Address, flash_amount: U256, start_on_sushi: bool) -> anyhow::Result<H256> {
    let client = build_execution_client(&config.execution_rpc, &config.priv_key).await?;
    
    // Keccak256 de "requestArbitrage(address,address,uint256,bool)" es 0x26f6f11d
    let mut data = hex::decode("26f6f11d").unwrap();
    data.extend_from_slice(&ethers::abi::encode(&[
        ethers::abi::Token::Address(config.token_in),
        ethers::abi::Token::Address(token_out),
        ethers::abi::Token::Uint(flash_amount),
        ethers::abi::Token::Bool(start_on_sushi),
    ]));

    let tx = TransactionRequest::new()
        .to(config.arbitrage_contract)
        .data(data);
    let typed_tx: ethers::types::transaction::eip2718::TypedTransaction = tx.clone().into();

    // 1. Simulación On-chain (Costo Cero)
    match client.call(&typed_tx, None).await {
        Ok(_) => {
            println!("💡 [SIMULACION] ¡Beneficio Detectado en el pool {} token_out {:?} con monto {} y start_on_sushi={}! Solicitando Flash Loan...", pool_address, token_out, flash_amount, start_on_sushi);
            append_event_log("simulation_pass", &format!("pool={} token_out={:?} stage=call_static flash_amount={} start_on_sushi={}", pool_address, token_out, flash_amount, start_on_sushi));
        },
        Err(e) => {
            // El Smart Contract abortó la transacción porque no fue rentable
            let reason = classify_no_match_reason(&e.to_string());
            append_event_log("collision_no_match", &format!("pool={} token_out={:?} stage=simulation flash_amount={} start_on_sushi={} reason={} error={:?}", pool_address, token_out, flash_amount, start_on_sushi, reason, e));
            return Err(anyhow::anyhow!("Simulacion revertida (Sin ganancia) [reason={}]: {:?}", reason, e));
        }
    }

    // 2. Ejecución Real (Paga Gas y Cobra Ganancia)
    let pending_tx = match client.send_transaction(typed_tx, None).await {
        Ok(pending_tx) => pending_tx,
        Err(e) => {
            let reason = classify_no_match_reason(&e.to_string());
            append_event_log("execution_reject", &format!("pool={} token_out={:?} stage=send_transaction flash_amount={} start_on_sushi={} reason={} error={:?}", pool_address, token_out, flash_amount, start_on_sushi, reason, e));
            return Err(anyhow::anyhow!("Envio de transaccion fallido [reason={}]: {:?}", reason, e));
        }
    };
    let submitted_hash = pending_tx.tx_hash();
    println!("📡 [TX-ENVIADA] Hash de la transacción: {:?}", submitted_hash);
    append_event_log("execution_submit", &format!("pool={} token_out={:?} flash_amount={} start_on_sushi={} tx={:?}", pool_address, token_out, flash_amount, start_on_sushi, submitted_hash));
    
    let receipt = match pending_tx.await {
        Ok(Some(receipt)) => receipt,
        Ok(None) => {
            append_event_log("execution_reject", &format!("pool={} token_out={:?} stage=receipt flash_amount={} start_on_sushi={} reason=receipt_missing", pool_address, token_out, flash_amount, start_on_sushi));
            return Err(anyhow::anyhow!("Recibo de transacción no encontrado [reason=receipt_missing]"));
        }
        Err(e) => {
            let reason = classify_no_match_reason(&e.to_string());
            append_event_log("execution_reject", &format!("pool={} token_out={:?} stage=receipt_wait flash_amount={} start_on_sushi={} reason={} error={:?}", pool_address, token_out, flash_amount, start_on_sushi, reason, e));
            return Err(anyhow::anyhow!("Espera de recibo fallida [reason={}]: {:?}", reason, e));
        }
    };
    println!("🧾 [TX-CONFIRMADA] Estatus: {:?} Gas Usado: {:?}", receipt.status, receipt.gas_used);
    append_event_log("execution_confirm", &format!("pool={} token_out={:?} flash_amount={} start_on_sushi={} tx={:?} status={:?} gas_used={:?}", pool_address, token_out, flash_amount, start_on_sushi, receipt.transaction_hash, receipt.status, receipt.gas_used));
    
    Ok(receipt.transaction_hash)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    println!("🗂️ [LOG-RUN] session_dir={}", run_log_root().display());
    
    let config = load_runtime_config()?;
    let arbitrage_str = format!("{:?}", config.arbitrage_contract);
    let flash_amount_str = config.flash_amount.to_string();

    let signer_wallet: LocalWallet = config.priv_key.parse::<LocalWallet>()?;
    let signer_address = signer_wallet.address();
    append_event_log(
        "runtime_config",
        &format!(
            "contract={:?} signer={:?} token_in={:?} token_outs={:?} flash_amount={} min_cross_dex_spread_bps={}",
            config.arbitrage_contract,
            signer_address,
            config.token_in,
            config.token_outs,
            config.flash_amount,
            config.min_cross_dex_spread_bps
        ),
    );
    let contract_owner = match resolve_contract_owner(&config.execution_rpc, config.arbitrage_contract).await {
        Ok(owner) => {
            append_event_log(
                "contract_owner",
                &format!("contract={:?} owner={:?} signer={:?}", config.arbitrage_contract, owner, signer_address),
            );
            Some(owner)
        }
        Err(e) => {
            append_event_log(
                "contract_owner_error",
                &format!("contract={:?} error={:?}", config.arbitrage_contract, e),
            );
            None
        }
    };

    println!("🔥 [AXION-ARBITRAGE] Motor Institucional Activado.");
    println!("⚙️ Contrato: {} | Flash Loan: {} WEI", arbitrage_str, flash_amount_str);

    let listener = TcpListener::bind("127.0.0.1:3030").await?;
    let (tx, mut rx) = mpsc::channel::<ScanSignal>(SIGNAL_CHANNEL_SIZE);
    let processed_targets = Arc::new(AsyncMutex::new(HashMap::<String, Instant>::new()));

    let worker_config = config.clone();
    let worker_signer_address = signer_address;
    let worker_contract_owner = contract_owner;
    // The worker task owns the expensive RPC-bound stages so the TCP accept loop remains
    // responsive under bursty scanner traffic. The bounded channel provides backpressure
    // instead of letting inbound signals grow without limit in memory.
    tokio::spawn(async move {
        while let Some(signal) = rx.recv().await {
            if CONSECUTIVE_FAILURES.load(Ordering::SeqCst) >= MAX_FAILURES {
                println!("🛑 [CIRCUIT-BREAKER] Múltiples fallos de red. Pausando ejecuciones 10 segundos...");
                tokio::time::sleep(Duration::from_secs(10)).await;
                CONSECUTIVE_FAILURES.store(0, Ordering::SeqCst);
            }

            if let Some(owner) = worker_contract_owner {
                if owner != worker_signer_address {
                    append_event_log(
                        "signal_reject",
                        &format!(
                            "pool={} block={} reason=owner_mismatch signer={:?} contract_owner={:?}",
                            signal.pool_address,
                            signal.block_number,
                            worker_signer_address,
                            owner
                        ),
                    );
                    continue;
                }
            }

            match resolve_pool_tokens(&worker_config.execution_rpc, &signal.pool_address).await {
                Ok((token0, token1)) => {
                    let Some((_, selected_token_out)) = match_strategy_pair(&worker_config, token0, token1) else {
                        append_event_log(
                            "signal_reject",
                            &format!(
                                "pool={} block={} reason=pool_token_mismatch token0={:?} token1={:?} expected_token_in={:?} expected_token_outs={:?}",
                                signal.pool_address,
                                signal.block_number,
                                token0,
                                token1,
                                worker_config.token_in,
                                worker_config.token_outs
                            ),
                        );
                        continue;
                    };
                    append_event_log(
                        "strategy_match",
                        &format!(
                            "pool={} block={} token0={:?} token1={:?} selected_token_out={:?}",
                            signal.pool_address,
                            signal.block_number,
                            token0,
                            token1,
                            selected_token_out
                        ),
                    );
                }
                Err(e) => {
                    append_event_log(
                        "signal_reject",
                        &format!(
                            "pool={} block={} reason=pool_token_query_failed error={:?}",
                            signal.pool_address,
                            signal.block_number,
                            e
                        ),
                    );
                    continue;
                }
            }
            
            let selected_quote = match select_best_route_quote(&worker_config, &signal.pool_address).await {
                Ok((best_quote, candidates)) => {
                    let inverse_candidates = probe_inverse_route_quotes(&worker_config, &signal.pool_address).await;
                    let probe_summary = candidates
                        .iter()
                        .filter(|quote| quote.flash_amount < worker_config.flash_amount)
                        .map(|quote| {
                            format!(
                                "route={} amount={} quickswap_out={} sushiswap_back={} profitable={}",
                                quote.route_label,
                                quote.flash_amount,
                                quote.buy_out,
                                quote.sell_back,
                                quote.sell_back > quote.flash_amount
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" | ");
                    let inverse_probe_summary = inverse_candidates
                        .iter()
                        .map(|quote| {
                            format!(
                                "route={} amount={} quickswap_out={} sushiswap_back={} profitable={}",
                                quote.route_label,
                                quote.flash_amount,
                                quote.buy_out,
                                quote.sell_back,
                                quote.sell_back > quote.flash_amount
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" | ");
                    append_event_log(
                        "route_quote",
                        &format!(
                            "pool={} block={} route={} quickswap_out={} sushiswap_back={} flash_amount={} spread_bps={}",
                            signal.pool_address,
                            signal.block_number,
                            best_quote.route_label,
                            best_quote.buy_out,
                            best_quote.sell_back,
                            best_quote.flash_amount,
                            best_quote.spread_bps
                        ),
                    );
                    append_event_log(
                        "route_quote_base",
                        &format!(
                            "pool={} block={} route={} quickswap_out={} sushiswap_back={} flash_amount={} spread_bps={}",
                            signal.pool_address,
                            signal.block_number,
                            candidates[0].route_label,
                            candidates[0].buy_out,
                            candidates[0].sell_back,
                            worker_config.flash_amount,
                            candidates[0].spread_bps
                        ),
                    );
                    if !probe_summary.is_empty() {
                        append_event_log(
                            "route_size_probe",
                            &format!("pool={} block={} {}", signal.pool_address, signal.block_number, probe_summary),
                        );
                    }
                    if !inverse_probe_summary.is_empty() {
                        append_event_log(
                            "route_inverse_probe",
                            &format!("pool={} block={} {}", signal.pool_address, signal.block_number, inverse_probe_summary),
                        );
                    }
                    if best_quote.flash_amount != worker_config.flash_amount {
                        append_event_log(
                            "route_quote_selected",
                            &format!(
                                "pool={} block={} route={} start_on_sushi={} selected_flash_amount={} selected_sell_back={} configured_flash_amount={}",
                                signal.pool_address,
                                signal.block_number,
                                best_quote.route_label,
                                best_quote.start_on_sushi,
                                best_quote.flash_amount,
                                best_quote.sell_back,
                                worker_config.flash_amount
                            ),
                        );
                    }
                    if best_quote.sell_back <= best_quote.flash_amount {
                        append_event_log(
                            "signal_reject",
                            &format!(
                                "pool={} block={} route={} reason=preflight_unprofitable quickswap_out={} sushiswap_back={} flash_amount={}",
                                signal.pool_address,
                                signal.block_number,
                                best_quote.route_label,
                                best_quote.buy_out,
                                best_quote.sell_back,
                                best_quote.flash_amount
                            ),
                        );
                        continue;
                    }
                    best_quote
                }
                Err(e) => {
                    let message = e.to_string();
                    let reason = if message.contains("spread_below_threshold") {
                        "spread_below_threshold"
                    } else {
                        "preflight_quote_failed"
                    };
                    append_event_log(
                        "signal_reject",
                        &format!(
                            "pool={} block={} reason={} error={:?}",
                            signal.pool_address,
                            signal.block_number,
                            reason,
                            e
                        ),
                    );
                    continue;
                }
            };

            let (token0, token1) = match resolve_pool_tokens(&worker_config.execution_rpc, &signal.pool_address).await {
                Ok(tokens) => tokens,
                Err(e) => {
                    append_event_log(
                        "signal_reject",
                        &format!(
                            "pool={} block={} reason=pool_token_query_failed_post_match error={:?}",
                            signal.pool_address,
                            signal.block_number,
                            e
                        ),
                    );
                    continue;
                }
            };
            let (_, selected_token_out) = match match_strategy_pair(&worker_config, token0, token1) {
                Some(pair) => pair,
                None => {
                    append_event_log(
                        "signal_reject",
                        &format!(
                            "pool={} block={} reason=pool_token_mismatch_post_match token0={:?} token1={:?}",
                            signal.pool_address,
                            signal.block_number,
                            token0,
                            token1
                        ),
                    );
                    continue;
                }
            };
            
            match simulate_and_execute(&worker_config, &signal.pool_address, selected_token_out, selected_quote.flash_amount, selected_quote.start_on_sushi).await {
                Ok(tx_hash) => {
                    println!("🚀 [PROFIT-CAPTURED] ¡Arbitraje Exitoso! Hash: {:?}", tx_hash);
                    append_event_log("arbitrage_success", &format!("pool={} token_out={:?} flash_amount={} start_on_sushi={} tx={:?}", signal.pool_address, selected_token_out, selected_quote.flash_amount, selected_quote.start_on_sushi, tx_hash));
                    let _ = signal.response_tx.send(format!("SUCCESS|{:?}\n", tx_hash)).await;
                    CONSECUTIVE_FAILURES.store(0, Ordering::SeqCst);
                },
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("Simulacion revertida") {
                        let reason = extract_reason_tag(&msg).unwrap_or_else(|| classify_no_match_reason(&msg).to_string());
                        append_event_log("no_match_summary", &format!("pool={} block={} reason={} detail={}", signal.pool_address, signal.block_number, reason, msg));
                    } else {
                        eprintln!("❌ [TX-ERROR] Falló el intento de arbitraje (Revert en cadena o Error de Nodo): {:?}", e);
                        append_event_log("arbitrage_error", &format!("pool={} error={:?}", signal.pool_address, e));
                        CONSECUTIVE_FAILURES.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        }
    });

    loop {
        match listener.accept().await {
            Ok((socket, _)) => {
                let tx = tx.clone();
                let processed = Arc::clone(&processed_targets);
                // Each TCP connection is handled independently so scanner reconnects, local test
                // injectors, and bursty log delivery do not serialize on a single reader task.
                tokio::spawn(async move {
                    let (read_half, mut write_half) = socket.into_split();
                    let (response_tx, mut response_rx) = mpsc::channel::<String>(64);
                    
                    tokio::spawn(async move {
                        while let Some(message) = response_rx.recv().await {
                            if write_half.write_all(message.as_bytes()).await.is_err() { break; }
                        }
                    });
                    
                    let mut reader = BufReader::new(read_half);
                    let mut line = String::new();
                    while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                        if let Ok(decoded_bytes) = general_purpose::STANDARD.decode(line.trim()) {
                            if let Ok(raw_log) = serde_json::from_slice::<RawLog>(&decoded_bytes) {
                                // En Arbitraje MEV, el objetivo ya no es una cartera humana (topics[2])
                                // El objetivo es la dirección del Contrato Pool DEX (Sushi/Quick) que acaba de desincronizarse
                                let pool_address = raw_log.address.clone();
                                let block_number = raw_log.block_number.as_deref().and_then(parse_block_number).unwrap_or(0);
                                
                                let mut lock = processed.lock().await;
                                let now = Instant::now();
                                lock.retain(|_, seen_at| now.duration_since(*seen_at) < Duration::from_secs(TARGET_TTL_SECS));
                                
                                if !lock.contains_key(&pool_address) {
                                    lock.insert(pool_address.clone(), now);
                                    drop(lock);
                                    append_event_log("signal_accept", &format!("pool={} block={}", pool_address, block_number));
                                    
                                    if tx.send(ScanSignal {
                                        pool_address: pool_address.clone(),
                                        block_number,
                                        response_tx: response_tx.clone(),
                                    }).await.is_err() {
                                        append_event_log("signal_reject", &format!("pool={} block={} reason=channel_error", pool_address, block_number));
                                        let _ = response_tx.send("ACK|CHANNEL_ERROR\n".to_string()).await;
                                    } else {
                                        let _ = response_tx.send(format!("ACK|QUEUED|{}\n", pool_address)).await;
                                    }
                                } else {
                                    drop(lock);
                                    append_event_log("signal_reject", &format!("pool={} block={} reason=duplicate_ttl", pool_address, block_number));
                                    let _ = response_tx.send(format!("ACK|DUPLICATE|{}\n", pool_address)).await;
                                }
                            }
                        }
                        line.clear();
                    }
                });
            }
            Err(e) => eprintln!("⚠️ [ACCEPT-ERROR] {:?}", e),
        }
    }
}
