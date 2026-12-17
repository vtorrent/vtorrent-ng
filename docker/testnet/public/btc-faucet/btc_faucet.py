#!/usr/bin/env python3
from __future__ import annotations

import base64
import json
import logging
import math
import os
import signal
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from decimal import Decimal, InvalidOperation
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Mapping

LOG = logging.getLogger("btc-faucet")

FAUCET_PATH = "/api/v1/testnet/btc-faucet"
MAX_BODY_BYTES = 4096
MAX_MESSAGE_LEN = 300
MAX_ADDRESS_LEN = 128
MAX_RPC_RESPONSE_BYTES = 1024 * 1024
SATOSHIS_PER_BTC = Decimal(100_000_000)
GLOBAL_WINDOW_SECS = 86400
RPC_TIMEOUT_SECS = 10.0
STARTUP_MAX_ATTEMPTS = 30
STARTUP_RETRY_SECS = 2.0
MINER_POLL_MAX_SECS = 2.0


def _bounded(message: object, limit: int = MAX_MESSAGE_LEN) -> str:
    text = " ".join(str(message).replace("\r", " ").replace("\n", " ").split())
    if not text:
        return "error"
    if len(text) > limit:
        return text[: max(1, limit - 3)] + "..."
    return text


@dataclass(frozen=True)
class Config:
    rpc_url: str
    rpc_user: str
    rpc_password_file: str
    wallet: str
    http_addr: str
    drip_sats: int
    address_cooldown_secs: int
    ip_cooldown_secs: int
    ip_limit: int
    global_limit: int
    trust_proxy: bool
    mine_active_interval_secs: int
    mine_active_window_secs: int
    mine_idle_interval_secs: int


def _env_int(
    env: Mapping[str, str], name: str, default: int, minimum: int | None = None
) -> int:
    raw = env.get(name)
    if raw is None or not str(raw).strip():
        value = default
    else:
        try:
            value = int(str(raw).strip(), 10)
        except ValueError:
            raise ValueError(f"{name} must be an integer") from None
    if minimum is not None and value < minimum:
        raise ValueError(f"{name} must be at least {minimum}")
    return value


def load_config(env: Mapping[str, str] = os.environ) -> Config:
    trust_raw = env.get("BTC_FAUCET_TRUST_PROXY")
    if trust_raw is None:
        trust_raw = env.get("TRUST_PROXY", "0")
    return Config(
        rpc_url=str(env.get("BTC_RPC_URL") or "http://btc:18443").rstrip("/"),
        rpc_user=str(env.get("BTC_RPC_USER") or "vtrbtc"),
        rpc_password_file=str(
            env.get("BTC_RPC_PASSWORD_FILE") or "/run/secrets/btc-rpc-password"
        ),
        wallet=str(env.get("BTC_WALLET") or "testnet-faucet"),
        http_addr=str(env.get("BTC_FAUCET_HTTP_ADDR") or "0.0.0.0:8080"),
        drip_sats=_env_int(env, "BTC_FAUCET_DRIP_SATS", 10_000_000, minimum=1),
        address_cooldown_secs=_env_int(
            env, "BTC_FAUCET_ADDRESS_COOLDOWN_SECS", 3600, minimum=0
        ),
        ip_cooldown_secs=_env_int(
            env, "BTC_FAUCET_IP_COOLDOWN_SECS", 86400, minimum=0
        ),
        ip_limit=_env_int(env, "BTC_FAUCET_IP_LIMIT", 5, minimum=1),
        global_limit=_env_int(env, "BTC_FAUCET_GLOBAL_LIMIT", 500, minimum=0),
        trust_proxy=str(trust_raw).strip() == "1",
        mine_active_interval_secs=_env_int(
            env, "BTC_MINE_ACTIVE_INTERVAL_SECS", 10, minimum=1
        ),
        mine_active_window_secs=_env_int(
            env, "BTC_MINE_ACTIVE_WINDOW_SECS", 90, minimum=0
        ),
        mine_idle_interval_secs=_env_int(
            env, "BTC_MINE_IDLE_INTERVAL_SECS", 60, minimum=1
        ),
    )


