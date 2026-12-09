# macOS Docker cross-host test

The macOS host is a second Docker platform for the public-testnet sync path.
It is not part of the private 168-hour regtest soak; it exercises the shipping
image on a different host, CPU, and NAT path.

## Install Colima (no Docker Desktop required)

On Intel macOS 15 with Xcode command-line tools, install Colima, Lima, and the
Docker CLI into `~/.local`:

```bash
mkdir -p ~/.local/bin ~/.local/share/lima
cd /tmp
curl -fsSL -o colima https://github.com/abiosoft/colima/releases/download/v0.10.3/colima-Darwin-x86_64
chmod +x colima && mv colima ~/.local/bin/colima
curl -fsSL -o lima.tgz https://github.com/lima-vm/lima/releases/download/v2.3.1/lima-2.3.1-Darwin-x86_64.tar.gz
tar -xzf lima.tgz -C ~/.local/share/lima
ln -sf ~/.local/share/lima/bin/limactl ~/.local/bin/limactl
# The legacy `lima` wrapper is a separate script, not a symlink to limactl.
ln -sf ~/.local/share/lima/bin/lima ~/.local/bin/lima
curl -fsSL -o docker.tgz https://download.docker.com/mac/static/stable/x86_64/docker-29.10.1.tgz
tar -xzf docker.tgz && mv docker/docker ~/.local/bin/docker
export PATH="$HOME/.local/bin:$PATH"
colima start --vm-type vz --cpu 4 --memory 8 --disk 60
```

`--vm-type vz` uses Apple's Virtualization.framework, so no QEMU is needed.
Do **not** replace the `lima` wrapper with a symlink to `limactl`: Colima
invokes `lima <guest command>` for provisioning, and Lima 2.x's wrapper is
what translates that to `limactl shell`.

## Load and verify the image

```bash
# On the Linux build host:
docker save vtorrent/node:release-<sha> | ssh <mac> 'export PATH=$HOME/.local/bin:$PATH; docker load'

# On the Mac:
export PATH="$HOME/.local/bin:$PATH"
scripts/verify-release-image.sh vtorrent/node:release-<sha>
```

Docker may assign a different image ID after `save`/`load`; the daemon and
`btc-state-stage` SHA-256 values are the authoritative content check.

## Run two public-testnet nodes

Create a throwaway RPC key on the Mac, then run two containers. The `--user
0:0` is required because the named volume is root-owned; the mounted key must
be readable by the container.

```bash
mkdir -p ~/vtr-mac-test
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > ~/vtr-mac-test/api-key
chmod 600 ~/vtr-mac-test/api-key
for i in 1 2; do
  docker run -d --name "vtr-mac$i" --restart unless-stopped --user 0:0 \
    -p "127.0.0.1:$((25960+i)):22525" \
    -v "vtr-mac$i:/data" \
    -v "$HOME/vtr-mac-test/api-key:/run/vtr-api-key:ro" \
    vtorrent/node:release-<sha> \
    --public-testnet \
    --seed seed3.vtorrent.org:23526 \
    --seed seed3.vtorrent.org:23527 \
    --seed seed3.vtorrent.org:23528 \
    --listen 0.0.0.0:22526 \
    --rpc-addr 0.0.0.0:22525 \
    --rpc-api-key-file /run/vtr-api-key \
    --data-dir /data --log-level info
done
```

## Checks

```bash
K=$(cat ~/vtr-mac-test/api-key)
for i in 1 2; do
  curl -sf -H "X-Api-Key: $K" "http://127.0.0.1:$((25960+i))/api/v1/info"
done
```

Expected after sync: `syncing:false`, `sync_percent:100`, three peers, and a
height matching the live seeds. Check for a clean run:

```bash
docker logs vtr-mac1 2>&1 | grep -c "banned for misbehaviour"   # 0
docker logs vtr-mac1 2>&1 | grep -c "exceeded"                  # 0
docker logs vtr-mac1 2>&1 | grep -c "Block parent unknown"      # 0 or small
```

The 2026-12-09 run found the eager-fetch self-ban this way; the fix is the
64-block window plus the 128 MiB/10 s bulk byte budget covered by the node
tests.

## Restart replay

`docker stop -t 30 vtr-mac1 && docker start vtr-mac1` must replay from the
store and resume. The node may replay from its last persisted checkpoint
(observable as a temporary `no-rpc` window) rather than the exact pre-stop
tip. The default body cache is 4,096, four times the daemon event-bridge
buffer; if you override `--block-body-cache`, keep it at 4,096 or larger so a
lagging store can reconcile its tail.
