import io
import json
import threading
import unittest

import btc_faucet


MINER_ADDRESS = "bcrt1qmineraddress000000000000000000000000000000"
VALID_ADDRESS = "bcrt1qvalidaddress000000000000000000000000000000"
MAINNET_ADDRESS = "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa"
TXID = "ab" * 32
DRIP_SATS = 10_000_000


class Clock:
    def __init__(self, value):
        self.value = value

    def __call__(self):
        return self.value


class FakeRpc:
    def __init__(self, balance_btc=1.0):
        self.calls = []
        self.balance_btc = balance_btc
        self.height = 100
        self.mempool_size = 0
        self.wallets = []
        self.on_disk_wallets = set()
        self.fail = {}
        self.txid = TXID
        self.new_address = MINER_ADDRESS
        self.fund_after_mine = False
        self.generated = []
        self.sent = []
        self.valid_addresses = set()
        self.validation_overrides = {}

    def _maybe_fail(self, method):
        if method in self.fail:
            raise self.fail[method]

    def _record(self, entry):
        self.calls.append(entry)

    def call(self, method, params=None):
        params = list(params or [])
        self._record({"kind": "call", "method": method, "params": params})
        self._maybe_fail(method)
        if method == "validateaddress":
            address = params[0]
            if address in self.validation_overrides:
                return dict(self.validation_overrides[address])
            return {"isvalid": address in self.valid_addresses, "address": address}
        if method == "getblockcount":
            return self.height
        if method == "getmempoolinfo":
            return {"size": self.mempool_size}
        if method == "listwallets":
            return list(self.wallets)
        if method == "loadwallet":
            name = params[0]
            if name not in self.on_disk_wallets:
                raise btc_faucet.RpcError("Wallet file not found", code=-18)
            if name not in self.wallets:
                self.wallets.append(name)
            return {"name": name, "warning": ""}
        if method == "createwallet":
            name = params[0]
            self.on_disk_wallets.add(name)
            if name not in self.wallets:
                self.wallets.append(name)
            return {"name": name, "warning": ""}
        raise AssertionError(f"unexpected rpc call: {method}")

    def call_wallet(self, wallet, method, params=None):
        params = list(params or [])
        self._record(
            {"kind": "wallet", "wallet": wallet, "method": method, "params": params}
        )
        self._maybe_fail(method)
        if method == "getbalances":
            return {
                "mine": {
                    "trusted": self.balance_btc,
                    "untrusted_pending": 0.0,
                    "immature": 0.0,
                }
            }
        if method == "getnewaddress":
            return self.new_address
        if method == "sendtoaddress":
            self.sent.append((wallet, params[0], params[1]))
            return self.txid
        if method == "generatetoaddress":
            count = int(params[0])
            self.generated.append((count, params[1]))
            self.height += count
            if self.fund_after_mine and count >= 101:
                self.balance_btc += 50.0
            return ["cd" * 32 for _ in range(count)]
        raise AssertionError(f"unexpected wallet rpc call: {method}")

    def methods(self):
        return [call["method"] for call in self.calls]

    def calls_for(self, method):
        return [call for call in self.calls if call["method"] == method]


def make_config(**env):
    return btc_faucet.load_config({key: str(value) for key, value in env.items()})