def read_password_file(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8") as handle:
            password = handle.read().rstrip("\r\n")
    except OSError as exc:
        raise RpcError(
            f"unable to read RPC password file: {exc.strerror or exc}"
        ) from None
    if not password:
        raise RpcError("RPC password file is empty")
    return password


class RpcError(Exception):
    def __init__(self, message: object, code: object = None):
        self.message = _bounded(message)
        self.code = code
        super().__init__(self.message)


class FaucetError(Exception):
    def __init__(self, status: int, message: object):
        self.status = int(status)
        self.message = _bounded(message)
        super().__init__(self.message)


class BitcoinRpc:
    def __init__(
        self, url: str, user: str, password: str, timeout: float = RPC_TIMEOUT_SECS
    ):
        self.url = url.rstrip("/")
        self._auth = "Basic " + base64.b64encode(
            f"{user}:{password}".encode("utf-8")
        ).decode("ascii")
        self.timeout = float(timeout)

    def __repr__(self) -> str:
        return f"BitcoinRpc({self.url!r})"

    def _endpoint(self, wallet: str | None = None) -> str:
        if wallet is None:
            return self.url
        return f"{self.url}/wallet/{urllib.parse.quote(wallet, safe='')}"

    def call(self, method: str, params: list | None = None) -> object:
        return self._call(self.url, method, params)

    def call_wallet(
        self, wallet: str, method: str, params: list | None = None
    ) -> object:
        return self._call(self._endpoint(wallet), method, params)

    def _call(self, endpoint: str, method: str, params: list | None) -> object:
        payload = {
            "jsonrpc": "1.0",
            "id": "btc-faucet",
            "method": method,
            "params": list(params or []),
        }
        body = json.dumps(payload).encode("utf-8")
        request = urllib.request.Request(
            endpoint,
            data=body,
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Authorization": self._auth,
            },
        )
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                raw = response.read(MAX_RPC_RESPONSE_BYTES)
        except urllib.error.HTTPError as exc:
            try:
                raw = exc.read(MAX_RPC_RESPONSE_BYTES)
            except Exception:
                raw = b""
            message = f"bitcoin RPC HTTP {exc.code}"
            code = None
            try:
                decoded = json.loads(raw.decode("utf-8", errors="replace"))
                error = decoded.get("error") if isinstance(decoded, dict) else None
                if isinstance(error, dict) and error.get("message"):
                    message = error.get("message")
                    code = error.get("code")
            except Exception:
                pass
            raise RpcError(message, code=code) from None
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            reason = getattr(exc, "reason", exc)
            raise RpcError(f"bitcoin RPC connection failed: {reason}") from None
        try:
            decoded = json.loads(raw.decode("utf-8", errors="replace"))
        except ValueError:
            raise RpcError("bitcoin RPC returned invalid JSON") from None
        if not isinstance(decoded, dict):
            raise RpcError("bitcoin RPC returned an unexpected response")
        error = decoded.get("error")
        if error is not None:
            if isinstance(error, dict):
                raise RpcError(
                    error.get("message") or "bitcoin RPC error",
                    code=error.get("code"),
                )
            raise RpcError(error)
        return decoded.get("result")


class FaucetLimits:
    def __init__(
        self,
        address_cooldown_secs: int,
        ip_window_secs: int,
        ip_limit: int,
        global_limit: int,
    ):
        self.address_cooldown_secs = max(0, int(address_cooldown_secs))
        self.ip_window_secs = max(0, int(ip_window_secs))
        self.ip_limit = max(0, int(ip_limit))
        self.global_limit = max(0, int(global_limit))
        self._addresses: dict[str, float] = {}
        self._ips: dict[str, list[float]] = {}
        self._global: list[float] = []
        self._lock = threading.RLock()

    def _prune_locked(self, now: float) -> None:
        self._addresses = {
            address: timestamp
            for address, timestamp in self._addresses.items()
            if now - timestamp < self.address_cooldown_secs
        }
        self._ips = {
            client_ip: [
                timestamp
                for timestamp in timestamps
                if now - timestamp < self.ip_window_secs
            ]
            for client_ip, timestamps in self._ips.items()
        }
        self._ips = {
            client_ip: timestamps
            for client_ip, timestamps in self._ips.items()
            if timestamps
        }
        self._global = [
            timestamp
            for timestamp in self._global
            if now - timestamp < GLOBAL_WINDOW_SECS
        ]

    def prune(self, now: float) -> None:
        with self._lock:
            self._prune_locked(now)

    def address_remaining(self, address: str, now: float) -> int:
        with self._lock:
            self._prune_locked(now)
            timestamp = self._addresses.get(address)
            if timestamp is None:
                return 0
            elapsed = now - timestamp
            if elapsed >= self.address_cooldown_secs:
                return 0
            return max(1, int(math.ceil(self.address_cooldown_secs - elapsed)))

    def ip_allowed(self, client_ip: str, now: float) -> bool:
        with self._lock:
            self._prune_locked(now)
            return len(self._ips.get(client_ip, [])) < self.ip_limit

    def global_remaining(self, now: float) -> int:
        with self._lock:
            self._prune_locked(now)
            return max(0, self.global_limit - len(self._global))

    def record(self, address: str, client_ip: str, now: float) -> None:
        with self._lock:
            self._addresses[address] = now
            self._ips.setdefault(client_ip, []).append(now)
            self._global.append(now)


