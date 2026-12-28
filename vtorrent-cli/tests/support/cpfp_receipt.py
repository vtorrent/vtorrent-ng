"""Exercise the compiled CLI's /dev/tty prompts without using the caller's terminal."""

import fcntl
import http.client
import json
import os
import secrets
import select
import signal
import socket
import subprocess
import sys
import termios
import time


def timeout(_signum, _frame):
    raise TimeoutError("CPFP terminal test timed out")


def answer(terminal, prompt, value):
    text = b""
    while prompt not in text:
        text += terminal.read(1024)
        assert len(text) < 4096, "unexpected terminal output"
    # rpassword writes the prompt before switching off echo.
    deadline = time.monotonic() + 2
    while termios.tcgetattr(terminal)[3] & termios.ECHO:
        assert time.monotonic() < deadline, "CLI did not disable terminal echo"
        time.sleep(0.002)
    terminal.write(value.encode() + b"\n")
    return text


def confirm(server, expected, receipt):
    conn, _ = server.accept()
    with conn, conn.makefile("rb") as reader:
        assert reader.readline() == b"POST /api/v1/wallet/cpfp HTTP/1.1\r\n"
        headers = http.client.parse_headers(reader)
        assert "X-API-Key" not in headers
        size = int(headers["Content-Length"])
        assert 0 < size < 4096
        request = json.loads(reader.read(size))
        assert request == expected, "unexpected confirmation fields"
        assert request["confirm"] is True and request["allow_confirmed_input"] is True
        body = json.dumps(receipt).encode()
        conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                     b"Connection: close\r\nContent-Length: %d\r\n\r\n" % len(body) + body)


def check_receipt(binary, queued):
    parent, extra, child, quote = "ef" * 32, "ab" * 32, "12" * 32, "cd" * 16
    selection = dict(txid=parent, vout=2, fee_sats=9000, allow_confirmed_input=True)
    receipt = dict(**selection, input_sats=1000, total_input_sats=9546, return_sats=546,
                   confirmed_input=dict(txid=extra, vout=3, value_sats=8546),
                   address="Vfixture", parent_fee_sats=1000, parent_bytes=200,
                   parent_signals_rbf=False, child_txid=child, child_bytes=440,
                   package_sat_per_byte=15.625, relay_queued=queued)
    password = secrets.token_hex(16)
    code = f"0{secrets.randbelow(100000):05d}"
    expected = dict(**selection, quote_id=quote, confirm=True, passphrase=password, otp_code=code)
    master, slave = os.openpty()
    with os.fdopen(master, "r+b", buffering=0) as terminal, os.fdopen(slave, "r+b", buffering=0) as tty, \
            socket.create_server(("127.0.0.1", 0)) as server:
        assert termios.tcgetattr(tty)[3] & termios.ECHO
        args = [binary, "--rpc-url", f"http://127.0.0.1:{server.getsockname()[1]}",
                "accelerate", parent, "2", "--fee-sats", "9000",
                "--allow-confirmed-input", "--confirm", quote]
        proc = subprocess.Popen(args, env={}, stdin=tty, stdout=tty, stderr=tty,
                                start_new_session=True,
                                preexec_fn=lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 0))
        try:
            signal.alarm(15)
            prompts = answer(terminal, b"Wallet passphrase: ", password)
            prompts += answer(terminal, b"TOTP code (blank if disabled): ", code)
            confirm(server, expected, receipt)
            assert proc.wait(timeout=5) == 0, "confirmation did not succeed"
            assert termios.tcgetattr(tty)[3] & termios.ECHO, "CLI did not restore terminal echo"
            assert not select.select([server], [], [], 0)[0], "unexpected second RPC"
            output = b""
            while select.select([terminal], [], [], 0)[0]:
                output += terminal.read(4096)
        finally:
            signal.alarm(0)
            if proc.poll() is None:
                proc.kill()
                proc.wait()

    assert all(value.encode() not in prompts + output for value in (password, code))
    lines = output.decode().splitlines()
    for label, value in [
        ("Parent", f"{parent}:2 (1000 sats fee, 200 bytes, signals RBF: false)"),
        ("Inputs:", f"pending output: 1000 sats, confirmed coin {extra}:3 (8546 sats)"),
        ("Spend", "9546 sats, pay 9000 sats in fees, return 546 sats to Vfixture"),
        ("Admitted child", f"{child} (440 bytes), combined rate 15.625 sat/byte"),
        ("Relay queued:", str(queued).lower()),
    ]:
        matching = [line for line in lines if line.startswith(label + " ")]
        assert matching == [f"{label} {value}"], f"missing, duplicate or incorrect {label} line"
    assert b"Preview only" not in output and b"Estimated combined rate" not in output


if __name__ == "__main__":
    signal.signal(signal.SIGALRM, timeout)
    for relay_queued in (False, True):
        check_receipt(sys.argv[1], relay_queued)
