import asyncio
import websockets
import json
import base64
import socket
import os
import urllib.request
import urllib.error
import time
from dotenv import load_dotenv
import winsound

load_dotenv(override=True)

WSS_QUARANTINE_SECS = int(os.getenv("SCANNER_WSS_QUARANTINE_SECS", "1800"))
QUICKSWAP_FACTORY = "0x5757371414417b8c6caad45baef941abc7d3ab32"
SUSHISWAP_FACTORY = "0xc35dadb65012ec5796536bd9864ed8773abc74c4"

def unique_endpoints(*endpoint_groups):
    seen = set()
    ordered = []
    for group in endpoint_groups:
        for endpoint in group:
            if endpoint and endpoint not in seen:
                seen.add(endpoint)
                ordered.append(endpoint)
    return ordered

BLOCKED_HTTPS_ENDPOINT_FRAGMENTS = (
    "polygon-mainnet.gateway.tatum.io",
)

BLOCKED_WSS_ENDPOINT_FRAGMENTS = (
    "rpc-mainnet.matic.network",
    "rpc-mainnet.maticvigil.com",
)

def sanitize_https_endpoints(endpoints):
    sanitized = []
    for endpoint in endpoints:
        normalized = endpoint.strip()
        if not normalized:
            continue
        lowered = normalized.lower()
        if any(fragment in lowered for fragment in BLOCKED_HTTPS_ENDPOINT_FRAGMENTS):
            print(f"⚠️ [RPC-FILTER] Ignoring blocked HTTPS endpoint: {normalized}")
            continue
        sanitized.append(normalized)
    return unique_endpoints(sanitized)

def sanitize_wss_endpoints(endpoints):
    sanitized = []
    for endpoint in endpoints:
        normalized = endpoint.strip()
        if not normalized:
            continue
        lowered = normalized.lower()
        if any(fragment in lowered for fragment in BLOCKED_WSS_ENDPOINT_FRAGMENTS):
            print(f"⚠️ [RPC-FILTER] Ignoring unreliable WSS endpoint: {normalized}")
            continue
        sanitized.append(normalized)
    return unique_endpoints(sanitized)

def should_quarantine_wss_error(error):
    message = str(error).lower()
    return (
        "getaddrinfo failed" in message
        or "http 403" in message
        or "server rejected websocket connection" in message
    )

def get_available_wss_endpoints(base_endpoints, quarantined_until, now):
    available = [
        endpoint
        for endpoint in base_endpoints
        if quarantined_until.get(endpoint, 0) <= now
    ]
    return available or base_endpoints

# --- NOTIFICATION CENTER ---
def notify_success(amount, tx_hash):
    # Success Beep (1000Hz, 1s)
    winsound.Beep(1000, 1000)
    print(f"\n💰 ¡CAPTURA EXITOSA! Balance: {amount} USD")
    print(f"🔗 Hash: https://polygonscan.com/tx/{tx_hash}")
    # Windows Notification
    os.system(f'msg * "AXION-MIRROR: ¡Contrato Desplegado! Revisa el log."')

def parse_wss_endpoints():
    configured_pool = os.getenv("INGESTION_RPC_WSS_POOL", "")
    if configured_pool.strip():
        endpoints = [entry.strip() for entry in configured_pool.split(",") if entry.strip()]
        if endpoints:
            sanitized = sanitize_wss_endpoints(endpoints)
            if sanitized:
                return sanitized

    single_endpoint = os.getenv("INGESTION_RPC_WSS", "").strip()
    if single_endpoint:
        sanitized = sanitize_wss_endpoints([single_endpoint])
        if sanitized:
            return sanitized

    return sanitize_wss_endpoints(
        [
            "wss://polygon.publicnode.com",
            "wss://rpc-mainnet.matic.network",
            "wss://rpc-mainnet.maticvigil.com/ws",
        ],
    )