def _spendable_sats(rpc: BitcoinRpc, wallet_name: str) -> int:
    result = rpc.call_wallet(wallet_name, "getbalances")
    trusted = None
    if isinstance(result, dict):
        mine = result.get("mine")
        if isinstance(mine, dict) and "trusted" in mine:
            trusted = mine.get("trusted")
    if trusted is None:
        trusted = rpc.call_wallet(wallet_name, "getbalance", ["*", 1])
    try:
        sats = int(Decimal(str(trusted)) * SATOSHIS_PER_BTC)
    except (InvalidOperation, ValueError, TypeError):
        raise RpcError("bitcoin wallet returned an invalid balance") from None
    return max(0, sats)


def ensure_wallet(rpc: BitcoinRpc, wallet_name: str) -> None:
    wallets = rpc.call("listwallets")
    if not isinstance(wallets, list):
        raise RpcError("bitcoin RPC returned an invalid wallet list")
    if wallet_name in wallets:
        return
    load_error = None
    try:
        rpc.call("loadwallet", [wallet_name])
    except RpcError as exc:
        load_error = exc
        wallets = rpc.call("listwallets")
        if isinstance(wallets, list) and wallet_name in wallets:
            return
        try:
            rpc.call(
                "createwallet",
                [wallet_name, False, False, "", False, True, True],
            )
        except RpcError:
            pass
    wallets = rpc.call("listwallets")
    if not isinstance(wallets, list) or wallet_name not in wallets:
        detail = f": {load_error}" if load_error else ""
        raise RpcError(f"failed to load or create wallet {wallet_name!r}{detail}")


def ensure_funded(
    rpc: BitcoinRpc, wallet_name: str, miner_address: str, drip_sats: int
) -> None:
    if _spendable_sats(rpc, wallet_name) >= drip_sats:
        return
    rpc.call_wallet(wallet_name, "generatetoaddress", [101, miner_address])
    if _spendable_sats(rpc, wallet_name) < drip_sats:
        raise RpcError("faucet wallet is still unfunded after mining 101 blocks")


def should_mine(
    now: float,
    mempool_nonempty: bool,
    last_activity: float,
    last_block: float,
    config: Config,
) -> bool:
    active = bool(mempool_nonempty) or (
        now - last_activity <= config.mine_active_window_secs
    )
    if active:
        return now - last_block >= config.mine_active_interval_secs
    return now - last_block >= config.mine_idle_interval_secs


