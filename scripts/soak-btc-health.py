"""Report transient BTC failures separately from sustained scan stalls."""

import json
import math
import sys
from urllib.parse import urlencode
from urllib.request import urlopen


def query(prom, expression):
    url = prom.rstrip('/') + '/api/v1/query?' + urlencode({'query': expression})
    with urlopen(url, timeout=10) as response:
        return json.load(response)['data']['result']


def health(prom, instances, elapsed):
    fields = ('last_scanned_height', 'wallet_history_blocked', 'scan_errors_total',
              'auth_failures_total', 'scan_lag_blocks')
    expression = '{job="vtorrent-daemon",__name__=~"vtorrent_btc_(' + '|'.join(fields) + ')"}'
    metrics = {}
    for row in query(prom, expression):
        labels = row['metric']
        key = labels['instance'], labels['__name__'].removeprefix('vtorrent_btc_')
        value = float(row['value'][1])
        if key in metrics or not math.isfinite(value) or value < 0:
            raise ValueError(f'invalid BTC series {key}')
        metrics[key] = int(value)

    floor = {r['metric']['instance']: float(r['value'][1]) for r in query(
        prom, 'min_over_time(vtorrent_btc_scan_lag_blocks{job="vtorrent-daemon"}[15m])')}

    ok = True
    for instance in instances:
        # The daemon omits lag until the first scan establishes a cursor.
        required = [field for field in fields if not (field == 'scan_lag_blocks'
                                                      and not metrics.get((instance, 'last_scanned_height')))]
        missing = [field for field in required if (instance, field) not in metrics]
        if missing:
            print(f'- BTC {instance}: metrics missing ({", ".join(missing)})')
            ok = False
            continue
        cursor, blocked, errors, auth = (metrics[instance, field] for field in fields[:-1])
        lag = metrics[instance, 'scan_lag_blocks'] if cursor else 'initializing'
        print(f'- BTC {instance}: lag={lag} blocked={blocked} scan_errors={errors} auth_failures={auth}')
        if elapsed > 900 and (blocked or (cursor and floor.get(instance, 0) > 0)):
            ok = False
        if not cursor and elapsed > 1800:
            ok = False
    return ok


if __name__ == '__main__':
    sys.exit(0 if health(sys.argv[1], sys.argv[2].split(), int(sys.argv[3])) else 1)