# Sync(uint112 reserve0, uint112 reserve1)
SYNC_TOPIC = "0x1c411e9a96e071241c2f21f7726b17ae89e3cab4c78be50e062b03a9fffbbad1"
# V2 Swap(address,uint256,uint256,uint256,uint256,address)
SWAP_TOPIC = "0xd78ad95fa46c994b6551d0da85fc275fe613ce37657fb8d5e3d130840159d822"
# V3 Swap(address,address,int256,int256,uint160,uint128,int24)
V3_SWAP_TOPIC = "0xc42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67"

def parse_https_endpoints():
    configured_pool = os.getenv("INGESTION_RPC_HTTPS_POOL", "")
    if configured_pool.strip():
        endpoints = [entry.strip() for entry in configured_pool.split(",") if entry.strip()]
        if endpoints:
            sanitized = sanitize_https_endpoints(endpoints)
            if sanitized:
                return sanitized

    configured_audit_pool = os.getenv("AUDIT_RPC_HTTPS", "")
    if configured_audit_pool.strip():
        endpoints = [entry.strip() for entry in configured_audit_pool.split(",") if entry.strip()]
        if endpoints:
            sanitized = sanitize_https_endpoints(endpoints)
            if sanitized:
                return sanitized

    return unique_endpoints(
        [
            "https://polygon.drpc.org",
            "https://polygon.publicnode.com",
            "https://tenderly.rpc.polygon.community",
        ],
    )

def parse_token_strategy():
    token_in = os.getenv("TOKEN_IN", "").strip().lower()
    token_outs_raw = os.getenv("TOKEN_OUTS", "").strip()
    token_out = os.getenv("TOKEN_OUT", "").strip().lower()
    token_outs = [entry.strip().lower() for entry in token_outs_raw.split(",") if entry.strip()] if token_outs_raw else []
    if token_out and token_out not in token_outs:
        token_outs.append(token_out)
    return token_in, unique_endpoints(token_outs)

def encode_get_pair_call(token_a, token_b):
    selector = "e6a43905"
    encoded_a = token_a.lower().replace("0x", "").rjust(64, "0")
    encoded_b = token_b.lower().replace("0x", "").rjust(64, "0")
    return f"0x{selector}{encoded_a}{encoded_b}"

def decode_address_result(result):
    if not isinstance(result, str) or not result.startswith("0x"):
        return None
    hex_body = result[2:]
    if len(hex_body) < 64:
        return None
    candidate = f"0x{hex_body[-40:]}".lower()
    if candidate == "0x0000000000000000000000000000000000000000":
        return None
    return candidate

def resolve_pair_address(factory, token_a, token_b):
    payload = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_call",
        "params": [
            {
                "to": factory,
                "data": encode_get_pair_call(token_a, token_b),
            },
            "latest",
        ],
    }
    preferred_rpc = os.getenv("EXECUTION_RPC_HTTP", "").strip()
    for endpoint in unique_endpoints([preferred_rpc], SHADOW_HTTPS_ENDPOINTS):
        if not endpoint:
            continue
        try:
            response = http_rpc_request(endpoint, payload)
            if "error" in response:
                continue
            pair = decode_address_result(response.get("result"))
            if pair:
                return pair
        except (urllib.error.URLError, urllib.error.HTTPError, TimeoutError, OSError, ValueError):
            continue
    return None

def discover_target_pools():
    token_in, token_outs = parse_token_strategy()
    if not token_in or not token_outs:
        return []
    discovered = []
    for token_out in token_outs:
        if token_out == token_in:
            continue
        for factory in (QUICKSWAP_FACTORY, SUSHISWAP_FACTORY):
            pair = resolve_pair_address(factory, token_in, token_out)
            if pair:
                discovered.append(pair)
    return unique_endpoints(discovered)