class FaucetService:
    def __init__(
        self,
        rpc: BitcoinRpc,
        config: Config,
        limits: FaucetLimits | None = None,
        now=time.time,
    ):
        self.rpc = rpc
        self.config = config
        self.limits = (
            limits
            if limits is not None
            else FaucetLimits(
                config.address_cooldown_secs,
                config.ip_cooldown_secs,
                config.ip_limit,
                config.global_limit,
            )
        )
        self.now = now
        self.lock = threading.RLock()
        self.miner_address: str | None = None
        self._startup_ready: bool | None = None
        self._last_activity = now()
        self._last_block = now()

    def _ensure_operational_locked(self) -> None:
        if self._startup_ready is False:
            raise FaucetError(503, "BTC faucet is unavailable")

    def _fetch_miner_address_locked(self) -> str:
        try:
            address = self.rpc.call_wallet(self.config.wallet, "getnewaddress", [])
        except RpcError as exc:
            raise RpcError(f"unable to get miner address: {exc}") from None
        if not isinstance(address, str) or not address:
            raise RpcError("bitcoin wallet returned an invalid miner address")
        return address

    def _require_miner_address_locked(self) -> str:
        if not self.miner_address:
            self.miner_address = self._fetch_miner_address_locked()
        return self.miner_address

    def startup(
        self,
        stop_event: threading.Event | None = None,
        max_attempts: int = STARTUP_MAX_ATTEMPTS,
        retry_delay: float = STARTUP_RETRY_SECS,
    ) -> bool:
        attempts = max(1, int(max_attempts))
        for attempt in range(attempts):
            try:
                with self.lock:
                    ensure_wallet(self.rpc, self.config.wallet)
                    self._require_miner_address_locked()
                    ensure_funded(
                        self.rpc,
                        self.config.wallet,
                        self.miner_address,
                        self.config.drip_sats,
                    )
                self._startup_ready = True
                return True
            except (RpcError, FaucetError) as exc:
                LOG.warning(
                    "BTC faucet startup attempt %d/%d failed: %s",
                    attempt + 1,
                    attempts,
                    _bounded(exc, 200),
                )
                if attempt + 1 >= attempts:
                    break
                if retry_delay > 0:
                    if stop_event is not None:
                        if stop_event.wait(retry_delay):
                            break
                    else:
                        time.sleep(retry_delay)
        self._startup_ready = False
        return False

    def status(self) -> dict:
        with self.lock:
            self._ensure_operational_locked()
            try:
                balance = _spendable_sats(self.rpc, self.config.wallet)
            except RpcError as exc:
                raise FaucetError(503, f"Bitcoin RPC unavailable: {exc}") from None
            if balance < self.config.drip_sats:
                raise FaucetError(503, "BTC faucet wallet is unfunded")
            now = self.now()
            self.limits.prune(now)
            return {
                "enabled": True,
                "drip_satoshis": self.config.drip_sats,
                "address_cooldown_secs": self.config.address_cooldown_secs,
                "ip_cooldown_secs": self.config.ip_cooldown_secs,
                "global_limit": self.config.global_limit,
                "global_remaining": self.limits.global_remaining(now),
            }

    def claim(self, address: str, client_ip: str) -> dict:
        if not isinstance(address, str):
            raise FaucetError(400, "Address must be a string")
        trimmed = address.strip()
        if not trimmed:
            raise FaucetError(400, "Address is required")
        if len(trimmed) > MAX_ADDRESS_LEN:
            raise FaucetError(400, "Bitcoin address is too long")

        with self.lock:
            self._ensure_operational_locked()
            try:
                validation = self.rpc.call("validateaddress", [trimmed])
            except RpcError as exc:
                raise FaucetError(503, f"Bitcoin RPC unavailable: {exc}") from None
            if not isinstance(validation, dict) or not validation.get("isvalid"):
                raise FaucetError(400, "Invalid regtest Bitcoin address")
            resolved = validation.get("address")
            resolved_address = resolved if isinstance(resolved, str) and resolved else trimmed
            if not trimmed.startswith("bcrt1") or not resolved_address.startswith("bcrt1"):
                raise FaucetError(400, "Address must be a regtest bcrt1 address")

            now = self.now()
            self.limits.prune(now)
            if not self.limits.ip_allowed(client_ip, now):
                raise FaucetError(
                    400, "BTC faucet per-IP limit reached; try again later"
                )
            wait_secs = self.limits.address_remaining(trimmed, now)
            if wait_secs > 0:
                raise FaucetError(
                    400,
                    f"BTC faucet cooldown: wait {wait_secs} more seconds before claiming again",
                )
            if self.limits.global_remaining(now) <= 0:
                raise FaucetError(400, "BTC faucet daily cap reached; try again later")

            try:
                self._require_miner_address_locked()
            except RpcError as exc:
                raise FaucetError(503, f"Bitcoin wallet unavailable: {exc}") from None

            amount_btc = float(Decimal(self.config.drip_sats) / SATOSHIS_PER_BTC)
            try:
                txid = self.rpc.call_wallet(
                    self.config.wallet, "sendtoaddress", [trimmed, amount_btc]
                )
            except RpcError as exc:
                raise FaucetError(503, f"BTC faucet send failed: {exc}") from None
            if (
                not isinstance(txid, str)
                or len(txid) != 64
                or any(char not in "0123456789abcdefABCDEF" for char in txid)
            ):
                raise FaucetError(503, "Bitcoin wallet returned an invalid transaction id")

            try:
                block_height = self._mine_once_locked()
            except RpcError as exc:
                raise FaucetError(503, f"BTC faucet mining failed: {exc}") from None

            recorded_at = self.now()
            self.limits.record(trimmed, client_ip, recorded_at)
            self._last_activity = recorded_at
            return {
                "address": trimmed,
                "amount_satoshis": self.config.drip_sats,
                "txid": txid,
                "block_height": block_height,
                "cooldown_secs": self.config.address_cooldown_secs,
            }

    def note_activity(self) -> None:
        with self.lock:
            self._last_activity = self.now()

    def _mine_once_locked(self) -> int:
        miner_address = self._require_miner_address_locked()
        result = self.rpc.call_wallet(
            self.config.wallet, "generatetoaddress", [1, miner_address]
        )
        if not isinstance(result, list) or len(result) != 1:
            raise RpcError("bitcoin RPC returned an unexpected block generation result")
        height_raw = self.rpc.call("getblockcount", [])
        try:
            height = int(height_raw)
        except (TypeError, ValueError):
            raise RpcError("bitcoin RPC returned an invalid block height") from None
        if height < 0:
            raise RpcError("bitcoin RPC returned an invalid block height")
        self._last_block = self.now()
        return height

    def mine_once(self) -> int:
        with self.lock:
            self._ensure_operational_locked()
            return self._mine_once_locked()

    def run_miner(self, stop_event: threading.Event) -> None:
        poll_interval = max(
            0.1,
            min(
                MINER_POLL_MAX_SECS,
                float(self.config.mine_active_interval_secs),
                float(self.config.mine_idle_interval_secs),
            ),
        )
        while not stop_event.is_set():
            mempool_nonempty = False
            try:
                info = self.rpc.call("getmempoolinfo", [])
                if isinstance(info, dict):
                    size = info.get("size", 0)
                    mempool_nonempty = isinstance(size, (int, float)) and size > 0
            except RpcError as exc:
                LOG.warning(
                    "BTC miner mempool poll failed: %s", _bounded(exc, 200)
                )

            with self.lock:
                if stop_event.is_set():
                    break
                now = self.now()
                if mempool_nonempty:
                    self._last_activity = now
                if self._startup_ready is not False and should_mine(
                    now,
                    mempool_nonempty,
                    self._last_activity,
                    self._last_block,
                    self.config,
                ):
                    try:
                        self._mine_once_locked()
                    except RpcError as exc:
                        LOG.warning(
                            "BTC miner block generation failed: %s",
                            _bounded(exc, 200),
                        )
            if stop_event.wait(poll_interval):
                break