class BtcFaucetTests(unittest.TestCase):
    def test_status_shape_is_read_only_and_reports_limits(self):
        config = make_config()
        self.assertEqual(config.rpc_url, "http://btc:18443")
        self.assertEqual(config.rpc_user, "vtrbtc")
        self.assertEqual(config.rpc_password_file, "/run/secrets/btc-rpc-password")
        self.assertEqual(config.wallet, "testnet-faucet")
        self.assertEqual(config.http_addr, "0.0.0.0:8080")
        self.assertEqual(config.drip_sats, DRIP_SATS)
        self.assertEqual(config.address_cooldown_secs, 3600)
        self.assertEqual(config.ip_cooldown_secs, 86400)
        self.assertEqual(config.ip_limit, 5)
        self.assertEqual(config.global_limit, 500)
        self.assertFalse(config.trust_proxy)
        self.assertEqual(config.mine_active_interval_secs, 10)
        self.assertEqual(config.mine_active_window_secs, 90)
        self.assertEqual(config.mine_idle_interval_secs, 60)

        rpc = FakeRpc(balance_btc=1.0)
        service = btc_faucet.FaucetService(rpc, config, now=lambda: 1000.0)
        status = service.status()
        self.assertEqual(
            status,
            {
                "enabled": True,
                "drip_satoshis": 10000000,
                "address_cooldown_secs": 3600,
                "ip_cooldown_secs": 86400,
                "global_limit": 500,
                "global_remaining": 500,
            },
        )
        self.assertNotIn("sendtoaddress", rpc.methods())
        self.assertNotIn("generatetoaddress", rpc.methods())
        self.assertEqual(service.status()["global_remaining"], 500)

    def test_claim_validates_address_and_sends_fixed_drip_then_mines(self):
        config = make_config()
        rpc = FakeRpc(balance_btc=1.0)
        rpc.valid_addresses.add(VALID_ADDRESS)
        rpc.validation_overrides[MAINNET_ADDRESS] = {
            "isvalid": True,
            "address": MAINNET_ADDRESS,
        }
        clk = Clock(5000.0)
        service = btc_faucet.FaucetService(rpc, config, now=clk)
        service.miner_address = MINER_ADDRESS

        for bad_address in ["", "   ", "not-an-address", MAINNET_ADDRESS]:
            with self.assertRaises(btc_faucet.FaucetError) as ctx:
                service.claim(bad_address, "203.0.113.1")
            self.assertEqual(ctx.exception.status, 400)

        self.assertEqual(rpc.calls_for("sendtoaddress"), [])
        self.assertEqual(rpc.calls_for("generatetoaddress"), [])
        self.assertEqual(service.limits.address_remaining(VALID_ADDRESS, 5000.0), 0)
        self.assertEqual(service.limits.global_remaining(5000.0), 500)
        self.assertTrue(service.limits.ip_allowed("203.0.113.1", 5000.0))

        result = service.claim(f"  {VALID_ADDRESS}  ", "203.0.113.1")

        validate_calls = rpc.calls_for("validateaddress")
        self.assertEqual(validate_calls[-1]["params"], [VALID_ADDRESS])
        send_calls = rpc.calls_for("sendtoaddress")
        self.assertEqual(len(send_calls), 1)
        self.assertEqual(send_calls[0]["wallet"], "testnet-faucet")
        self.assertEqual(send_calls[0]["params"][0], VALID_ADDRESS)
        self.assertEqual(send_calls[0]["params"][1], 0.1)
        generate_calls = rpc.calls_for("generatetoaddress")
        self.assertEqual(len(generate_calls), 1)
        self.assertEqual(generate_calls[0]["params"], [1, MINER_ADDRESS])
        self.assertEqual(generate_calls[0]["wallet"], "testnet-faucet")

        methods = rpc.methods()
        self.assertLess(
            methods.index("validateaddress"), methods.index("sendtoaddress")
        )
        self.assertLess(
            methods.index("sendtoaddress"), methods.index("generatetoaddress")
        )

        self.assertEqual(
            result,
            {
                "address": VALID_ADDRESS,
                "amount_satoshis": DRIP_SATS,
                "txid": TXID,
                "block_height": 101,
                "cooldown_secs": 3600,
            },
        )
        self.assertEqual(len(result["txid"]), 64)
        int(result["txid"], 16)
        self.assertEqual(service.limits.address_remaining(VALID_ADDRESS, 5000.0), 3600)
        self.assertEqual(service.limits.global_remaining(5000.0), 499)
        self.assertTrue(service.limits.ip_allowed("203.0.113.1", 5000.0))

    def test_claim_enforces_address_ip_and_global_limits(self):
        config = make_config()

        # Per-address cooldown.
        rpc = FakeRpc(balance_btc=1.0)
        rpc.valid_addresses.add(VALID_ADDRESS)
        clk = Clock(1000.0)
        service = btc_faucet.FaucetService(rpc, config, now=clk)
        service.miner_address = MINER_ADDRESS
        service.claim(VALID_ADDRESS, "203.0.113.1")
        clk.value = 4599.0
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            service.claim(VALID_ADDRESS, "203.0.113.2")
        self.assertEqual(ctx.exception.status, 400)
        self.assertIn("cooldown", ctx.exception.message.lower())
        self.assertEqual(len(rpc.calls_for("sendtoaddress")), 1)
        self.assertEqual(len(rpc.calls_for("generatetoaddress")), 1)
        clk.value = 4600.0
        service.claim(VALID_ADDRESS, "203.0.113.3")
        self.assertEqual(len(rpc.calls_for("sendtoaddress")), 2)
        self.assertEqual(len(rpc.calls_for("generatetoaddress")), 2)

        # Per-IP window: 5 claims per 86400s, then pruned after expiry.
        rpc = FakeRpc(balance_btc=1.0)
        clk = Clock(10_000.0)
        service = btc_faucet.FaucetService(rpc, config, now=clk)
        service.miner_address = MINER_ADDRESS
        addresses = [f"bcrt1qipclient{i:02d}000000000000000000000000000" for i in range(6)]
        rpc.valid_addresses.update(addresses)
        for address in addresses[:5]:
            service.claim(address, "198.51.100.7")
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            service.claim(addresses[5], "198.51.100.7")
        self.assertEqual(ctx.exception.status, 400)
        self.assertIn("ip", ctx.exception.message.lower())
        self.assertEqual(len(rpc.calls_for("sendtoaddress")), 5)
        self.assertEqual(len(rpc.calls_for("generatetoaddress")), 5)
        clk.value = 10_000.0 + 86400.0
        service.claim(addresses[5], "198.51.100.7")
        self.assertEqual(len(rpc.calls_for("sendtoaddress")), 6)
        self.assertEqual(len(rpc.calls_for("generatetoaddress")), 6)

        # Global 24h cap of 500.
        rpc = FakeRpc(balance_btc=1.0)
        rpc.valid_addresses.add(VALID_ADDRESS)
        clk = Clock(20_000.0)
        service = btc_faucet.FaucetService(rpc, config, now=clk)
        service.miner_address = MINER_ADDRESS
        for i in range(500):
            service.limits.record(
                f"bcrt1qglobal{i:03d}0000000000000000000000000000",
                f"10.0.{i // 250}.{i % 250}",
                20_000.0,
            )
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            service.claim(VALID_ADDRESS, "192.0.2.1")
        self.assertEqual(ctx.exception.status, 400)
        self.assertIn("cap", ctx.exception.message.lower())
        self.assertEqual(rpc.calls_for("sendtoaddress"), [])
        self.assertEqual(rpc.calls_for("generatetoaddress"), [])
        clk.value = 20_000.0 + 86400.0
        self.assertEqual(service.limits.global_remaining(clk.value), 500)
        service.claim(VALID_ADDRESS, "192.0.2.1")
        self.assertEqual(len(rpc.calls_for("sendtoaddress")), 1)

    def test_rpc_failure_does_not_consume_cooldown_and_returns_503(self):
        config = make_config()

        for failing_method in ["validateaddress", "sendtoaddress", "generatetoaddress"]:
            rpc = FakeRpc(balance_btc=1.0)
            rpc.valid_addresses.add(VALID_ADDRESS)
            rpc.fail[failing_method] = btc_faucet.RpcError("node unavailable")
            clk = Clock(3000.0)
            service = btc_faucet.FaucetService(rpc, config, now=clk)
            service.miner_address = MINER_ADDRESS
            with self.assertRaises(btc_faucet.FaucetError) as ctx:
                service.claim(VALID_ADDRESS, "203.0.113.9")
            self.assertEqual(ctx.exception.status, 503)
            self.assertTrue(ctx.exception.message)
            self.assertLessEqual(len(ctx.exception.message), 300)
            self.assertEqual(service.limits.address_remaining(VALID_ADDRESS, 3000.0), 0)
            self.assertEqual(service.limits.global_remaining(3000.0), 500)
            self.assertTrue(service.limits.ip_allowed("203.0.113.9", 3000.0))
            if failing_method == "validateaddress":
                self.assertEqual(rpc.calls_for("sendtoaddress"), [])
                self.assertEqual(rpc.calls_for("generatetoaddress"), [])
            if failing_method == "sendtoaddress":
                self.assertEqual(rpc.calls_for("generatetoaddress"), [])

        # Status returns 503 when the wallet RPC fails or is unfunded.
        rpc = FakeRpc(balance_btc=1.0)
        rpc.fail["getbalances"] = btc_faucet.RpcError("connection refused")
        service = btc_faucet.FaucetService(rpc, config, now=lambda: 3000.0)
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            service.status()
        self.assertEqual(ctx.exception.status, 503)

        rpc = FakeRpc(balance_btc=0.0)
        service = btc_faucet.FaucetService(rpc, config, now=lambda: 3000.0)
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            service.status()
        self.assertEqual(ctx.exception.status, 503)

    def test_startup_mining_recovers_unfunded_wallet_and_skips_when_funded(self):
        wallet = "testnet-faucet"
        config = make_config()

        # Fresh node: wallet is created and loaded.
        rpc = FakeRpc(balance_btc=0.0)
        btc_faucet.ensure_wallet(rpc, wallet)
        self.assertIn(wallet, rpc.wallets)
        self.assertIn("loadwallet", rpc.methods())
        create_call = rpc.calls_for("createwallet")[0]
        self.assertEqual(create_call["params"][0], wallet)
        self.assertIs(create_call["params"][5], True)
        self.assertIs(create_call["params"][6], True)

        # Wallet exists on disk but is not loaded: load only, do not create.
        rpc = FakeRpc(balance_btc=0.0)
        rpc.on_disk_wallets.add(wallet)
        btc_faucet.ensure_wallet(rpc, wallet)
        self.assertIn(wallet, rpc.wallets)
        self.assertIn("loadwallet", rpc.methods())
        self.assertNotIn("createwallet", rpc.methods())

        # Already-loaded wallet is a no-op.
        rpc = FakeRpc(balance_btc=0.0)
        rpc.wallets = [wallet]
        rpc.on_disk_wallets.add(wallet)
        btc_faucet.ensure_wallet(rpc, wallet)
        self.assertNotIn("loadwallet", rpc.methods())
        self.assertNotIn("createwallet", rpc.methods())

        # Unfunded wallet mines 101 blocks to the miner address and verifies funding.
        rpc = FakeRpc(balance_btc=0.0)
        rpc.fund_after_mine = True
        btc_faucet.ensure_funded(rpc, wallet, MINER_ADDRESS, DRIP_SATS)
        self.assertEqual(rpc.generated, [(101, MINER_ADDRESS)])
        self.assertGreaterEqual(len(rpc.calls_for("getbalances")), 2)
        self.assertEqual(rpc.calls_for("generatetoaddress")[0]["params"], [101, MINER_ADDRESS])

        # Funded wallet skips mining entirely.
        rpc = FakeRpc(balance_btc=0.5)
        btc_faucet.ensure_funded(rpc, wallet, MINER_ADDRESS, DRIP_SATS)
        self.assertEqual(rpc.generated, [])
        self.assertEqual(len(rpc.calls_for("getbalances")), 1)

        # Still unfunded after mining raises.
        rpc = FakeRpc(balance_btc=0.0)
        with self.assertRaises(btc_faucet.RpcError):
            btc_faucet.ensure_funded(rpc, wallet, MINER_ADDRESS, DRIP_SATS)
        self.assertEqual(rpc.generated, [(101, MINER_ADDRESS)])

        # Startup recovery and idempotent funded restart.
        rpc = FakeRpc(balance_btc=0.0)
        rpc.fund_after_mine = True
        service = btc_faucet.FaucetService(rpc, config, now=lambda: 1000.0)
        self.assertTrue(service.startup(max_attempts=1, retry_delay=0.0))
        self.assertEqual(rpc.generated, [(101, MINER_ADDRESS)])
        self.assertEqual(service.status()["global_remaining"], 500)

        rpc = FakeRpc(balance_btc=0.5)
        service = btc_faucet.FaucetService(rpc, config, now=lambda: 1000.0)
        self.assertTrue(service.startup(max_attempts=1, retry_delay=0.0))
        self.assertEqual(rpc.generated, [])
        self.assertIn("createwallet", rpc.methods())

        # Bounded startup failure results in 503 status rather than healthy state.
        rpc = FakeRpc(balance_btc=0.0)
        service = btc_faucet.FaucetService(rpc, config, now=lambda: 1000.0)
        self.assertFalse(service.startup(max_attempts=1, retry_delay=0.0))
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            service.status()
        self.assertEqual(ctx.exception.status, 503)
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            service.claim(VALID_ADDRESS, "203.0.113.9")
        self.assertEqual(ctx.exception.status, 503)

    def test_mining_schedule_uses_active_window_and_idle_interval(self):
        config = make_config()
        # Active 10s interval inside 90s activity window.
        self.assertTrue(
            btc_faucet.should_mine(150.0, False, 100.0, 140.0, config)
        )
        self.assertFalse(
            btc_faucet.should_mine(150.0, False, 100.0, 141.0, config)
        )
        # Mempool non-empty forces active interval even outside activity window.
        self.assertFalse(
            btc_faucet.should_mine(100.0, True, 0.0, 95.0, config)
        )
        self.assertTrue(
            btc_faucet.should_mine(100.0, True, 0.0, 90.0, config)
        )
        # Idle interval is 60s once activity window expires.
        self.assertTrue(
            btc_faucet.should_mine(191.0, False, 100.0, 131.0, config)
        )
        self.assertFalse(
            btc_faucet.should_mine(191.0, False, 100.0, 132.0, config)
        )
        self.assertFalse(
            btc_faucet.should_mine(160.0, False, 0.0, 101.0, config)
        )
        self.assertTrue(
            btc_faucet.should_mine(160.0, False, 0.0, 100.0, config)
        )

        # Claim records activity; mine_once returns the new height and updates block time.
        rpc = FakeRpc(balance_btc=1.0)
        rpc.valid_addresses.add(VALID_ADDRESS)
        clk = Clock(100.0)
        service = btc_faucet.FaucetService(rpc, config, now=clk)
        service.miner_address = MINER_ADDRESS
        self.assertEqual(service._last_activity, 100.0)
        clk.value = 200.0
        service.claim(VALID_ADDRESS, "203.0.113.20")
        self.assertEqual(service._last_activity, 200.0)
        self.assertEqual(service._last_block, 200.0)
        clk.value = 250.0
        self.assertTrue(
            btc_faucet.should_mine(
                250.0, False, service._last_activity, 240.0, config
            )
        )
        self.assertEqual(service.mine_once(), 102)
        self.assertEqual(service._last_block, 250.0)
        self.assertEqual(rpc.generated[-1], (1, MINER_ADDRESS))

        # Claim and mining respect the shared lock.
        rpc = FakeRpc(balance_btc=1.0)
        rpc.valid_addresses.add(VALID_ADDRESS)
        service = btc_faucet.FaucetService(rpc, config, now=lambda: 1000.0)
        service.miner_address = MINER_ADDRESS
        service.lock.acquire()
        started = [threading.Event(), threading.Event()]
        claim_done = threading.Event()
        mine_done = threading.Event()
        errors = []

        def claim_worker():
            started[0].set()
            try:
                service.claim(VALID_ADDRESS, "203.0.113.21")
            except Exception as exc:  # pragma: no cover - assertion below
                errors.append(exc)
            finally:
                claim_done.set()

        def mine_worker():
            started[1].set()
            try:
                service.mine_once()
            except Exception as exc:  # pragma: no cover - assertion below
                errors.append(exc)
            finally:
                mine_done.set()

        threads = [
            threading.Thread(target=claim_worker),
            threading.Thread(target=mine_worker),
        ]
        for thread in threads:
            thread.start()
        self.assertTrue(started[0].wait(1.0))
        self.assertTrue(started[1].wait(1.0))
        self.assertFalse(claim_done.wait(0.1))
        self.assertFalse(mine_done.wait(0.1))
        self.assertEqual(rpc.calls, [])
        service.lock.release()
        self.assertTrue(claim_done.wait(1.0))
        self.assertTrue(mine_done.wait(1.0))
        for thread in threads:
            thread.join(1.0)
        self.assertEqual(errors, [])
        self.assertEqual(len(rpc.calls_for("sendtoaddress")), 1)
        self.assertEqual(len(rpc.calls_for("generatetoaddress")), 2)

    def test_proxy_header_trust_is_explicit(self):
        self.assertFalse(make_config().trust_proxy)
        self.assertFalse(make_config(BTC_FAUCET_TRUST_PROXY="0").trust_proxy)
        self.assertTrue(make_config(BTC_FAUCET_TRUST_PROXY="1").trust_proxy)

        xff = "198.51.100.7, 10.0.0.1"
        self.assertEqual(
            btc_faucet.resolve_client_ip(xff, "192.0.2.5", False), "192.0.2.5"
        )
        self.assertEqual(
            btc_faucet.resolve_client_ip(xff, "192.0.2.5", True), "198.51.100.7"
        )
        self.assertEqual(
            btc_faucet.resolve_client_ip(None, "192.0.2.5", True), "192.0.2.5"
        )
        self.assertEqual(
            btc_faucet.resolve_client_ip("   ", "192.0.2.5", True), "192.0.2.5"
        )

        valid_body = json.dumps({"address": VALID_ADDRESS}).encode("utf-8")
        self.assertEqual(
            btc_faucet.read_json_body(io.BytesIO(valid_body), len(valid_body)),
            {"address": VALID_ADDRESS},
        )
        padded = valid_body + b" " * (4096 - len(valid_body))
        self.assertEqual(
            btc_faucet.read_json_body(io.BytesIO(padded), len(padded)),
            {"address": VALID_ADDRESS},
        )
        too_large = b'{"address":"' + b"a" * 4096 + b'"}'
        self.assertGreater(len(too_large), 4096)
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            btc_faucet.read_json_body(io.BytesIO(too_large), len(too_large))
        self.assertEqual(ctx.exception.status, 413)
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            btc_faucet.read_json_body(io.BytesIO(b"not json"), 8)
        self.assertEqual(ctx.exception.status, 400)
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            btc_faucet.read_json_body(io.BytesIO(b"[]"), 2)
        self.assertEqual(ctx.exception.status, 400)
        with self.assertRaises(btc_faucet.FaucetError) as ctx:
            btc_faucet.read_json_body(io.BytesIO(b'{"address":""}'), 14)
        self.assertEqual(ctx.exception.status, 400)


if __name__ == "__main__":
    unittest.main()