def parse_target_pools():
    discovered = discover_target_pools()
    configured_pool = os.getenv("TARGET_POOLS", "")
    manual = []
    if configured_pool.strip():
        manual.extend(entry.strip().lower() for entry in configured_pool.split(",") if entry.strip())

    indexed = []
    index = 1
    while True:
        value = os.getenv(f"TARGET_POOL_{index}", "").strip()
        if not value:
            break
        indexed.append(value.lower())
        index += 1

    combined = unique_endpoints(discovered, manual, indexed)
    if combined:
        return combined

    return unique_endpoints(
        [
            "0x604229c960e5cacf2aaeac8be68ac07ba9df81c3",
        ],
    )

def parse_target_topics():
    configured_topics = os.getenv("TARGET_EVENT_TOPICS", "")
    if configured_topics.strip():
        topics = [entry.strip().lower() for entry in configured_topics.split(",") if entry.strip()]
        if topics:
            return unique_endpoints(topics)

    return unique_endpoints(
        [
            SYNC_TOPIC,
            SWAP_TOPIC,
            V3_SWAP_TOPIC,
        ],
    )

SHADOW_WSS_ENDPOINTS = parse_wss_endpoints()
SHADOW_HTTPS_ENDPOINTS = parse_https_endpoints()
LISTEN_ADDR = ("127.0.0.1", 3030)
QUEUE_MAXSIZE = int(os.getenv("SCANNER_QUEUE_SIZE", "1000"))
HTTPS_FALLBACK_BLOCK_WINDOW = int(os.getenv("SCANNER_HTTPS_FALLBACK_BLOCK_WINDOW", "90"))
EVENT_DEDUP_TTL_SECS = int(os.getenv("SCANNER_EVENT_DEDUP_TTL_SECS", "180"))


def hex_to_int(value):
    if isinstance(value, str) and value.startswith("0x"):
        return int(value, 16)
    return int(value)


def http_rpc_request(endpoint, payload):
    request = urllib.request.Request(
        endpoint,
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Content-Type": "application/json",
            "Accept": "application/json",
            "User-Agent": "AXION-MIRROR/1.0",
        },
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=15) as response:
        return json.loads(response.read().decode("utf-8"))


# Target Pools to monitor for price updates (e.g., QuickSwap WMATIC/USDC Pool)
TARGET_POOLS = parse_target_pools()

TARGET_TOPICS = parse_target_topics()


def build_event_key(raw_log):
    tx_hash = (raw_log.get("transactionHash") or "").lower()
    log_index = raw_log.get("logIndex") or raw_log.get("transactionIndex") or ""
    if tx_hash:
        return f"{tx_hash}:{log_index}"

    block_number = raw_log.get("blockNumber") or ""
    address = (raw_log.get("address") or "").lower()
    topics = raw_log.get("topics") or []
    primary_topic = topics[0].lower() if topics else ""
    data = raw_log.get("data") or ""
    return f"{block_number}:{address}:{primary_topic}:{data}:{log_index}"


def remember_event(event_cache, event_key):
    now = time.time()
    expired = [key for key, expires_at in event_cache.items() if expires_at <= now]
    for key in expired:
        event_cache.pop(key, None)

    if event_key in event_cache:
        return False

    event_cache[event_key] = now + EVENT_DEDUP_TTL_SECS
    return True


def describe_event(raw_log):
    tx_hash = raw_log.get("transactionHash", "unknown")
    log_index = raw_log.get("logIndex") or raw_log.get("transactionIndex") or "?"
    address = raw_log.get("address", "unknown")
    topics = raw_log.get("topics") or []
    topic0 = topics[0] if topics else "unknown"
    return f"tx={tx_hash[:10]} log_index={log_index} pool={address} topic0={topic0[:10]}"