def resolve_client_ip(
    x_forwarded_for: str | None, peer_ip: str, trust_proxy: bool
) -> str:
    if trust_proxy and isinstance(x_forwarded_for, str):
        first = x_forwarded_for.split(",", 1)[0].strip()
        if first:
            return first
    return peer_ip


def read_json_body(reader, content_length, max_bytes: int = MAX_BODY_BYTES) -> dict:
    if content_length is None:
        raise FaucetError(400, "Content-Length header is required")
    try:
        length = int(content_length)
    except (TypeError, ValueError):
        raise FaucetError(400, "Invalid Content-Length header") from None
    if length < 0:
        raise FaucetError(400, "Invalid Content-Length header")
    if length > max_bytes:
        raise FaucetError(413, f"Request body exceeds {max_bytes} bytes")
    raw = reader.read(length)
    if len(raw) > max_bytes:
        raise FaucetError(413, f"Request body exceeds {max_bytes} bytes")
    try:
        payload = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        raise FaucetError(400, "Request body must be valid JSON") from None
    if not isinstance(payload, dict):
        raise FaucetError(400, "Request body must be a JSON object")
    address = payload.get("address")
    if not isinstance(address, str) or not address.strip():
        raise FaucetError(400, "Address is required")
    return payload


def make_handler(service: FaucetService, config: Config):
    class FaucetHandler(BaseHTTPRequestHandler):
        server_version = "btc-faucet/1.0"

        def log_message(self, fmt, *args):
            LOG.info("%s %s", self.address_string(), _bounded(fmt % args, 300))

        def _send_json(self, status: int, payload: dict) -> None:
            body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

        def _request_path(self) -> str:
            return urllib.parse.urlsplit(self.path).path

        def do_GET(self):
            if self._request_path() != FAUCET_PATH:
                self._send_json(404, {"error": "Not found"})
                return
            try:
                self._send_json(200, service.status())
            except FaucetError as exc:
                self._send_json(exc.status, {"error": exc.message})
            except Exception as exc:
                LOG.error("unexpected BTC faucet status error: %s", _bounded(exc, 200))
                self._send_json(500, {"error": "Internal server error"})

        def do_POST(self):
            if self._request_path() != FAUCET_PATH:
                self._send_json(404, {"error": "Not found"})
                return
            try:
                payload = read_json_body(
                    self.rfile, self.headers.get("Content-Length")
                )
                peer_ip = self.client_address[0] if self.client_address else ""
                client_ip = resolve_client_ip(
                    self.headers.get("X-Forwarded-For"),
                    peer_ip,
                    config.trust_proxy,
                )
                result = service.claim(payload.get("address"), client_ip)
                self._send_json(200, result)
            except FaucetError as exc:
                if exc.status == 413:
                    self.close_connection = True
                self._send_json(exc.status, {"error": exc.message})
            except Exception as exc:
                LOG.error("unexpected BTC faucet claim error: %s", _bounded(exc, 200))
                self._send_json(500, {"error": "Internal server error"})

    return FaucetHandler


