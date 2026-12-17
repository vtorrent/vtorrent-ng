#!/bin/sh
set -eu

PASSWORD_FILE="/run/secrets/btc-rpc-password"
CONF_DIR="/home/bitcoin/.bitcoin"
CONF_FILE="$CONF_DIR/bitcoin.conf"

if [ ! -r "$PASSWORD_FILE" ]; then
    echo "bitcoin-entrypoint: RPC password secret is missing or unreadable at $PASSWORD_FILE" >&2
    exit 1
fi

RPC_PASSWORD="$(cat "$PASSWORD_FILE")"
if [ -z "$RPC_PASSWORD" ]; then
    echo "bitcoin-entrypoint: RPC password secret at $PASSWORD_FILE is empty" >&2
    exit 1
fi

mkdir -p "$CONF_DIR"
umask 077
{
    printf '%s\n' \
        'regtest=1' \
        '' \
        '[regtest]' \
        'server=1' \
        'txindex=1' \
        'peerblockfilters=1' \
        'blockfilterindex=1' \
        'fallbackfee=0.0002' \
        'rpcbind=0.0.0.0' \
        'rpcallowip=172.29.0.0/24' \
        'rpcport=18443' \
        'port=18444' \
        'listen=1' \
        'rpcuser=vtrbtc'
    printf 'rpcpassword=%s\n' "$RPC_PASSWORD"
} > "$CONF_FILE"
chmod 600 "$CONF_FILE"

exec bitcoind -conf="$CONF_FILE" -printtoconsole=1