async def fetch_logs_via_https(start_block, end_block):
    if start_block > end_block:
        return [], None

    payload = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_getLogs",
        "params": [
            {
                "fromBlock": hex(start_block),
                "toBlock": hex(end_block),
                "address": TARGET_POOLS,
                "topics": [TARGET_TOPICS],
            }
        ],
    }

    for endpoint in SHADOW_HTTPS_ENDPOINTS:
        try:
            response = await asyncio.to_thread(http_rpc_request, endpoint, payload)
            if "error" in response:
                print(f"⚠️ [HTTPS-FALLBACK] RPC error from {endpoint}: {response['error']}")
                continue
            logs = response.get("result", [])
            print(f"📡 [HTTPS-FALLBACK] endpoint={endpoint} blocks={start_block}-{end_block} logs={len(logs)}")
            return logs, endpoint
        except (urllib.error.URLError, urllib.error.HTTPError, TimeoutError, OSError, ValueError) as e:
            print(f"⚠️ [HTTPS-FALLBACK] Failed on {endpoint}: {e}")
            continue

    return [], None


async def fetch_latest_block_via_https():
    payload = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_blockNumber",
        "params": [],
    }

    for endpoint in SHADOW_HTTPS_ENDPOINTS:
        try:
            response = await asyncio.to_thread(http_rpc_request, endpoint, payload)
            if "error" in response:
                continue
            result = response.get("result")
            if result:
                return hex_to_int(result)
        except (urllib.error.URLError, urllib.error.HTTPError, TimeoutError, OSError, ValueError):
            continue

    return None


async def queue_https_fallback_logs(queue, last_seen_block, event_cache):
    latest_block = await fetch_latest_block_via_https()
    if latest_block is None:
        print("⚠️ [HTTPS-FALLBACK] Unable to fetch latest block from public HTTPS pool.")
        return last_seen_block, 0

    if last_seen_block <= 0:
        start_block = max(0, latest_block - min(HTTPS_FALLBACK_BLOCK_WINDOW, 4))
    else:
        start_block = max(0, last_seen_block + 1)
    end_block = min(latest_block, start_block + max(1, HTTPS_FALLBACK_BLOCK_WINDOW) - 1)

    logs, source_endpoint = await fetch_logs_via_https(start_block, end_block)
    queued = 0
    highest_block = last_seen_block
    for raw_log in logs:
        event_key = build_event_key(raw_log)
        if not remember_event(event_cache, event_key):
            print(f"♻️ [HTTPS-FALLBACK] Duplicate skipped: {describe_event(raw_log)}")
            continue
        log_json = json.dumps(raw_log)
        b64_log = base64.b64encode(log_json.encode()).decode()
        if queue.full():
            print(f"⏳ [SCANNER-BACKPRESSURE] Queue full ({QUEUE_MAXSIZE}). Waiting for motor...")
        await queue.put(b64_log)
        queued += 1
        block_number = raw_log.get("blockNumber")
        if block_number:
            highest_block = max(highest_block, hex_to_int(block_number))
        print(f"🚀 [HTTPS-FALLBACK] Queued via {source_endpoint or 'unknown'}: {describe_event(raw_log)}")

    highest_block = max(highest_block, end_block)
    return highest_block, queued


def handle_motor_response(response):
    for raw_line in response.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        if line.startswith("SUCCESS|"):
            tx_hash = line.split("|")[-1].strip()
            notify_success("DETECTED", tx_hash)
        elif line.startswith("ACK|QUEUED|"):
            target = line.split("|", 2)[-1]
            print(f"✅ [MOTOR-ACK] Target queued: {target}")
        elif line.startswith("ACK|DUPLICATE|"):
            target = line.split("|", 2)[-1]
            print(f"♻️ [MOTOR-ACK] Duplicate ignored: {target}")
        elif line.startswith("ACK|INVALID_TARGET"):
            print("⚠️ [MOTOR-ACK] Invalid target received by motor.")
        elif line.startswith("ACK|CHANNEL_ERROR"):
            print("❌ [MOTOR-ACK] Motor channel error while queuing target.")
        else:
            print(f"ℹ️ [MOTOR] {line}")

async def connect_to_motor():
    """Establish connection to the Rust collision motor via TCP."""
    while True:
        try:
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            sock.connect(LISTEN_ADDR)
            return sock
        except Exception:
            print(f"⏳ [SCANNER] Waiting for motor on {LISTEN_ADDR}...")
            await asyncio.sleep(2)