def _parse_http_addr(value: str) -> tuple[str, int]:
    host, sep, port_raw = value.rpartition(":")
    if not sep:
        raise ValueError("BTC_FAUCET_HTTP_ADDR must be host:port")
    host = host.strip()
    if host.startswith("[") and host.endswith("]"):
        host = host[1:-1]
    try:
        port = int(port_raw, 10)
    except ValueError:
        raise ValueError("BTC_FAUCET_HTTP_ADDR has an invalid port") from None
    if port < 0 or port > 65535:
        raise ValueError("BTC_FAUCET_HTTP_ADDR has an invalid port")
    return host or "0.0.0.0", port


def serve(config: Config, stop_event: threading.Event | None = None) -> None:
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )
    stop = stop_event if stop_event is not None else threading.Event()
    try:
        password = read_password_file(config.rpc_password_file)
    except RpcError as exc:
        LOG.error("BTC faucet RPC credentials unavailable: %s", _bounded(exc, 200))
        raise SystemExit(1) from None

    rpc = BitcoinRpc(config.rpc_url, config.rpc_user, password)
    service = FaucetService(rpc, config)
    ready = service.startup(stop_event=stop)
    if not ready:
        LOG.error("BTC faucet startup failed; serving unavailable status")

    host, port = _parse_http_addr(config.http_addr)
    httpd = ThreadingHTTPServer((host, port), make_handler(service, config))
    httpd.daemon_threads = True
    server_thread = threading.Thread(
        target=httpd.serve_forever,
        kwargs={"poll_interval": 0.2},
        name="btc-faucet-http",
        daemon=False,
    )
    miner_thread = None
    if ready:
        miner_thread = threading.Thread(
            target=service.run_miner,
            args=(stop,),
            name="btc-miner",
            daemon=True,
        )
        miner_thread.start()

    previous_term = None
    if threading.current_thread() is threading.main_thread():
        def handle_term(signum, frame):
            stop.set()

        previous_term = signal.signal(signal.SIGTERM, handle_term)

    try:
        server_thread.start()
        LOG.info("BTC faucet listening on %s", config.http_addr)
        while not stop.wait(0.25):
            pass
    except KeyboardInterrupt:
        stop.set()
    finally:
        stop.set()
        httpd.shutdown()
        httpd.server_close()
        server_thread.join(timeout=5.0)
        if miner_thread is not None:
            miner_thread.join(timeout=5.0)
        if previous_term is not None:
            signal.signal(signal.SIGTERM, previous_term)


if __name__ == "__main__":
    try:
        app_config = load_config(os.environ)
    except ValueError as exc:
        logging.basicConfig(level=logging.INFO)
        LOG.error("Invalid BTC faucet configuration: %s", _bounded(exc))
        raise SystemExit(2) from None
    serve(app_config)