async def motor_sender(queue):
    """Dedicated task to manage motor connection and send logs from the queue."""
    motor_sock = await connect_to_motor()
    print("📡 [AXION-MOTOR-BRIDGE] Bridge established.")
    
    while True:
        b64_log = await queue.get()
        try:
            decoded_log = None
            try:
                decoded_log = json.loads(base64.b64decode(b64_log).decode("utf-8"))
            except Exception:
                decoded_log = None
            if decoded_log is not None:
                print(f"📤 [MOTOR-BRIDGE] Sending event: {describe_event(decoded_log)}")
            motor_sock.sendall(b64_log.encode() + b"\n")
            
            motor_sock.settimeout(0.2)
            try:
                response = motor_sock.recv(1024).decode('utf-8')
                if response:
                    handle_motor_response(response)
            except socket.timeout:
                pass
            finally:
                motor_sock.settimeout(None)
        except OSError:
            print("⚠️ [MOTOR-BRIDGE] Motor lost. Reconnecting...")
            motor_sock = await connect_to_motor()
            try:
                motor_sock.sendall(b64_log.encode() + b"\n")
                motor_sock.settimeout(0.2)
                try:
                    response = motor_sock.recv(1024).decode('utf-8')
                    if response:
                        handle_motor_response(response)
                except socket.timeout:
                    pass
                finally:
                    motor_sock.settimeout(None)
            except OSError:
                print("❌ [MOTOR-BRIDGE] Retry failed after reconnect.")
        
        queue.task_done()

async def ingestion_loop():
    queue = asyncio.Queue(maxsize=QUEUE_MAXSIZE)
    # Start the motor sender in the background
    asyncio.create_task(motor_sender(queue))
    
    # FENIX-APEX style endpoint rotation with exponential backoff
    endpoint_index = 0
    backoff_secs = 1
    MAX_BACKOFF = 64
    MAX_IDLE_HEARTBEATS = int(os.getenv("SCANNER_MAX_IDLE_HEARTBEATS", "6"))
    HEARTBEAT_TIMEOUT_SECS = int(os.getenv("SCANNER_HEARTBEAT_TIMEOUT_SECS", "45"))
    last_seen_block = await fetch_latest_block_via_https() or 0
    quarantined_until = {}
    event_cache = {}
    
    print(f"📡 [AXION-INGESTOR] Starting Radar with FENIX-APEX style resilience...")
    print(f"🎯 [SCANNER-CONFIG] pools={','.join(TARGET_POOLS)}")
    print(f"🧭 [SCANNER-CONFIG] topics={','.join(TARGET_TOPICS)}")

    while True: # OUTER LOOP for Persistent WebSocket Reconnection
        now = asyncio.get_running_loop().time()
        active_wss_endpoints = get_available_wss_endpoints(SHADOW_WSS_ENDPOINTS, quarantined_until, now)
        if endpoint_index >= len(active_wss_endpoints):
            endpoint_index = 0
        current_endpoint = active_wss_endpoints[endpoint_index]
        print(f"🔄 [FENIX-STYLE] Connecting to: {current_endpoint}")
        try:
            async with websockets.connect(current_endpoint) as ws:
                # Subscribe to logs
                subscribe_msg = {
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "eth_subscribe",
                    "params": [
                        "logs",
                        {
                            "address": TARGET_POOLS,
                            "topics": [TARGET_TOPICS]
                        }
                    ]
                }
                await ws.send(json.dumps(subscribe_msg))
                subscribe_response_raw = await asyncio.wait_for(ws.recv(), timeout=15)
                subscribe_response = json.loads(subscribe_response_raw)
                if "error" in subscribe_response:
                    raise RuntimeError(f"Subscription rejected: {subscribe_response['error']}")
                subscription_id = subscribe_response.get("result")
                if not subscription_id:
                    raise RuntimeError(f"Missing subscription id: {subscribe_response}")
                print(f"🟢 [AXION-INGESTOR] Subscription Active on {current_endpoint}. Extracting Shadow Stream...")
                backoff_secs = 1  # Reset backoff on successful connection
                idle_heartbeats = 0

                while True: # INNER LOOP for message processing
                    try:
                        # Use wait_for to implement heartbeat
                        try:
                            msg = await asyncio.wait_for(ws.recv(), timeout=HEARTBEAT_TIMEOUT_SECS)
                            data = json.loads(msg)
                        except asyncio.TimeoutError:
                            idle_heartbeats += 1
                            print(f"💓 [SCANNER-HEARTBEAT] {current_endpoint} is alive. Waiting for logs... idle={idle_heartbeats}/{MAX_IDLE_HEARTBEATS}")
                            if idle_heartbeats >= MAX_IDLE_HEARTBEATS:
                                last_seen_block, queued = await queue_https_fallback_logs(queue, last_seen_block, event_cache)
                                if queued > 0:
                                    idle_heartbeats = 0
                                    backoff_secs = 1
                                    print(f"✅ [HTTPS-FALLBACK] Recovered {queued} logs while WSS was idle on {current_endpoint}.")
                                    continue
                                print(f"⚠️ [SCANNER-IDLE] No logs received after {idle_heartbeats} heartbeats on {current_endpoint}. Staying on primary path and retrying heartbeat window...")
                                idle_heartbeats = 0
                                continue
                            continue
                        
                        if "params" in data:
                            idle_heartbeats = 0
                            raw_log = data["params"]["result"]
                            event_key = build_event_key(raw_log)
                            if not remember_event(event_cache, event_key):
                                print(f"♻️ [FENIX-STYLE] Duplicate skipped: {describe_event(raw_log)}")
                                continue
                            log_json = json.dumps(raw_log)
                            b64_log = base64.b64encode(log_json.encode()).decode()
                            block_number = raw_log.get("blockNumber")
                            if block_number:
                                last_seen_block = max(last_seen_block, hex_to_int(block_number))
                            
                            # Put in queue for the sender task
                            if queue.full():
                                print(f"⏳ [SCANNER-BACKPRESSURE] Queue full ({QUEUE_MAXSIZE}). Waiting for motor...")
                            await queue.put(b64_log)
                            print(f"🚀 [FENIX-STYLE] Log queued: {describe_event(raw_log)}")
                        elif "error" in data:
                            raise RuntimeError(f"Subscription stream error: {data['error']}")
                                
                    except websockets.exceptions.ConnectionClosed:
                        print(f"❌ [INGESTOR-ERROR] WebSocket closed on {current_endpoint}. Rotating...")
                        break
                    except Exception as e:
                        print(f"❌ [INGESTOR-ERROR] Inner loop failure on {current_endpoint}: {e}")
                        await asyncio.sleep(2)
        
        except Exception as e:
            print(f"❌ [INGESTOR-FATAL] Failed to connect to {current_endpoint}: {e}.")
            if should_quarantine_wss_error(e):
                quarantined_until[current_endpoint] = asyncio.get_running_loop().time() + WSS_QUARANTINE_SECS
                print(f"🧊 [WSS-QUARANTINE] {current_endpoint} disabled for {WSS_QUARANTINE_SECS}s due to persistent connect failure.")
        
        # Rotate to next endpoint
        endpoint_index = (endpoint_index + 1) % max(1, len(get_available_wss_endpoints(SHADOW_WSS_ENDPOINTS, quarantined_until, asyncio.get_running_loop().time())))
        
        # FENIX-APEX style exponential backoff
        print(f"⏳ [FENIX-BACKOFF] Waiting {backoff_secs}s before retry...")
        await asyncio.sleep(backoff_secs)
        backoff_secs = min(backoff_secs * 2, MAX_BACKOFF)

if __name__ == "__main__":
    try:
        asyncio.run(ingestion_loop())
    except KeyboardInterrupt:
        print("\n👋 [AXION-SCANNER] Shutdown requested.")
